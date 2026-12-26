//! The card on Wayland desktops with a layer shell: KDE, Sway, Hyprland, COSMIC, niri and
//! others, but not GNOME.
//!
//! The card is an overlay surface that asks for no keyboard input, so focus stays where it is.
//! No other client can see it, move it or send it events. What Wayland cannot reveal is where a
//! click came from: a program the desktop allows to control the pointer looks like a mouse. The
//! broker must therefore keep its own pointer control off while a card is open.
//!
//! The desktop only says that someone is active, not who, so Semwright's own input is
//! discounted with [`Command::OwnInput`].
use crate::{
    ClickProof, DesktopEvent,
    card::{Click, Point, Press, Rect, centered, inside},
    linux::{Command, Events, Failure, Inbox, Outcome, Started},
    model::Model,
    own_input::OwnInput,
};
use std::{
    fs::File,
    io::Write,
    os::fd::AsFd,
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop,
    globals::{GlobalList, GlobalListContents, registry_queue_init},
    protocol::{
        wl_buffer::{self, WlBuffer},
        wl_callback::{self, WlCallback},
        wl_compositor::WlCompositor,
        wl_output::{self, WlOutput},
        wl_pointer::{self, WlPointer},
        wl_registry::{self, WlRegistry},
        wl_seat::{self, WlSeat},
        wl_shm::{self, WlShm},
        wl_shm_pool::WlShmPool,
        wl_surface::{self, WlSurface},
    },
};
use wayland_protocols::{
    ext::idle_notify::v1::client::{
        ext_idle_notification_v1::{self, ExtIdleNotificationV1},
        ext_idle_notifier_v1::ExtIdleNotifierV1,
    },
    wp::relative_pointer::zv1::client::{
        zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1,
        zwp_relative_pointer_v1::{self, ZwpRelativePointerV1},
    },
    xdg::xdg_output::zv1::client::{
        zxdg_output_manager_v1::ZxdgOutputManagerV1,
        zxdg_output_v1::{self, ZxdgOutputV1},
    },
};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::{Layer, ZwlrLayerShellV1},
    zwlr_layer_surface_v1::{self, Anchor, KeyboardInteractivity, ZwlrLayerSurfaceV1},
};

/// `BTN_LEFT` in the kernel's input codes, which Wayland uses.
const LEFT: u32 = 0x110;
/// How long without input until the desktop calls the seat idle again.
const IDLE_AFTER: Duration = Duration::from_millis(250);
/// The same for desktops that only offer the protocol's first version.
const SHORT_PAUSE: Duration = Duration::from_millis(50);
/// How often continued activity is reported.
const ACTIVITY_REPORT_INTERVAL: Duration = Duration::from_millis(250);
/// Room for a card when the desktop does not say how large the screen is.
const UNKNOWN_SCREEN: (i32, i32) = (1024, 720);

const LOST: Failure = Failure("The approval card lost its connection to the desktop");

/// A connection to a desktop that has everything the card needs.
pub(crate) struct Session {
    connection: Connection,
    queue: EventQueue<State>,
    globals: GlobalList,
    compositor: WlCompositor,
    shm: WlShm,
    shell: ZwlrLayerShellV1,
}

impl Session {
    /// Connect to the socket `name`, or the one named by `WAYLAND_DISPLAY`.
    pub fn open(name: Option<&str>) -> Outcome<Self> {
        let connection = match name {
            Some(name) => {
                let folder = std::env::var_os("XDG_RUNTIME_DIR")
                    .ok_or(Failure("XDG_RUNTIME_DIR is not set"))?;
                let path = std::path::Path::new(&folder).join(name);
                let stream = std::os::unix::net::UnixStream::connect(path)
                    .map_err(|_| Failure("The approval card could not reach the desktop"))?;
                Connection::from_socket(stream)
                    .map_err(|_| Failure("The approval card could not reach the desktop"))?
            }
            None => Connection::connect_to_env()
                .map_err(|_| Failure("The approval card could not reach the desktop"))?,
        };
        let (globals, queue) = registry_queue_init::<State>(&connection).map_err(|_| LOST)?;
        let handle = queue.handle();
        let missing = |_| Failure("This desktop has no layer shell for the approval card");
        Ok(Self {
            compositor: globals.bind(&handle, 4..=6, ()).map_err(missing)?,
            shm: globals.bind(&handle, 1..=1, ()).map_err(missing)?,
            shell: globals.bind(&handle, 1..=4, ()).map_err(missing)?,
            connection,
            queue,
            globals,
        })
    }
}

