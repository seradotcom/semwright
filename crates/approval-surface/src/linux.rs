//! The card's thread on Linux, over Wayland's layer shell where the desktop has it and X11
//! otherwise. GNOME has no layer shell, so its Wayland session is reached through XWayland.
use crate::{
    Appearance, CardContent, ClickProof, DesktopEvent, IconImage, model::Model, text::Fonts,
    wayland, x11,
};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use semwright_types::{Error, Result};
use std::{
    io::{Read, Write},
    os::{fd::BorrowedFd, unix::net::UnixStream},
    sync::{
        Mutex,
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
    OwnInput,
}

pub(crate) type Events = Box<dyn Fn(DesktopEvent) + Send>;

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
    commands: Option<mpsc::Sender<Command>>,
    wake: Mutex<UnixStream>,
    thread: Option<JoinHandle<()>>,
    started: Started,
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
            Ok(command) => Ok(Some(command)),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(()),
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

    fn run(&mut self, inbox: Inbox) -> Outcome<()> {
        match self {
            Self::X11(ui) => ui.run(inbox),
            Self::Wayland(ui) => ui.run(inbox),
        }
    }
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
        let thread = std::thread::Builder::new()
            .name("semwright-desktop".into())
            .spawn(move || match Layer::connect(&display, Box::new(events)) {
                Ok(mut layer) => {
                    let _ = ready.send(Ok(layer.started()));
                    // A lost display ends the surface; open questions then expire unanswered.
                    let _ = layer.run(inbox);
                }
                Err(error) => {
                    let _ = ready.send(Err(error));
                }
            })
            .map_err(|_| Error::unavailable("The desktop approval thread could not start"))?;
        let started = started
            .recv()
            .unwrap_or_else(|_| Err(Error::unavailable("The desktop approval thread stopped")));
        match started {
            Ok(started) => Ok(Self {
                commands: Some(commands),
                wake: Mutex::new(wake),
                thread: Some(thread),
                started,
            }),
            Err(error) => {
                let _ = thread.join();
                Err(error)
            }
        }
    }

    /// Whether this surface registered the global stop shortcut. Another program may own it,
    /// and Wayland leaves shortcuts to the desktop.
    pub fn shortcut_registered(&self) -> bool {
        self.started.shortcut
    }

    /// What this display lets the card prove about a click.
    pub fn click_proof(&self) -> ClickProof {
        self.started.proof
    }

    /// Whether this display reports that a person is using the computer.
    pub fn reports_person_input(&self) -> bool {
        self.started.activity
    }

    /// Whether the surface still works. Once false, no card can be shown or answered.
    pub fn alive(&self) -> bool {
        self.thread
            .as_ref()
            .is_some_and(|thread| !thread.is_finished())
    }

    fn wake(&self) {
        // A full pipe already wakes the thread.
        if let Ok(mut wake) = self.wake.lock() {
            let _ = wake.write(&[1]);
        }
    }

    fn send(&self, command: Command) {
        if let Some(commands) = &self.commands {
            let _ = commands.send(command);
        }
        self.wake();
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

    /// Semwright is about to send keyboard or mouse input of its own. Where the system does not
    /// say who made the input, activity right after this is not reported as a person's.
    pub fn own_input(&self) {
        self.send(Command::OwnInput);
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        // The closed channel ends the thread.
        self.commands = None;
        self.wake();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
