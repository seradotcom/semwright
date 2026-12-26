//! The card's thread on Linux, over Wayland's layer shell where the desktop has it and X11
//! otherwise. GNOME has no layer shell, so its Wayland session is reached through XWayland.
use crate::{
    Appearance, CardContent, ClickProof, DesktopEvent, IconImage, Indicator, STOP_SHORTCUT,
    model::Model,
    services::{Services, Shortcut},
    text::Fonts,
    tray::Status,
    wayland, x11,
};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use semwright_types::{Error, Result};
use std::{
    io::{Read, Write},
    os::{fd::BorrowedFd, unix::net::UnixStream},
    panic::{AssertUnwindSafe, catch_unwind},
    rc::Rc,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    thread::JoinHandle,
    time::Duration,
};

pub(crate) enum Command {
    Show {
        id: u64,
        content: Box<CardContent>,
        waiting: usize,
    },
    Icon {
        id: u64,
        icon: IconImage,
    },
    Waiting {
        id: u64,
        waiting: usize,
    },
    Hide {
        id: u64,
    },
    Appearance(Appearance),
    /// Semwright starts or ends input of its own.
    OwnInput(bool),
    /// The desktop says that someone, or Semwright itself, just used the keyboard or mouse.
    Activity,
    /// The desktop's stop shortcut was pressed, or the status icon's stop item.
    Stop,
    /// The status icon's pause item was chosen.
    Pause,
    /// The status icon's resume item was chosen.
    Resume,
    /// The surface ends.
    End,
}

/// The way to the UI thread, from any other one.
#[derive(Clone)]
pub(crate) struct Line {
    commands: mpsc::Sender<Command>,
    wake: Arc<Mutex<UnixStream>>,
}

impl Line {
    pub fn send(&self, command: Command) {
        let _ = self.commands.send(command);
        // A full pipe already wakes the thread.
        let _ = self
            .wake
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .write(&[1]);
    }
}

/// Called on the UI thread only.
pub(crate) type Events = Rc<dyn Fn(DesktopEvent)>;