pub(crate) struct Ui {
    connection: Connection,
    queue: EventQueue<State>,
    state: State,
}

struct Screen {
    name: u32,
    output: WlOutput,
    logical: Option<ZxdgOutputV1>,
    /// In the desktop's own units, which already include its scale.
    size: Option<(i32, i32)>,
    scale: i32,
}

struct Shown {
    surface: WlSurface,
    layer: ZwlrLayerSurfaceV1,
    configured: bool,
    /// Pixels for each of the desktop's units.
    scale: i32,
    screen: Option<WlOutput>,
    /// The card's corner on the screen, once the person has dragged it.
    corner: Option<Point>,
    /// Where the hand has taken the corner so far, while it holds the card.
    target: Option<(f64, f64)>,
    /// A move is on its way to the screen; the next waits for it.
    moving: bool,
}

struct State {
    handle: QueueHandle<State>,
    compositor: WlCompositor,
    shm: WlShm,
    shell: ZwlrLayerShellV1,
    outputs: Option<ZxdgOutputManagerV1>,
    seat: Option<WlSeat>,
    pointer: Option<WlPointer>,
    relative: Option<ZwpRelativePointerManagerV1>,
    /// How far the mouse moved. The pointer's position on the card cannot drag it: desktops
    /// disagree on what that position means while the card itself moves.
    travel: Option<ZwpRelativePointerV1>,
    /// The mouse has reported how far it moved. Those that only know where they are, as in a
    /// virtual machine or a nested desktop, never do, and drag the card by position.
    travels: bool,
    screens: Vec<Screen>,
    events: Events,
    model: Model,
    /// Counts layouts, so news about an old one never arms a new one.
    layout: u64,
    shown: Option<Shown>,
    moved_to: Option<Point>,
    /// The pointer on the card, in the desktop's units.
    pointer_at: Option<(f64, f64)>,
    epoch: Instant,
    active: bool,
    own_input: OwnInput,
    last_report: Option<Instant>,
    failure: Option<Failure>,
    activity: Option<Activity>,
}

/// What the desktop's "someone is active" can be trusted for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Activity {
    /// It holds as long as input keeps coming.
    Continuous,
    /// Only the moment it starts means input.
    Starts,
}

/// What a frame callback answers.
#[derive(Clone, Copy)]
enum Frame {
    /// The layout with this number is on screen.
    Shown(u64),
    Moved,
}

impl Ui {
    pub fn connect(session: Session, events: Events, model: Model) -> Outcome<Self> {
        let Session {
            connection,
            queue,
            globals,
            compositor,
            shm,
            shell,
        } = session;
        let handle = queue.handle();
        let seat: Option<WlSeat> = globals.bind(&handle, 5..=7, ()).ok();
        let notifier: Option<ExtIdleNotifierV1> = globals.bind(&handle, 1..=2, ()).ok();
        let activity = match (&notifier, &seat) {
            (Some(notifier), Some(seat)) if notifier.version() >= 2 => {
                let after = IDLE_AFTER.as_millis() as u32;
                notifier.get_input_idle_notification(after, seat, &handle, ());
                Some(Activity::Continuous)
            }
            // The first version never calls the seat idle while a video keeps the screen on, so
            // "active" can last without a person. Only each new start of input counts, and the
            // short pause makes almost every key a new start.
            (Some(notifier), Some(seat)) => {
                notifier.get_idle_notification(SHORT_PAUSE.as_millis() as u32, seat, &handle, ());
                Some(Activity::Starts)
            }
            _ => None,
        };
        let mut state = State {
            compositor,
            shm,
            shell,
            outputs: globals.bind(&handle, 2..=3, ()).ok(),
            seat,
            handle: handle.clone(),
            pointer: None,
            relative: globals.bind(&handle, 1..=1, ()).ok(),
            travel: None,
            travels: false,
            screens: Vec::new(),
            events,
            model,
            layout: 0,
            shown: None,
            moved_to: None,
            pointer_at: None,
            epoch: Instant::now(),
            active: false,
            own_input: OwnInput::default(),
            last_report: None,
            failure: None,
            activity,
        };
        for global in globals.contents().clone_list() {
            if global.interface == WlOutput::interface().name {
                state.add_screen(globals.registry(), global.name, global.version);
            }
        }
        let mut ui = Self {
            connection,
            queue,
            state,
        };
        // Twice: the first answer brings the outputs, the second their sizes.
        for _ in 0..2 {
            ui.queue.roundtrip(&mut ui.state).map_err(|_| LOST)?;
        }
        if ui.state.seat.is_none() {
            return Err(Failure("This desktop has no pointer for the approval card"));
        }
        Ok(ui)
    }

