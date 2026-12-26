//! The card on X11.
//!
//! The window is override-redirect, so no window manager gives it focus, and Semwright never
//! asks for focus. XInput 2 names the device behind every button event. Clicks sent through
//! XTEST come from devices the server itself marks as test devices, and those never answer a
//! card. XInput events cannot be forged with XSendEvent. What X11 cannot reveal: a virtual
//! device created through the kernel (which needs system privileges) looks like hardware, and
//! a window of another program can cover the card without receiving its clicks.
//!
//! Everything runs on one thread with its own connection. Raw events tell that a person used
//! the keyboard or a mouse button; which key it was is never read.
use crate::{
    ClickProof, DesktopEvent,
    card::{Click, Point, Press, Rect, centered, inside},
    linux::{Command, Events, Failure, Inbox, Outcome, Started},
    model::Model,
    own_input::OwnInput,
};
use std::{
    os::fd::AsFd,
    time::{Duration, Instant},
};
use x11rb::{
    COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT,
    connection::{Connection, RequestConnection as _},
    errors::{ConnectError, ConnectionError, ReplyError, ReplyOrIdError},
    protocol::{
        Event,
        randr::ConnectionExt as _,
        xinput::{self, ConnectionExt as _, XIEventMask},
        xproto::*,
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};

const ACTIVITY_REPORT_INTERVAL: Duration = Duration::from_millis(250);
/// XInput's selector for every master pointer and keyboard.
const ALL_MASTERS: xinput::DeviceId = 1;
const LEFT: u32 = 1;
const WHEEL_UP: u32 = 4;
const WHEEL_DOWN: u32 = 5;
const KEYSYM_S: Keysym = 0x73;

impl From<ConnectError> for Failure {
    fn from(_: ConnectError) -> Self {
        Self("The approval card could not reach the X server")
    }
}
impl From<ConnectionError> for Failure {
    fn from(_: ConnectionError) -> Self {
        Self("The approval card lost its connection to the X server")
    }
}
impl From<ReplyError> for Failure {
    fn from(_: ReplyError) -> Self {
        Self("The X server refused something the approval card needs")
    }
}
impl From<ReplyOrIdError> for Failure {
    fn from(_: ReplyOrIdError) -> Self {
        Self("The X server refused something the approval card needs")
    }
}
x11rb::atom_manager! {
    Atoms: AtomsCookie {
        XTEST_DEVICE: b"XTEST Device",
        _SEMWRIGHT_SHOWN,
        _NET_WM_NAME,
        _NET_WM_WINDOW_TYPE,
        _NET_WM_WINDOW_TYPE_NOTIFICATION,
        UTF8_STRING,
    }
}

/// The server's 32-bit millisecond clock, continued past the point where it starts over.
#[derive(Default)]
struct ServerClock {
    last: Option<(u32, u64)>,
}

impl ServerClock {
    fn at(&mut self, time: Timestamp) -> Duration {
        let total = match self.last {
            // Far from zero, so an event slightly older than the first one still fits.
            None => 1 << 32,
            Some((last, total)) => {
                total.saturating_add_signed(i64::from(time.wrapping_sub(last) as i32))
            }
        };
        self.last = Some((time, total));
        Duration::from_millis(total)
    }
}

/// How the server wants pixels: 32 bits each, with these channel positions.
#[derive(Clone, Copy)]
struct PixelFormat {
    red: u32,
    green: u32,
    blue: u32,
    big_endian: bool,
}

pub(crate) struct Ui {
    connection: RustConnection,
    atoms: Atoms,
    root: Window,
    window: Window,
    graphics: Gcontext,
    depth: u8,
    format: PixelFormat,
    scale: f32,
    stop_keys: Vec<Keycode>,
    started: Started,
    events: Events,
    model: Model,
    clock: ServerClock,
    origin: Point,
    /// Where the person last dragged a card, for the next ones.
    moved_to: Option<Point>,
    /// Layouts whose time on screen the server has not confirmed yet. Each gets exactly one
    /// notice, so this also counts those of earlier cards, which must not arm this one.
    unconfirmed: usize,
    pointer_on_card: bool,
    last_report: Option<Instant>,
    /// When Semwright last sent input of its own, for desktops that do not say whose it was.
    own_input: OwnInput,
}

/// Whether the X server runs inside a Wayland desktop. It says so with an extension since
/// version 23.1; older ones name their outputs `XWAYLAND0` and so on.
fn is_xwayland(connection: &RustConnection, root: Window) -> Outcome<bool> {
    if connection.query_extension(b"XWAYLAND")?.reply()?.present {
        return Ok(true);
    }
    // Every Xwayland has RandR.
    let extension = x11rb::protocol::randr::X11_EXTENSION_NAME;
    if connection.extension_information(extension)?.is_none() {
        return Ok(false);
    }
    let resources = connection
        .randr_get_screen_resources_current(root)?
        .reply()?;
    for output in resources.outputs {
        let output = connection
            .randr_get_output_info(output, resources.config_timestamp)?
            .reply()?;
        if output.name.starts_with(b"XWAYLAND") {
            return Ok(true);
        }
    }
    Ok(false)
}

impl Ui {
    /// `wayland` when the session is a Wayland one, whatever the X server says about itself.
    pub fn connect(
        display: Option<&str>,
        wayland: bool,
        events: Events,
        model: Model,
    ) -> Outcome<Self> {
        let (connection, number) = x11rb::connect(display)?;
        let setup = connection.setup();
        let screen = setup
            .roots
            .get(number)
            .ok_or(Failure("The X server has no screen for the approval card"))?;
        let (root, depth, resolution) = (screen.root, screen.root_depth, screen.black_pixel);
        let format = pixel_format(setup, screen)
            .ok_or(Failure("The approval card needs a 24-bit color display"))?;
        // XInput 2.2 is where raw events also arrive while another program holds a grab.
        if connection
            .extension_information(xinput::X11_EXTENSION_NAME)?
            .is_none()
        {
            return Err(Failure("The approval card needs the X Input extension"));
        }
        let version = connection.xinput_xi_query_version(2, 2)?.reply()?;
        if (version.major_version, version.minor_version) < (2, 2) {
            return Err(Failure("The approval card needs X Input 2.2 or newer"));
        }
        let atoms = Atoms::new(&connection)?.reply()?;

        let window = connection.generate_id()?;
        connection
            .create_window(
                COPY_DEPTH_FROM_PARENT,
                window,
                root,
                0,
                0,
                1,
                1,
                0,
                WindowClass::INPUT_OUTPUT,
                COPY_FROM_PARENT,
                &CreateWindowAux::new()
                    .override_redirect(1)
                    .background_pixel(resolution)
                    .event_mask(EventMask::EXPOSURE | EventMask::PROPERTY_CHANGE),
            )?
            .check()?;
        connection.change_property8(
            PropMode::REPLACE,
            window,
            atoms._NET_WM_NAME,
            atoms.UTF8_STRING,
            b"Semwright approval",
        )?;
        connection.change_property32(
            PropMode::REPLACE,
            window,
            atoms._NET_WM_WINDOW_TYPE,
            AtomEnum::ATOM,
            &[atoms._NET_WM_WINDOW_TYPE_NOTIFICATION],
        )?;
        connection
            .xinput_xi_select_events(
                window,
                &[xinput::EventMask {
                    deviceid: ALL_MASTERS,
                    mask: vec![
                        XIEventMask::BUTTON_PRESS
                            | XIEventMask::BUTTON_RELEASE
                            | XIEventMask::MOTION
                            | XIEventMask::ENTER
                            | XIEventMask::LEAVE,
                    ],
                }],
            )?
            .check()?;
        connection
            .xinput_xi_select_events(
                root,
                &[xinput::EventMask {
                    deviceid: ALL_MASTERS,
                    mask: vec![XIEventMask::RAW_KEY_PRESS | XIEventMask::RAW_BUTTON_PRESS],
                }],
            )?
            .check()?;
        let graphics = connection.generate_id()?;
        connection
            .create_gc(graphics, window, &CreateGCAux::new())?
            .check()?;
        // On Wayland desktops, X clients see input only over their own windows and every device
        // is the compositor's.
        let nested = wayland || is_xwayland(&connection, root)?;
        let stop_keys = if nested {
            Vec::new()
        } else {
            grab_stop_keys(&connection, root)?
        };
        let scale = display_scale(&connection, root)?;
        Ok(Self {
            started: Started {
                shortcut: !stop_keys.is_empty(),
                proof: if nested {
                    ClickProof::None
                } else {
                    ClickProof::Device
                },
                activity: !nested,
            },
            connection,
            atoms,
            root,
            window,
            graphics,
            depth,
            format,
            scale,
            stop_keys,
            events,
            model,
            clock: ServerClock::default(),
            origin: Point::default(),
            moved_to: None,
            unconfirmed: 0,
            pointer_on_card: false,
            last_report: None,
            own_input: OwnInput::default(),
        })
    }

    pub fn started(&self) -> Started {
        self.started
    }

    pub fn emit(&self, event: DesktopEvent) {
        (self.events)(event);
    }

    pub fn run(&mut self, mut inbox: Inbox) -> Outcome<()> {
        loop {
            while let Some(event) = self.connection.poll_for_event()? {
                self.handle(event)?;
            }
            loop {
                match inbox.next() {
                    Ok(Some(command)) => self.command(command)?,
                    Ok(None) => break,
                    Err(()) => return Ok(()),
                }
            }
            if self.model.outdated() {
                self.draw()?;
            }
            self.connection.flush()?;
            // Handling a command can read replies and queue events with them.
            if let Some(event) = self.connection.poll_for_event()? {
                self.handle(event)?;
                continue;
            }
            inbox.wait(self.connection.stream().as_fd(), self.model.next_change())?;
        }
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
                    self.pointer_on_card = false;
                    self.connection.unmap_window(self.window)?;
                }
                return Ok(());
            }
            Command::Appearance(appearance) => self.model.set_appearance(appearance),
            Command::OwnInput(active) => {
                self.own_input.set(active);
                return Ok(());
            }
            // Only from desktops where this server does not see all input, nor who made it.
            Command::Activity => {
                if !self.pointer_on_card && !self.own_input.recent() {
                    (self.events)(DesktopEvent::PersonInput);
                }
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
        self.draw()
    }

    /// The monitor at `point`, or the primary one.
    fn monitor(&self, point: Option<Point>) -> Outcome<Rect> {
        let monitors = self
            .connection
            .randr_get_monitors(self.root, true)?
            .reply()
            .map(|reply| reply.monitors)
            .unwrap_or_default();
        let area = |monitor: &x11rb::protocol::randr::MonitorInfo| {
            let (left, top) = (i32::from(monitor.x), i32::from(monitor.y));
            Rect::new(
                left,
                top,
                left + i32::from(monitor.width),
                top + i32::from(monitor.height),
            )
        };
        let found = point
            .and_then(|point| {
                monitors
                    .iter()
                    .find(|monitor| area(monitor).contains(point))
            })
            .or_else(|| monitors.iter().find(|monitor| monitor.primary))
            .or_else(|| monitors.first())
            .map(area)
            .filter(|area| area.width() > 0 && area.height() > 0);
        if let Some(area) = found {
            return Ok(area);
        }
        let whole = self.connection.get_geometry(self.root)?.reply()?;
        Ok(Rect::new(0, 0, whole.width.into(), whole.height.into()))
    }

    /// Lay the card out and show it: in the center of the primary monitor, where the person
    /// last dragged a card, or where this one already is.
    fn place(&mut self) -> Outcome<()> {
        let origin = self
            .moved_to
            .or(self.model.visible().then_some(self.origin));
        let work = self.monitor(origin)?;
        let room = (work.width(), work.height());
        let Some(size) = self.model.arrange(self.scale, room) else {
            return Ok(());
        };
        self.origin = match origin {
            Some(origin) => inside(size, origin, work),
            None => centered(size, work),
        };
        let (width, height) = size;
        self.connection.configure_window(
            self.window,
            &ConfigureWindowAux::new()
                .x(self.origin.x)
                .y(self.origin.y)
                .width(width as u32)
                .height(height as u32)
                .stack_mode(StackMode::ABOVE),
        )?;
        self.connection.map_window(self.window)?;
        self.draw()?;
        self.confirm()
    }

    /// Ask the server when the picture just sent was on the window. Its answer starts the
    /// arming delay on the same clock its clicks carry, however late this thread reads them.
    fn confirm(&mut self) -> Outcome<()> {
        self.unconfirmed += 1;
        self.connection.change_property32(
            PropMode::REPLACE,
            self.window,
            self.atoms._SEMWRIGHT_SHOWN,
            AtomEnum::CARDINAL,
            &[1],
        )?;
        Ok(())
    }

    fn draw(&mut self) -> Outcome<()> {
        if self.model.visible() {
            self.model.draw();
            self.present()?;
        }
        Ok(())
    }

    /// Copy the picture to the window, in bands the server accepts.
    fn present(&self) -> Outcome<()> {
        let Some(frame) = &self.model.frame else {
            return Ok(());
        };
        let width = frame.width() as usize;
        let row = width * 4;
        let rows = ((self.connection.maximum_request_bytes() - 64) / row).clamp(1, 1024);
        for (index, band) in frame.pixels().chunks(rows * width).enumerate() {
            let data: Vec<u8> = band
                .iter()
                .flat_map(|pixel| {
                    let value = u32::from(pixel.red()) << self.format.red
                        | u32::from(pixel.green()) << self.format.green
                        | u32::from(pixel.blue()) << self.format.blue;
                    if self.format.big_endian {
                        value.to_be_bytes()
                    } else {
                        value.to_le_bytes()
                    }
                })
                .collect();
            self.connection.put_image(
                ImageFormat::Z_PIXMAP,
                self.window,
                self.graphics,
                width as u16,
                (band.len() / width) as u16,
                0,
                (index * rows) as i16,
                0,
                self.depth,
                &data,
            )?;
        }
        Ok(())
    }

    fn handle(&mut self, event: Event) -> Outcome<()> {
        // Anything another program sent with XSendEvent carries this mark.
        if event.sent_event() {
            return Ok(());
        }
        match event {
            Event::Expose(event) if event.window == self.window => self.present(),
            Event::PropertyNotify(event)
                if event.window == self.window && event.atom == self.atoms._SEMWRIGHT_SHOWN =>
            {
                let at = self.clock.at(event.time);
                self.unconfirmed = self.unconfirmed.saturating_sub(1);
                if self.unconfirmed == 0
                    && let Some(card) = &mut self.model.card
                {
                    card.shown(at);
                }
                Ok(())
            }
            Event::KeyPress(event) if self.stop_keys.contains(&event.detail) => {
                (self.events)(DesktopEvent::Stop);
                Ok(())
            }
            Event::XinputButtonPress(event) if event.event == self.window => self.pressed(&event),
            Event::XinputButtonRelease(event) if event.event == self.window => {
                self.released(&event)
            }
            Event::XinputMotion(event) if event.event == self.window => self.motion(&event),
            Event::XinputEnter(event) if event.event == self.window => {
                self.pointer_on_card = true;
                Ok(())
            }
            Event::XinputLeave(event) if event.event == self.window => {
                self.pointer_on_card = false;
                if self
                    .model
                    .card
                    .as_mut()
                    .is_some_and(|card| card.hover(None))
                {
                    self.draw()?;
                }
                Ok(())
            }
            Event::XinputRawButtonPress(event) => {
                if self.pointer_on_card {
                    return Ok(());
                }
                self.activity(event.sourceid, event.deviceid)
            }
            Event::XinputRawKeyPress(event) => self.activity(event.sourceid, event.deviceid),
            _ => Ok(()),
        }
    }

    fn activity(&mut self, source: xinput::DeviceId, master: xinput::DeviceId) -> Outcome<()> {
        if self
            .last_report
            .is_some_and(|at| at.elapsed() < ACTIVITY_REPORT_INTERVAL)
            || !self.is_person(source, master)?
        {
            return Ok(());
        }
        self.last_report = Some(Instant::now());
        (self.events)(DesktopEvent::PersonInput);
        Ok(())
    }

    /// Whether an event's source is an input device rather than the server's test devices.
    /// Asked every time, so a device that changed is never judged by an old answer; anything
    /// unclear is not a person.
    fn is_person(&self, source: xinput::DeviceId, master: xinput::DeviceId) -> Outcome<bool> {
        if source == master {
            return Ok(false);
        }
        let marked = self
            .connection
            .xinput_xi_get_property(
                source,
                false,
                self.atoms.XTEST_DEVICE,
                AtomEnum::ANY.into(),
                0,
                1,
            )?
            .reply();
        Ok(match marked {
            Ok(reply) => match reply.items.as_data8() {
                Some(value) => value.iter().all(|byte| *byte == 0),
                None => reply.type_ == x11rb::NONE,
            },
            Err(_) => false,
        })
    }

    fn click(&mut self, event: &xinput::ButtonPressEvent) -> Outcome<Click> {
        Ok(Click {
            at: self.clock.at(event.time),
            person: self.is_person(event.sourceid, event.deviceid)?,
            point: Point {
                x: event.event_x >> 16,
                y: event.event_y >> 16,
            },
        })
    }

    fn pressed(&mut self, event: &xinput::ButtonPressEvent) -> Outcome<()> {
        match event.detail {
            LEFT => {
                let click = self.click(event)?;
                if let Some(card) = &mut self.model.card {
                    card.press(click);
                }
                self.draw()
            }
            WHEEL_UP | WHEEL_DOWN => {
                let steps = if event.detail == WHEEL_UP { -1 } else { 1 };
                if self
                    .model
                    .card
                    .as_mut()
                    .is_some_and(|card| card.scroll_by(steps))
                {
                    self.draw()?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn released(&mut self, event: &xinput::ButtonReleaseEvent) -> Outcome<()> {
        if event.detail != LEFT {
            return Ok(());
        }
        let click = self.click(event)?;
        let Some(card) = &mut self.model.card else {
            return Ok(());
        };
        let dragged = card.grip.is_some();
        let id = card.id;
        match card.release(click) {
            Some(Press::Button(button)) => {
                (self.events)(DesktopEvent::Pressed { card: id, button });
            }
            // The buttons may move, so they wait again after this.
            Some(Press::Toggle) => {
                card.content.details_open = !card.content.details_open;
                return self.place();
            }
            None if dragged => {
                let size = card.size;
                let center = Point {
                    x: self.origin.x + size.0 / 2,
                    y: self.origin.y + size.1 / 2,
                };
                let work = self.monitor(Some(center))?;
                self.move_to(inside(size, self.origin, work))?;
            }
            None => {}
        }
        self.draw()
    }

    fn motion(&mut self, event: &xinput::MotionEvent) -> Outcome<()> {
        self.pointer_on_card = true;
        let Some(card) = &mut self.model.card else {
            return Ok(());
        };
        if let Some(grip) = card.grip {
            let corner = Point {
                x: (event.root_x >> 16) - grip.x,
                y: (event.root_y >> 16) - grip.y,
            };
            return self.move_to(corner);
        }
        let point = Point {
            x: event.event_x >> 16,
            y: event.event_y >> 16,
        };
        if card.hover(Some(point)) {
            self.draw()?;
        }
        Ok(())
    }

    fn move_to(&mut self, corner: Point) -> Outcome<()> {
        if corner != self.origin {
            self.origin = corner;
            self.moved_to = Some(corner);
            self.connection.configure_window(
                self.window,
                &ConfigureWindowAux::new().x(corner.x).y(corner.y),
            )?;
        }
        Ok(())
    }
}

fn pixel_format(setup: &Setup, screen: &Screen) -> Option<PixelFormat> {
    let wide = setup
        .pixmap_formats
        .iter()
        .any(|format| format.depth == screen.root_depth && format.bits_per_pixel == 32);
    let visual = screen
        .allowed_depths
        .iter()
        .flat_map(|depth| &depth.visuals)
        .find(|visual| visual.visual_id == screen.root_visual)?;
    let full = [visual.red_mask, visual.green_mask, visual.blue_mask]
        .iter()
        .all(|mask| mask.count_ones() == 8);
    (wide && full && visual.class == VisualClass::TRUE_COLOR).then(|| PixelFormat {
        red: visual.red_mask.trailing_zeros(),
        green: visual.green_mask.trailing_zeros(),
        blue: visual.blue_mask.trailing_zeros(),
        big_endian: setup.image_byte_order == ImageOrder::MSB_FIRST,
    })
}

/// The desktop's text scale, from the `Xft.dpi` setting desktops publish.
fn display_scale(connection: &RustConnection, root: Window) -> Outcome<f32> {
    let resources = connection
        .get_property(
            false,
            root,
            AtomEnum::RESOURCE_MANAGER,
            AtomEnum::STRING,
            0,
            1 << 16,
        )?
        .reply()?;
    Ok(scale_from(&String::from_utf8_lossy(&resources.value)))
}

fn scale_from(resources: &str) -> f32 {
    resources
        .lines()
        .find_map(|line| line.strip_prefix("Xft.dpi:"))
        .and_then(|value| value.trim().parse::<f32>().ok())
        .filter(|dpi| dpi.is_finite())
        .map_or(1.0, |dpi| (dpi / 96.0).clamp(1.0, 4.0))
}

/// Take Ctrl+Alt+Shift+S for the whole display, whatever Caps Lock and Num Lock say. Returns
/// the keys taken, or none when another program already owns the shortcut.
fn grab_stop_keys(connection: &RustConnection, root: Window) -> Outcome<Vec<Keycode>> {
    let setup = connection.setup();
    let (first, last) = (setup.min_keycode, setup.max_keycode);
    let mapping = connection
        .get_keyboard_mapping(first, last - first + 1)?
        .reply()?;
    let per_key = usize::from(mapping.keysyms_per_keycode).max(1);
    let keys: Vec<Keycode> = mapping
        .keysyms
        .chunks(per_key)
        .zip(first..=last)
        .filter(|(symbols, _)| symbols.first() == Some(&KEYSYM_S))
        .map(|(_, key)| key)
        .collect();
    let shortcut = ModMask::CONTROL | ModMask::M1 | ModMask::SHIFT;
    let locks = [
        ModMask::default(),
        ModMask::LOCK,
        ModMask::M2,
        ModMask::LOCK | ModMask::M2,
    ];
    for key in &keys {
        for lock in locks {
            let taken = connection
                .grab_key(
                    false,
                    root,
                    shortcut | lock,
                    *key,
                    GrabMode::ASYNC,
                    GrabMode::ASYNC,
                )?
                .check();
            if taken.is_err() {
                for key in &keys {
                    connection.ungrab_key(*key, root, ModMask::ANY)?;
                }
                return Ok(Vec::new());
            }
        }
    }
    Ok(keys)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_server_clock_continues_after_it_starts_over() {
        let mut clock = ServerClock::default();
        let before = clock.at(u32::MAX - 100);
        let after = clock.at(700);
        assert_eq!(after - before, Duration::from_millis(801));
        // Events can be read slightly out of order.
        assert!(clock.at(650) < after);
    }

    #[test]
    fn the_scale_comes_from_the_desktop_setting() {
        assert_eq!(scale_from("Xcursor.size:\t24\nXft.dpi:\t192\n"), 2.0);
        for unset in ["", "Xft.dpi:\tbig", "Xft.dpi: 0", "Xft.dpi: NaN"] {
            assert_eq!(scale_from(unset), 1.0);
        }
    }
}