/// Why a window layer could not start or go on. The text is safe to show.
pub(crate) struct Failure(pub &'static str);

pub(crate) type Outcome<T> = std::result::Result<T, Failure>;

impl From<Failure> for Error {
    fn from(failure: Failure) -> Self {
        Error::unavailable(failure.0)
    }
}

/// Which display to use.
#[derive(Debug, Clone, Default)]
pub enum Display {
    /// The session's own: `WAYLAND_DISPLAY` when its desktop has a layer shell, then `DISPLAY`.
    #[default]
    Session,
    X11(String),
    Wayland(String),
}

#[derive(Clone, Copy)]
pub(crate) struct Started {
    pub shortcut: bool,
    pub proof: ClickProof,
    pub activity: bool,
}

/// A running surface. Dropping it removes the card and the shortcut.
pub struct Desktop {
    line: Line,
    thread: Option<JoinHandle<()>>,
    /// The display is gone. The thread goes on, for the controls that do not need one.
    lost: Arc<AtomicBool>,
    started: Started,
    /// Whether a person's use of the computer is being noticed.
    activity: Arc<AtomicBool>,
    shortcut: Shortcut,
    /// What the session's desktop offers besides its display.
    services: Option<Services>,
}

/// The commands sent to the UI thread, with something to wait on.
pub(crate) struct Inbox {
    commands: Receiver<Command>,
    woken: UnixStream,
}

impl Inbox {
    /// The next command, `Ok(None)` when there is none now, or `Err` when the surface ends.
    pub fn next(&self) -> std::result::Result<Option<Command>, ()> {
        match self.commands.try_recv() {
            Ok(Command::End) => Err(()),
            Ok(command) => Ok(Some(command)),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(()),
        }
    }

    /// Pass on what the status icon and the desktop's stop shortcut say, which come over the
    /// session bus and outlive the display, until the surface ends. A stop control that is still
    /// shown has to stop.
    fn serve_without_display(&self, events: &Events) {
        while let Ok(command) = self.commands.recv() {
            match command {
                Command::Stop => events(DesktopEvent::Stop),
                Command::Pause => events(DesktopEvent::Pause),
                Command::Resume => events(DesktopEvent::Resume),
                Command::End => return,
                _ => {}
            }
        }
    }

    /// Sleep until the display has something to read, a command arrives, or `timeout`. Returns
    /// whether the display is readable.
    pub fn wait(&mut self, display: BorrowedFd<'_>, timeout: Option<Duration>) -> Outcome<bool> {
        let timeout = timeout.map(|wait| Timespec {
            tv_sec: wait.as_secs() as i64,
            tv_nsec: wait.subsec_nanos().into(),
        });
        let mut ready = [
            PollFd::from_borrowed_fd(display, PollFlags::IN),
            PollFd::new(&self.woken, PollFlags::IN),
        ];
        match poll(&mut ready, timeout.as_ref()) {
            Ok(_) | Err(rustix::io::Errno::INTR) => {}
            Err(_) => return Err(Failure("The approval card could not wait for input")),
        }
        let readable = !ready[0].revents().is_empty();
        let mut drained = [0; 64];
        while self.woken.read(&mut drained).is_ok_and(|read| read > 0) {}
        Ok(readable)
    }
}

enum Layer {
    X11(Box<x11::Ui>),
    Wayland(Box<wayland::Ui>),
}

/// Whether this session belongs to a Wayland desktop, even one the card could not use. The X
/// server there is the desktop's own, and proves nothing about a click.
fn wayland_session() -> bool {
    let set = |name| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    set("WAYLAND_DISPLAY")
        || set("WAYLAND_SOCKET")
        || std::env::var_os("XDG_SESSION_TYPE").is_some_and(|kind| kind == "wayland")
}

impl Layer {
    fn connect(display: &Display, events: Events) -> Result<Self> {
        let model = Model::new(Fonts::new()?);
        Ok(match display {
            Display::X11(name) => Self::X11(Box::new(x11::Ui::connect(
                Some(name.as_str()),
                false,
                events,
                model,
            )?)),
            Display::Wayland(name) => Self::Wayland(Box::new(wayland::Ui::connect(
                wayland::Session::open(Some(name.as_str()))?,
                events,
                model,
            )?)),
            Display::Session => {
                // Read first: connecting takes `WAYLAND_SOCKET` out of the environment.
                let wayland = wayland_session();
                match wayland::Session::open(None) {
                    Ok(session) => {
                        Self::Wayland(Box::new(wayland::Ui::connect(session, events, model)?))
                    }
                    Err(_) => Self::X11(Box::new(x11::Ui::connect(None, wayland, events, model)?)),
                }
            }
        })
    }

    fn started(&self) -> Started {
        match self {
            Self::X11(ui) => ui.started(),
            Self::Wayland(ui) => ui.started(),
        }
    }

    fn run(&mut self, inbox: &mut Inbox) -> Outcome<()> {
        match self {
            Self::X11(ui) => ui.run(inbox),
            Self::Wayland(ui) => ui.run(inbox),
        }
    }
}

/// Run the surface until it ends. If its display is lost, or it panics, say so once and keep
/// serving what does not need a display.
fn supervise(
    mut inbox: Inbox,
    events: &Events,
    lost: &AtomicBool,
    run: impl FnOnce(&mut Inbox) -> Outcome<()>,
) {
    if let Ok(Ok(())) = catch_unwind(AssertUnwindSafe(|| run(&mut inbox))) {
        return;
    }
    lost.store(true, Ordering::Release);
    events(DesktopEvent::Closed);
    inbox.serve_without_display(events);
}

impl Desktop {
    /// Start the UI thread on this session's display.
    pub fn start(events: impl Fn(DesktopEvent) + Send + 'static) -> Result<Self> {
        Self::start_on(Display::Session, events)
    }

    /// Start the UI thread on `display`.
    pub fn start_on(
        display: Display,
        events: impl Fn(DesktopEvent) + Send + 'static,
    ) -> Result<Self> {
        let (wake, woken) = UnixStream::pair().map_err(Error::from)?;
        for end in [&wake, &woken] {
            end.set_nonblocking(true).map_err(Error::from)?;
        }
        let (commands, received) = mpsc::channel();
        let (ready, started) = mpsc::channel();
        let inbox = Inbox {
            commands: received,
            woken,
        };
        let mut services = matches!(display, Display::Session)
            .then(Services::connect)
            .flatten();
        let lost = Arc::new(AtomicBool::new(false));
        let lost_there = lost.clone();
        let thread = std::thread::Builder::new()
            .name("semwright-desktop".into())
            .spawn(move || {
                let events: Events = Rc::new(events);
                match Layer::connect(&display, events.clone()) {
                    Ok(mut layer) => {
                        let _ = ready.send(Ok(layer.started()));
                        supervise(inbox, &events, &lost_there, move |inbox| layer.run(inbox));
                    }
                    Err(error) => {
                        let _ = ready.send(Err(error));
                    }
                }
            })
            .map_err(|_| Error::unavailable("The desktop approval thread could not start"))?;
        let started = started
            .recv()
            .unwrap_or_else(|_| Err(Error::unavailable("The desktop approval thread stopped")));
        match started {
            Ok(started) => {
                let line = Line {
                    commands,
                    wake: Arc::new(Mutex::new(wake)),
                };
                let activity = Arc::new(AtomicBool::new(started.activity));
                if let Some(services) = &mut services {
                    services.follow_appearance(line.clone());
                    if !started.activity {
                        services.watch_activity(line.clone(), activity.clone());
                    }
                }
                let shortcut = started.shortcut.then(|| STOP_SHORTCUT.to_owned());
                let shortcut = Arc::new(Mutex::new(shortcut));
                if let Some(services) = &mut services {
                    services.place_tray(line.clone(), shortcut.clone());
                }
                Ok(Self {
                    line,
                    thread: Some(thread),
                    lost,
                    started,
                    activity,
                    shortcut,
                    services,
                })
            }
            Err(error) => {
                let _ = thread.join();
                Err(error)
            }
        }
    }

    /// How the person presses the stop shortcut, or `None` while there is none. Another program
    /// may own it. On Wayland the desktop decides; see [`Self::request_shortcut`].
    pub fn shortcut(&self) -> Option<String> {
        // The display's own shortcut went with it; the one a Wayland desktop gives did not.
        if self.started.shortcut && !self.alive() {
            return None;
        }
        self.shortcut
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Whether the person can use a stop shortcut now.
    pub fn shortcut_registered(&self) -> bool {
        self.shortcut().is_some()
    }

    /// Ask a Wayland desktop for the stop shortcut. It may show the person a window about it,
    /// so call this at a moment when that is expected. [`Self::shortcut`] has the result when they
    /// answer, and loses it if the desktop ends the shortcut; then this can be called again. Does
    /// nothing where the shortcut is registered or an earlier request still stands.
    pub fn request_shortcut(&self) {
        if let Some(services) = &self.services
            && !self.shortcut_registered()
        {
            services.ask_for_shortcut(self.line.clone(), self.shortcut.clone());
        }
    }

    /// What the status icon says and shows.
    pub fn set_status(&self, summary: &str, indicator: Indicator, paused: bool) {
        if let Some(tray) = self.services.as_ref().and_then(Services::tray) {
            tray.set(Status {
                summary: summary.to_owned(),
                indicator,
                paused,
            });
        }
    }

    /// Whether the desktop has a place for the status icon, and with it the menu to pause and
    /// stop. This can change when a panel starts or ends.
    pub fn status_icon_placed(&self) -> bool {
        let tray = self.services.as_ref().and_then(Services::tray);
        tray.is_some_and(|tray| tray.placed())
    }

    /// What this display lets the card prove about a click.
    pub fn click_proof(&self) -> ClickProof {
        self.started.proof
    }

    /// Whether a person's use of the computer is being noticed now. On GNOME this can change:
    /// while its service does not answer, nobody is noticed.
    pub fn reports_person_input(&self) -> bool {
        self.alive() && self.activity.load(Ordering::Relaxed)
    }

    /// Whether the surface still has its display. Once false, no card can be shown or answered,
    /// and nobody's use of the computer is noticed. The status icon and the stop shortcut a
    /// Wayland desktop gives still work.
    pub fn alive(&self) -> bool {
        !self.lost.load(Ordering::Acquire)
    }

    fn send(&self, command: Command) {
        self.line.send(command);
    }

    /// Show a card in the center of the screen, or where the person last dragged one,
    /// replacing any card shown. `waiting` is how many more questions are queued behind it.
    pub fn show_card(&self, id: u64, content: CardContent, waiting: usize) {
        self.send(Command::Show {
            id,
            content: Box::new(content),
            waiting,
        });
    }

    /// The program's icon, once it has been read.
    pub fn set_icon(&self, id: u64, icon: IconImage) {
        self.send(Command::Icon { id, icon });
    }

    pub fn set_waiting(&self, id: u64, waiting: usize) {
        self.send(Command::Waiting { id, waiting });
    }

    /// Hide the card if it is still the one shown.
    pub fn hide_card(&self, id: u64) {
        self.send(Command::Hide { id });
    }

    pub fn set_appearance(&self, appearance: Appearance) {
        self.send(Command::Appearance(appearance));
    }

    /// Semwright is about to send keyboard or mouse input of its own, or has just finished. Where
    /// the system does not say who made the input, activity in between and right after is not
    /// reported as a person's.
    pub fn own_input(&self, active: bool) {
        self.send(Command::OwnInput(active));
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        self.services = None;
        self.send(Command::End);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn stop_and_pause_outlive_the_display_however_it_ends() {
        let ends: [fn(&mut Inbox) -> Outcome<()>; 2] = [
            |_| Err(Failure("lost")),
            |_| panic!("a fault in the surface"),
        ];
        for run in ends {
            let (_wake, woken) = UnixStream::pair().unwrap();
            let (line, commands) = mpsc::channel();
            for command in [
                Command::Pause,
                Command::OwnInput(true),
                Command::Resume,
                Command::Stop,
                Command::End,
                Command::Stop,
            ] {
                line.send(command).unwrap();
            }
            let seen = Rc::new(RefCell::new(Vec::new()));
            let heard = seen.clone();
            let events: Events = Rc::new(move |event| heard.borrow_mut().push(event));
            let lost = AtomicBool::new(false);
            supervise(Inbox { commands, woken }, &events, &lost, run);
            assert!(lost.load(Ordering::Acquire));
            assert_eq!(
                *seen.borrow(),
                [
                    DesktopEvent::Closed,
                    DesktopEvent::Pause,
                    DesktopEvent::Resume,
                    DesktopEvent::Stop
                ]
            );
        }
    }
}