    pub fn started(&self) -> Started {
        Started {
            shortcut: false,
            proof: ClickProof::None,
            activity: self.state.activity.is_some(),
        }
    }

    pub fn emit(&self, event: DesktopEvent) {
        (self.state.events)(event);
    }

    pub fn run(&mut self, mut inbox: Inbox) -> Outcome<()> {
        loop {
            loop {
                match inbox.next() {
                    Ok(Some(command)) => self.state.command(command)?,
                    Ok(None) => break,
                    Err(()) => return Ok(()),
                }
            }
            self.queue
                .dispatch_pending(&mut self.state)
                .map_err(|_| LOST)?;
            if let Some(failure) = self.state.failure.take() {
                return Err(failure);
            }
            self.state.report_activity();
            if self.state.model.outdated() {
                self.state.redraw()?;
            }
            self.connection.flush().map_err(|_| LOST)?;
            // `None` means events arrived meanwhile and wait to be dispatched.
            let Some(read) = self.queue.prepare_read() else {
                continue;
            };
            let timeout = self
                .state
                .model
                .next_change()
                .into_iter()
                .chain(self.state.next_report())
                .min();
            if inbox.wait(self.connection.as_fd(), timeout)? {
                match read.read() {
                    Ok(_) => {}
                    Err(wayland_client::backend::WaylandError::Io(error))
                        if error.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(_) => return Err(LOST),
                }
            }
        }
    }
}

impl State {
    fn now(&self) -> Duration {
        self.epoch.elapsed()
    }

    fn add_screen(&mut self, registry: &WlRegistry, name: u32, version: u32) {
        if version < 2 {
            return;
        }
        let output: WlOutput = registry.bind(name, version.min(4), &self.handle, ());
        let logical = self
            .outputs
            .as_ref()
            .map(|manager| manager.get_xdg_output(&output, &self.handle, name));
        self.screens.push(Screen {
            name,
            output,
            logical,
            size: None,
            scale: 1,
        });
    }

    fn command(&mut self, command: Command) -> Outcome<()> {
        match command {
            Command::Show {
                id,
                content,
                waiting,
            } => {
                self.model.show(id, *content, waiting);
                return self.place();
            }
            Command::Icon { id, icon } => self.model.set_icon(id, icon),
            Command::Waiting { id, waiting } => self.model.set_waiting(id, waiting),
            Command::Hide { id } => {
                if self.model.shows(id) {
                    self.model.hide();
                    self.take_down();
                }
                return Ok(());
            }
            Command::Appearance(appearance) => self.model.set_appearance(appearance),
            Command::OwnInput(active) => {
                self.own_input.set(active);
                return Ok(());
            }
            Command::Activity => {
                self.active = true;
                self.report_activity();
                self.active = false;
                return Ok(());
            }
            Command::Stop => {
                (self.events)(DesktopEvent::Stop);
                return Ok(());
            }
            Command::Pause => {
                (self.events)(DesktopEvent::Pause);
                return Ok(());
            }
            Command::Resume => {
                (self.events)(DesktopEvent::Resume);
                return Ok(());
            }
            Command::End => return Ok(()),
        }
        self.redraw()
    }

    fn take_down(&mut self) {
        self.pointer_at = None;
        if let Some(shown) = self.shown.take() {
            shown.layer.destroy();
            shown.surface.destroy();
        }
    }

