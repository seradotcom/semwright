//! What a Linux desktop offers over D-Bus and the card's own display does not: dark mode, the
//! stop shortcut on Wayland, and on GNOME, whether someone is using the computer.
//!
//! None of it is needed to show a card, so anything missing here is left out in silence, and
//! [`crate::Desktop`] reports what there is. Each service has a thread that sleeps until its
//! desktop has news; closing the connection ends them all.
//!
//! The D-Bus library waits by blocking, which panics on a thread that runs an async runtime, as
//! the broker's do. So nothing here calls it on the caller's thread; see [`apart`].
use crate::{
    Appearance,
    linux::{Command, Line},
    tray_linux::{Tray, announce},
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Once},
    time::Duration,
};
use zbus::{
    blocking::{Connection, Proxy, connection::Builder},
    zvariant::{OwnedObjectPath, OwnedValue, Value},
};

/// A desktop service that does not answer in this time is not waited for.
const PATIENCE: Duration = Duration::from_secs(3);
/// How often GNOME is asked for news while someone is active.
const ACTIVITY_INTERVAL: Duration = Duration::from_millis(250);
/// After this long without input nobody is asked again until there is some.
const QUIET: Duration = Duration::from_secs(2);

/// The name for a `.desktop` file that says who asks. Desktops that insist on one refuse the
/// shortcut until it is installed.
const APPLICATION: &str = "io.github.seradotcom.Semwright";
const STOP: &str = "stop";

/// How the stop shortcut is pressed, once the desktop has given it to Semwright.
pub(crate) type Shortcut = Arc<Mutex<Option<String>>>;

/// Run `work` on a thread of its own and wait for it.
fn apart<T: Send>(work: impl FnOnce() -> T + Send) -> Option<T> {
    std::thread::scope(|threads| {
        let thread = std::thread::Builder::new().spawn_scoped(threads, work);
        thread.ok()?.join().ok()
    })
}

type Options<'a> = HashMap<&'a str, Value<'a>>;
type Answer = HashMap<String, OwnedValue>;
type Bound = Vec<(String, Answer)>;

pub(crate) struct Services {
    connection: Connection,
    /// Told to the portal before anything is asked of it, and off the caller's thread, because
    /// the first call may have to start it.
    introduced: Arc<Once>,
    tray: Option<Tray>,
}

impl Services {
    pub fn connect() -> Option<Self> {
        let connection = apart(|| {
            let builder = Builder::session().ok()?.method_timeout(PATIENCE);
            builder.build().ok()
        })??;
        Some(Self {
            connection,
            introduced: Arc::new(Once::new()),
            tray: None,
        })
    }

    fn spawn(
        &self,
        name: &str,
        service: impl FnOnce(Connection) -> zbus::Result<()> + Send + 'static,
    ) {
        let connection = self.connection.clone();
        // A service that cannot start is the same as one the desktop does not have.
        let _ = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let _ = service(connection);
            });
    }

    /// Follow the desktop's light or dark preference.
    pub fn follow_appearance(&self, card: Line) {
        let introduced = self.introduced.clone();
        self.spawn("semwright-theme", move |bus| {
            introduced.call_once(|| introduce(&bus));
            appearance(&bus, &card)
        });
    }

    /// Report when someone uses the computer, if this desktop is GNOME. Returns whether it is.
    pub fn watch_activity(&self, card: Line) -> bool {
        let watched = apart(|| {
            idle_monitor(&self.connection)
                .and_then(|monitor| idle_time(&monitor))
                .is_ok()
        });
        let watched = watched.unwrap_or_default();
        if watched {
            self.spawn("semwright-activity", move |bus| activity(&bus, &card));
        }
        watched
    }

    /// Put the status icon in the desktop's panel, if it has one for that.
    pub fn place_tray(&mut self, card: Line, shortcut: Shortcut) {
        let (tray, news) = Tray::new(card, shortcut);
        let revision = tray.revision();
        self.tray = Some(tray.clone());
        self.spawn("semwright-tray", move |bus| tray.keep_placed(&bus));
        self.spawn("semwright-tray-news", move |bus| {
            announce(&bus, &revision, &news)
        });
    }

    pub fn tray(&self) -> Option<&Tray> {
        self.tray.as_ref()
    }

    /// Ask the desktop for the stop shortcut. It may ask the person, for as long as they like.
    pub fn ask_for_shortcut(&self, card: Line, shortcut: Shortcut) {
        let introduced = self.introduced.clone();
        let tray = self.tray.clone();
        self.spawn("semwright-shortcut", move |bus| {
            introduced.call_once(|| introduce(&bus));
            let set = |keys| {
                if let Ok(mut shortcut) = shortcut.lock() {
                    *shortcut = keys;
                }
                // The menu names the shortcut.
                if let Some(tray) = &tray {
                    tray.menu_changed();
                }
            };
            let outcome = stop_shortcut(&bus, &card, set);
            set(None);
            outcome
        });
    }
}

impl Drop for Services {
    fn drop(&mut self) {
        let connection = self.connection.clone();
        let _ = apart(|| connection.close());
    }
}

fn portal<'a>(bus: &Connection, interface: &'a str) -> zbus::Result<Proxy<'a>> {
    Proxy::new(
        bus,
        "org.freedesktop.portal.Desktop",
        "/org/freedesktop/portal/desktop",
        interface,
    )
}

fn introduce(bus: &Connection) {
    // Older portals have no register, and do without a name.
    let _ = portal(bus, "org.freedesktop.host.portal.Registry")
        .and_then(|registry| registry.call_method("Register", &(APPLICATION, Options::new())));
}