    /// Show the open card again after the desktop took it down, if there is a screen for it.
    fn bring_back(&mut self) {
        if self.shown.is_none() && self.model.visible() && !self.screens.is_empty() {
            let outcome = self.place();
            self.check(outcome);
        }
    }

    fn screen(&self) -> Option<&Screen> {
        let on = self.shown.as_ref().and_then(|shown| shown.screen.as_ref());
        on.and_then(|output| self.screens.iter().find(|screen| screen.output == *output))
            .or_else(|| self.screens.first())
    }

    fn room(&self) -> (i32, i32) {
        self.screen()
            .and_then(|screen| screen.size)
            .unwrap_or(UNKNOWN_SCREEN)
    }

    /// Lay the card out and show it: centered by the desktop, or where the person last
    /// dragged one. A card already up keeps its surface and its place.
    fn place(&mut self) -> Outcome<()> {
        let scale = match &self.shown {
            Some(shown) => shown.scale,
            None => self
                .screens
                .iter()
                .map(|screen| screen.scale)
                .max()
                .unwrap_or(1),
        };
        let room = self.room();
        let pixels = (room.0 * scale, room.1 * scale);
        let Some(size) = self.model.arrange(scale as f32, pixels) else {
            return Ok(());
        };
        self.layout += 1;
        let size = units(size, scale);
        if self.shown.is_none() {
            let surface = self.compositor.create_surface(&self.handle, ());
            let layer = self.shell.get_layer_surface(
                &surface,
                None,
                Layer::Overlay,
                "semwright-approval".into(),
                &self.handle,
                (),
            );
            // Relative to the whole screen, so the card's place is known while it is dragged.
            layer.set_exclusive_zone(-1);
            layer.set_keyboard_interactivity(KeyboardInteractivity::None);
            self.shown = Some(Shown {
                surface,
                layer,
                configured: false,
                scale,
                screen: None,
                corner: self.moved_to,
                target: None,
                moving: false,
            });
        }
        if let Some(shown) = &mut self.shown {
            shown.layer.set_size(size.0 as u32, size.1 as u32);
            if let Some(corner) = shown.corner {
                let corner = inside(size, corner, Rect::new(0, 0, room.0, room.1));
                shown.corner = Some(corner);
                shown.pin(corner);
            }
            if !shown.configured {
                // The desktop answers with a configure event, and only then may it be drawn.
                shown.surface.commit();
                return Ok(());
            }
        }
        self.present(true)
    }

    fn redraw(&mut self) -> Outcome<()> {
        if self.shown.as_ref().is_some_and(|shown| shown.configured) {
            self.present(false)?;
        }
        Ok(())
    }

    /// Draw the card and hand the picture to the desktop. `fresh` when the layout is new, so
    /// the arming delay starts once the desktop has shown it.
    fn present(&mut self, fresh: bool) -> Outcome<()> {
        self.model.draw();
        let (Some(frame), Some(shown)) = (&self.model.frame, &self.shown) else {
            return Ok(());
        };
        let (width, height) = (frame.width() as i32, frame.height() as i32);
        let data: Vec<u8> = frame
            .pixels()
            .iter()
            .flat_map(|pixel| {
                (u32::from(pixel.red()) << 16
                    | u32::from(pixel.green()) << 8
                    | u32::from(pixel.blue()))
                .to_ne_bytes()
            })
            .collect();
        let memory =
            memory(&data).map_err(|_| Failure("The approval card could not share its picture"))?;
        let pool = self
            .shm
            .create_pool(memory.as_fd(), data.len() as i32, &self.handle, ());
        let buffer = pool.create_buffer(
            0,
            width,
            height,
            width * 4,
            wl_shm::Format::Xrgb8888,
            &self.handle,
            (),
        );
        pool.destroy();
        shown.surface.set_buffer_scale(shown.scale);
        shown.surface.attach(Some(&buffer), 0, 0);
        shown.surface.damage_buffer(0, 0, width, height);
        if fresh {
            shown.surface.frame(&self.handle, Frame::Shown(self.layout));
        }
        shown.surface.commit();
        Ok(())
    }

    fn point(&self) -> Option<Point> {
        let (x, y) = self.pointer_at?;
        let scale = f64::from(self.shown.as_ref()?.scale);
        Some(Point {
            x: (x * scale).floor() as i32,
            y: (y * scale).floor() as i32,
        })
    }

    fn moved(&mut self) -> Outcome<()> {
        let (Some(point), Some(card)) = (self.point(), self.model.card.as_mut()) else {
            return Ok(());
        };
        if let Some(grip) = card.grip {
            if !self.travels {
                self.dragged_to(point, grip);
            }
            return Ok(());
        }
        if card.hover(Some(point)) {
            self.redraw()?;
        }
        Ok(())
    }

    /// The mouse is at `point` of the card it holds by `grip`, and does not say how it moved.
    /// Its position means nothing while a move is on its way, so those are left out; the next
    /// one counts from where the card has come to rest.
    fn dragged_to(&mut self, point: Point, grip: Point) {
        let Some(shown) = self.shown.as_mut().filter(|shown| !shown.moving) else {
            return;
        };
        shown.target = None;
        let scale = f64::from(shown.scale);
        self.travelled(
            f64::from(point.x - grip.x) / scale,
            f64::from(point.y - grip.y) / scale,
        );
    }

    /// The mouse moved this far, in the desktop's units. Follow it while it holds the card.
    fn travelled(&mut self, x: f64, y: f64) {
        let room = self.room();
        let Some(card) = self.model.card.as_ref().filter(|card| card.grip.is_some()) else {
            return;
        };
        let Some(shown) = &mut self.shown else {
            return;
        };
        let size = units(card.size, shown.scale);
        let from = shown.target.unwrap_or_else(|| {
            let corner = shown
                .corner
                .unwrap_or_else(|| centered(size, Rect::new(0, 0, room.0, room.1)));
            (corner.x.into(), corner.y.into())
        });
        shown.target = Some((from.0 + x, from.1 + y));
        self.follow();
    }

    /// Move the card to where the hand has taken it, one move at a time.
    fn follow(&mut self) {
        let room = self.room();
        let Some(size) = self.model.card.as_ref().map(|card| card.size) else {
            return;
        };
        let Some(shown) = self.shown.as_mut().filter(|shown| !shown.moving) else {
            return;
        };
        let Some((x, y)) = shown.target else {
            return;
        };
        let to = Point {
            x: x.round() as i32,
            y: y.round() as i32,
        };
        let size = units(size, shown.scale);
        let to = inside(size, to, Rect::new(0, 0, room.0, room.1));
        if shown.corner != Some(to) {
            shown.corner = Some(to);
            shown.moving = true;
            shown.pin(to);
            shown.surface.frame(&self.handle, Frame::Moved);
            shown.surface.commit();
            self.moved_to = Some(to);
        }
    }

    fn button(&mut self, down: bool) -> Outcome<()> {
        let at = self.now();
        let Some(point) = self.point() else {
            return Ok(());
        };
        let Some(card) = self.model.card.as_mut() else {
            return Ok(());
        };
        // Wayland does not say who made the click; see the module's comment.
        let click = Click {
            at,
            person: true,
            point,
        };
        if down {
            if let Some(shown) = &mut self.shown {
                shown.target = None;
            }
            card.press(click);
            return self.redraw();
        }
        match card.release(click) {
            Some(Press::Button(button)) => {
                let card = card.id;
                (self.events)(DesktopEvent::Pressed { card, button });
            }
            // The buttons may move, so they wait again after this.
            Some(Press::Toggle) => {
                card.content.details_open = !card.content.details_open;
                return self.place();
            }
            None => {}
        }
        self.redraw()
    }

    /// Whether the seat is active for a reason other than Semwright's own input.
    fn person_active(&self) -> bool {
        self.active && !self.own_input.recent()
    }

    fn report_activity(&mut self) {
        if self.person_active()
            && self
                .last_report
                .is_none_or(|at| at.elapsed() >= ACTIVITY_REPORT_INTERVAL)
            // Reading and answering the card is not work to stay out of the way of.
            && self.pointer_at.is_none()
        {
            self.last_report = Some(Instant::now());
            (self.events)(DesktopEvent::PersonInput);
        }
        if self.activity == Some(Activity::Starts) {
            self.active = false;
        }
    }