fn appearance(bus: &Connection, card: &Line) -> zbus::Result<()> {
    const PLACE: (&str, &str) = ("org.freedesktop.appearance", "color-scheme");
    let tell = |value: &Value<'_>| card.send(Command::Appearance(scheme(value)));
    let settings = portal(bus, "org.freedesktop.portal.Settings")?;
    // Listening first, so no change is missed in between.
    let changes = settings.receive_signal("SettingChanged")?;
    // `ReadOne` replaced `Read`, which every version still has.
    let value: OwnedValue = settings.call("Read", &PLACE)?;
    tell(&value);
    for change in changes {
        let body = change.body();
        let (place, key, value): (&str, &str, Value<'_>) = body.deserialize()?;
        if (place, key) == PLACE {
            tell(&value);
        }
    }
    Ok(())
}

/// `Read` wraps its answer in one variant more than the change signal does.
fn scheme(value: &Value<'_>) -> Appearance {
    match value {
        Value::Value(inner) => scheme(inner),
        Value::U32(1) => Appearance::Dark,
        _ => Appearance::Light,
    }
}

fn idle_monitor(bus: &Connection) -> zbus::Result<Proxy<'static>> {
    Proxy::new(
        bus,
        "org.gnome.Mutter.IdleMonitor",
        "/org/gnome/Mutter/IdleMonitor/Core",
        "org.gnome.Mutter.IdleMonitor",
    )
}

fn idle_time(monitor: &Proxy<'_>) -> zbus::Result<Duration> {
    monitor.call("GetIdletime", &()).map(Duration::from_millis)
}

fn activity(bus: &Connection, card: &Line) -> zbus::Result<()> {
    let monitor = idle_monitor(bus)?;
    let mut fired = monitor.receive_signal("WatchFired")?;
    loop {
        let idle = idle_time(&monitor)?;
        if idle < ACTIVITY_INTERVAL {
            card.send(Command::Activity);
        }
        if idle < QUIET {
            std::thread::sleep(ACTIVITY_INTERVAL);
            continue;
        }
        let watch: u32 = monitor.call("AddUserActiveWatch", &())?;
        loop {
            let Some(signal) = fired.next() else {
                return Ok(());
            };
            if signal.body().deserialize::<u32>()? == watch {
                break;
            }
        }
    }
}

fn stop_shortcut(bus: &Connection, card: &Line, set: impl Fn(Option<String>)) -> zbus::Result<()> {
    let shortcuts = portal(bus, "org.freedesktop.portal.GlobalShortcuts")?;
    let created = ask(bus, "semwright_session", |options| {
        let mut options = options;
        options.insert("session_handle_token", "semwright".into());
        shortcuts.call::<_, _, OwnedObjectPath>("CreateSession", &(options,))
    })?;
    let Some(session) = created
        .get("session_handle")
        .and_then(|session| session.downcast_ref::<&str>().ok())
        .and_then(|session| OwnedObjectPath::try_from(session).ok())
    else {
        return Ok(());
    };
    // Listening first, so neither a press nor a change of keys is missed.
    let news = shortcuts.receive_all_signals()?;
    let wanted: Options<'_> = HashMap::from([
        ("description", "Stop everything Semwright is doing".into()),
        ("preferred_trigger", "CTRL+ALT+SHIFT+s".into()),
    ]);
    let mut bound = ask(bus, "semwright_shortcut", |options| {
        shortcuts.call::<_, _, OwnedObjectPath>(
            "BindShortcuts",
            &(&session, [(STOP, &wanted)].as_slice(), "", options),
        )
    })?;
    if let Some(bound) = bound.remove("shortcuts") {
        set(trigger(bound.try_into()?));
    }
    for news in news {
        let header = news.header();
        let body = news.body();
        match header.member().map(|name| name.as_str()) {
            Some("Activated") => {
                let (from, id, _, _): (OwnedObjectPath, &str, u64, Answer) = body.deserialize()?;
                if from == session && id == STOP {
                    card.send(Command::Stop);
                }
            }
            Some("ShortcutsChanged") => {
                let (from, bound): (OwnedObjectPath, Bound) = body.deserialize()?;
                if from == session {
                    set(trigger(bound));
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// How the person presses the stop shortcut, in the desktop's words. Nothing when it has no
/// keys or the desktop does not say which: better than telling them the wrong ones.
fn trigger(bound: Bound) -> Option<String> {
    let (_, details) = bound.into_iter().find(|(id, _)| id == STOP)?;
    let keys: &str = details.get("trigger_description")?.downcast_ref().ok()?;
    (!keys.is_empty()).then(|| keys.to_owned())
}

/// Make a portal request and wait for its answer, which comes as a signal. An error when the
/// person or the desktop refuses.
fn ask(
    bus: &Connection,
    token: &str,
    request: impl FnOnce(Options<'_>) -> zbus::Result<OwnedObjectPath>,
) -> zbus::Result<Answer> {
    let name = bus
        .unique_name()
        .map(|name| name.as_str())
        .unwrap_or_default();
    let caller = name.trim_start_matches(':').replace('.', "_");
    // The place is known before the request, so a quick answer is not missed.
    let answers = Proxy::new(
        bus,
        "org.freedesktop.portal.Desktop",
        format!("/org/freedesktop/portal/desktop/request/{caller}/{token}"),
        "org.freedesktop.portal.Request",
    )?;
    let mut answers = answers.receive_signal("Response")?;
    request(HashMap::from([("handle_token", token.into())]))?;
    let answer = answers
        .next()
        .ok_or_else(|| zbus::Error::Failure("the desktop left".into()))?;
    let (refused, answer): (u32, Answer) = answer.body().deserialize()?;
    if refused == 0 {
        Ok(answer)
    } else {
        Err(zbus::Error::Failure("the desktop refused".into()))
    }
}