    fn next_report(&self) -> Option<Duration> {
        (self.active && self.pointer_at.is_none()).then_some(ACTIVITY_REPORT_INTERVAL)
    }

    /// Keep the first failure of an event handler for the main loop.
    fn check(&mut self, outcome: Outcome<()>) {
        if let Err(failure) = outcome {
            self.failure.get_or_insert(failure);
        }
    }
}

impl Shown {
    fn pin(&self, corner: Point) {
        self.layer.set_anchor(Anchor::Top | Anchor::Left);
        self.layer.set_margin(corner.y, 0, 0, corner.x);
    }
}

/// A size in pixels in the desktop's units, rounded up.
fn units(size: (i32, i32), scale: i32) -> (i32, i32) {
    let unit = |pixels: i32| (pixels + scale - 1) / scale;
    (unit(size.0), unit(size.1))
}

/// Anonymous memory holding `data`, to share with the desktop.
fn memory(data: &[u8]) -> std::io::Result<File> {
    let memory = rustix::fs::memfd_create("semwright-card", rustix::fs::MemfdFlags::CLOEXEC)?;
    let mut file = File::from(memory);
    file.write_all(data)?;
    Ok(file)
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } if interface == WlOutput::interface().name => {
                state.add_screen(registry, name, version);
            }
            wl_registry::Event::GlobalRemove { name } => {
                state.screens.retain(|screen| {
                    let stays = screen.name != name;
                    if !stays {
                        if let Some(logical) = &screen.logical {
                            logical.destroy();
                        }
                        if screen.output.version() >= 3 {
                            screen.output.release();
                        }
                    }
                    stays
                });
            }
            _ => {}
        }
    }
}

impl Dispatch<WlSeat, ()> for State {
    fn event(
        state: &mut Self,
        seat: &WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        handle: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(capabilities),
        } = event
        {
            let has = capabilities.contains(wl_seat::Capability::Pointer);
            match (&state.pointer, has) {
                (None, true) => {
                    let pointer = seat.get_pointer(handle, ());
                    state.travel = state
                        .relative
                        .as_ref()
                        .map(|manager| manager.get_relative_pointer(&pointer, handle, ()));
                    state.pointer = Some(pointer);
                }
                (Some(pointer), false) => {
                    if let Some(travel) = state.travel.take() {
                        travel.destroy();
                    }
                    pointer.release();
                    state.pointer = None;
                    state.pointer_at = None;
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlPointer, ()> for State {
    fn event(
        state: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let outcome = match event {
            wl_pointer::Event::Enter {
                surface,
                surface_x,
                surface_y,
                ..
            } => {
                let ours = state
                    .shown
                    .as_ref()
                    .is_some_and(|shown| shown.surface == surface);
                state.pointer_at = ours.then_some((surface_x, surface_y));
                state.moved()
            }
            wl_pointer::Event::Leave { .. } => {
                state.pointer_at = None;
                let changed = state.model.card.as_mut().is_some_and(|card| {
                    // The desktop keeps the pointer here while a button is down, so a press
                    // that is still open when it leaves has been taken away.
                    card.grip = None;
                    card.pressed.take().is_some() | card.hover(None)
                });
                if changed { state.redraw() } else { Ok(()) }
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } if state.pointer_at.is_some() => {
                state.pointer_at = Some((surface_x, surface_y));
                state.moved()
            }
            wl_pointer::Event::Button {
                button: LEFT,
                state: WEnum::Value(pressed),
                ..
            } => state.button(pressed == wl_pointer::ButtonState::Pressed),
            wl_pointer::Event::Axis {
                axis: WEnum::Value(wl_pointer::Axis::VerticalScroll),
                value,
                ..
            } => {
                let steps = if value > 0.0 { 1 } else { -1 };
                let scrolled = state
                    .model
                    .card
                    .as_mut()
                    .is_some_and(|card| value != 0.0 && card.scroll_by(steps));
                if scrolled { state.redraw() } else { Ok(()) }
            }
            _ => Ok(()),
        };
        state.check(outcome);
    }
}

impl Dispatch<ZwpRelativePointerV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ZwpRelativePointerV1,
        event: zwp_relative_pointer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_relative_pointer_v1::Event::RelativeMotion { dx, dy, .. } = event
            && (dx, dy) != (0.0, 0.0)
        {
            state.travels = true;
            state.travelled(dx, dy);
        }
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, ()> for State {
    fn event(
        state: &mut Self,
        layer: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let ours = state
            .shown
            .as_ref()
            .is_some_and(|shown| shown.layer == *layer);
        match event {
            zwlr_layer_surface_v1::Event::Configure { serial, .. } => {
                layer.ack_configure(serial);
                if let Some(shown) = state.shown.as_mut().filter(|_| ours) {
                    let first = !std::mem::replace(&mut shown.configured, true);
                    let outcome = if first { state.present(true) } else { Ok(()) };
                    state.check(outcome);
                }
            }
            // The desktop took the card down, for example with its screen. Show it again, unless
            // it was refused before it ever appeared: then only another screen can help.
            zwlr_layer_surface_v1::Event::Closed if ours => {
                let appeared = state.shown.as_ref().is_some_and(|shown| shown.configured);
                state.take_down();
                if appeared {
                    state.bring_back();
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlSurface, ()> for State {
    fn event(
        state: &mut Self,
        surface: &WlSurface,
        event: wl_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let screens = &state.screens;
        let Some(shown) = state
            .shown
            .as_mut()
            .filter(|shown| shown.surface == *surface)
        else {
            return;
        };
        let scale = match event {
            wl_surface::Event::Enter { output } => {
                let scale = screens
                    .iter()
                    .find(|screen| screen.output == output)
                    .map(|screen| screen.scale);
                shown.screen = Some(output);
                scale
            }
            wl_surface::Event::PreferredBufferScale { factor } => Some(factor),
            _ => None,
        };
        if let Some(scale) = scale.filter(|scale| *scale > 0 && *scale != shown.scale) {
            shown.scale = scale;
            let outcome = state.place();
            state.check(outcome);
        }
    }
}

impl Dispatch<WlCallback, Frame> for State {
    fn event(
        state: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        frame: &Frame,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if !matches!(event, wl_callback::Event::Done { .. }) {
            return;
        }
        match frame {
            Frame::Shown(layout) => {
                let now = state.now();
                if state.layout == *layout
                    && let Some(card) = &mut state.model.card
                {
                    card.shown(now);
                }
            }
            Frame::Moved => {
                if let Some(shown) = &mut state.shown {
                    shown.moving = false;
                }
                state.follow();
            }
        }
    }
}

impl Dispatch<WlBuffer, ()> for State {
    fn event(
        _: &mut Self,
        buffer: &WlBuffer,
        event: wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, wl_buffer::Event::Release) {
            buffer.destroy();
        }
    }
}

impl Dispatch<WlOutput, ()> for State {
    fn event(
        state: &mut Self,
        output: &WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_output::Event::Scale { factor } => {
                if let Some(screen) = state
                    .screens
                    .iter_mut()
                    .find(|screen| screen.output == *output)
                {
                    screen.scale = factor.max(1);
                }
            }
            // A screen is ready, perhaps the first one after the card lost its own.
            wl_output::Event::Done => state.bring_back(),
            _ => {}
        }
    }
}

impl Dispatch<ZxdgOutputV1, u32> for State {
    fn event(
        state: &mut Self,
        _: &ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        name: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zxdg_output_v1::Event::LogicalSize { width, height } = event
            && let Some(screen) = state.screens.iter_mut().find(|screen| screen.name == *name)
        {
            screen.size = (width > 0 && height > 0).then_some((width, height));
        }
    }
}

impl Dispatch<ExtIdleNotificationV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ExtIdleNotificationV1,
        event: ext_idle_notification_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_idle_notification_v1::Event::Idled => state.active = false,
            ext_idle_notification_v1::Event::Resumed => state.active = true,
            _ => {}
        }
    }
}

delegate_noop!(State: WlCompositor);
delegate_noop!(State: ignore WlShm);
delegate_noop!(State: WlShmPool);
delegate_noop!(State: ZwlrLayerShellV1);
delegate_noop!(State: ZxdgOutputManagerV1);
delegate_noop!(State: ExtIdleNotifierV1);
delegate_noop!(State: ZwpRelativePointerManagerV1);
