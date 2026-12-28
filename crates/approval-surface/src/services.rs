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
use futures_util::{
    StreamExt,
    future::{Either, select},
    stream,
};
use std::{
    collections::HashMap,
    pin::pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc::{self, RecvTimeoutError, Sender},
    },
    time::Duration,
};
use zbus::{
    Connection, OwnedObjectPath, OwnedVariant, Proxy, Variant, block_on, connection::Builder, fdo,
};

/// A desktop service that does not answer in this time is not waited for.
const PATIENCE: Duration = Duration::from_secs(3);
/// How often GNOME is asked for news while someone is active.
const ACTIVITY_INTERVAL: Duration = Duration::from_millis(250);
/// After this long without input nobody is asked again until there is some.
const QUIET: Duration = Duration::from_secs(2);

/// How long to wait before trying a service that failed again.
const RETRY: Duration = Duration::from_secs(1);

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const IDLE_MONITOR: &str = "org.gnome.Mutter.IdleMonitor";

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

type Options<'a> = HashMap<&'a str, Variant<'a>>;
type Answer = HashMap<String, OwnedVariant>;
type Bound = Vec<(String, Answer)>;

pub(crate) struct Services {
    connection: Connection,
    tray: Option<Tray>,
    /// Whether the desktop has been asked for the shortcut and the answer still stands.
    asked: Arc<AtomicBool>,
    /// Dropped with this value, which ends the wait before a service is tried again.
    running: Option<Sender<()>>,
}

impl Services {
    pub fn connect() -> Option<Self> {
        let connection = apart(|| {
            let builder = Builder::session().method_timeout(PATIENCE);
            block_on(builder.build()).ok()
        })??;
        Some(Self {
            connection,
            tray: None,
            asked: Arc::default(),
            running: None,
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
        self.spawn("semwright-theme", move |bus| {
            block_on(async {
                introduce(&bus).await;
                appearance(&bus, &card).await
            })
        });
    }

    /// Report when someone uses the computer, if this desktop is GNOME. `working` says whether
    /// that can be relied on now.
    pub fn watch_activity(&mut self, card: Line, working: Arc<AtomicBool>) {
        let gnome = apart(|| {
            block_on(async {
                let bus = fdo::DBusProxy::new(&self.connection).await.ok()?;
                let name = IDLE_MONITOR.try_into().ok()?;
                let gnome = bus.name_has_owner(name).await.ok()?;
                let answers = gnome && idle_time(&self.connection).await.is_ok();
                working.store(answers, Ordering::Relaxed);
                Some(gnome)
            })
        });
        if gnome.flatten() != Some(true) {
            return;
        }
        let (running, ended) = mpsc::channel();
        self.running = Some(running);
        self.spawn("semwright-activity", move |bus| {
            loop {
                let _ = activity(&bus, &card, &working);
                working.store(false, Ordering::Relaxed);
                if ended.recv_timeout(RETRY) != Err(RecvTimeoutError::Timeout) {
                    return Ok(());
                }
            }
        });
    }

    /// Put the status icon in the desktop's panel, if it has one for that.
    pub fn place_tray(&mut self, card: Line, shortcut: Shortcut) {
        let (tray, news) = Tray::new(card, shortcut);
        let revision = tray.revision();
        self.tray = Some(tray.clone());
        self.spawn("semwright-tray", move |bus| {
            block_on(tray.keep_placed(&bus))
        });
        self.spawn("semwright-tray-news", move |bus| {
            announce(&bus, &revision, &news)
        });
    }

    pub fn tray(&self) -> Option<&Tray> {
        self.tray.as_ref()
    }

    /// Ask the desktop for the stop shortcut. It may ask the person, for as long as they like.
    /// Does nothing while an earlier request still stands.
    pub fn ask_for_shortcut(&self, card: Line, shortcut: Shortcut) {
        if self.asked.swap(true, Ordering::Relaxed) {
            return;
        }
        let asked = self.asked.clone();
        let tray = self.tray.clone();
        self.spawn("semwright-shortcut", move |bus| {
            // Again each time, because the portal may have been started again since.
            let known = block_on(introduce(&bus));
            let set = |keys| {
                if let Ok(mut shortcut) = shortcut.lock() {
                    *shortcut = keys;
                }
                // The menu names the shortcut.
                if let Some(tray) = &tray {
                    tray.menu_changed();
                }
            };
            // Without a name the shortcut is never kept, and KDE Plasma 5 opens its settings
            // each time without a place to set it.
            let outcome = if known {
                block_on(stop_shortcut(&bus, &card, set))
            } else {
                Err(failed("the desktop does not know who asks"))
            };
            // First, so that whoever sees it gone can ask again.
            asked.store(false, Ordering::Relaxed);
            set(None);
            outcome
        });
    }
}

impl Drop for Services {
    fn drop(&mut self) {
        self.running = None;
        let connection = self.connection.clone();
        let _ = apart(|| block_on(connection.close()));
    }
}

async fn portal<'a>(bus: &Connection, interface: &'a str) -> zbus::Result<Proxy<'a>> {
    Proxy::new(bus, PORTAL, "/org/freedesktop/portal/desktop", interface).await
}

/// Tell the portal who is asking. False when it cannot be told: portals before 1.20 have no
/// register, and give their desktop no name for Semwright.
async fn introduce(bus: &Connection) -> bool {
    let told = async {
        let registry = portal(bus, "org.freedesktop.host.portal.Registry").await?;
        let who = (APPLICATION, Options::new());
        registry.call_method("Register", &who).await
    };
    match told.await {
        Ok(_) => true,
        // Refused by a register that is there, such as when it already knows.
        Err(zbus::Error::MethodError(..)) => true,
        Err(zbus::Error::FDO(error)) => !matches!(
            *error,
            fdo::Error::UnknownMethod(_)
                | fdo::Error::UnknownInterface(_)
                | fdo::Error::UnknownObject(_)
                | fdo::Error::ServiceUnknown(_)
        ),
        Err(_) => false,
    }
}

async fn appearance(bus: &Connection, card: &Line) -> zbus::Result<()> {
    const PLACE: (&str, &str) = ("org.freedesktop.appearance", "color-scheme");
    let tell = |value: &Variant<'_>| card.send(Command::Appearance(scheme(value)));
    let settings = portal(bus, "org.freedesktop.portal.Settings").await?;
    // Listening first, so no change is missed in between.
    let mut changes = settings.receive_signal("SettingChanged").await?;
    // `ReadOne` replaced `Read`, which every version still has.
    let value: OwnedVariant = settings.call("Read", &PLACE).await?;
    tell(&value);
    while let Some(change) = changes.next().await {
        let body = change.body();
        let (place, key, value): (&str, &str, Variant<'_>) = body.deserialize()?;
        if (place, key) == PLACE {
            tell(&value);
        }
    }
    Ok(())
}

/// `Read` wraps its answer in one variant more than the change signal does.
fn scheme(value: &Variant<'_>) -> Appearance {
    match value {
        Variant::Variant(inner) => scheme(inner),
        Variant::U32(1) => Appearance::Dark,
        _ => Appearance::Light,
    }
}

/// Ends when the program that owns `name` now leaves the bus. Signals of the next owner would
/// arrive as if nothing had happened, but what the last one was asked for is gone.
async fn left(bus: &Connection, name: &str) -> zbus::Result<impl Future<Output = ()>> {
    let names = fdo::DBusProxy::new(bus).await?;
    let changes = names
        .receive_name_owner_changed_with_args(&[(0, name)])
        .await?;
    Ok(async move {
        let mut changes = pin!(changes);
        while let Some(change) = changes.next().await {
            if change
                .args()
                .is_ok_and(|change| change.old_owner().is_some())
            {
                return;
            }
        }
    })
}

fn failed(why: &str) -> zbus::Error {
    zbus::Error::Failure(why.into())
}

async fn idle_monitor(bus: &Connection) -> zbus::Result<Proxy<'static>> {
    Proxy::new(
        bus,
        IDLE_MONITOR,
        "/org/gnome/Mutter/IdleMonitor/Core",
        IDLE_MONITOR,
    )
    .await
}

async fn idle_time(bus: &Connection) -> zbus::Result<Duration> {
    idle_monitor(bus)
        .await?
        .call("GetIdletime", &())
        .await
        .map(Duration::from_millis)
}

/// Report use until something fails.
fn activity(bus: &Connection, card: &Line, working: &AtomicBool) -> zbus::Result<()> {
    loop {
        let idle = block_on(idle_time(bus))?;
        working.store(true, Ordering::Relaxed);
        if idle < ACTIVITY_INTERVAL {
            card.send(Command::Activity);
        }
        if idle < QUIET {
            std::thread::sleep(ACTIVITY_INTERVAL);
        } else {
            block_on(async { next_use(bus, &idle_monitor(bus).await?).await })?;
        }
    }
}

/// Wait until someone uses the computer.
async fn next_use(bus: &Connection, monitor: &Proxy<'_>) -> zbus::Result<()> {
    let mut gone = pin!(left(bus, IDLE_MONITOR).await?);
    let mut fired = monitor.receive_signal("WatchFired").await?;
    let watch: u32 = monitor.call("AddUserActiveWatch", &()).await?;
    loop {
        let Either::Left((Some(signal), _)) = select(fired.next(), &mut gone).await else {
            return Err(failed("the desktop left"));
        };
        if signal.body().deserialize::<u32>()? == watch {
            return Ok(());
        }
    }
}

/// Get the shortcut and report it for as long as the desktop keeps it.
async fn stop_shortcut(
    bus: &Connection,
    card: &Line,
    set: impl Fn(Option<String>),
) -> zbus::Result<()> {
    // Never the same names twice: an earlier session may not have ended yet.
    static REQUESTS: AtomicU32 = AtomicU32::new(0);
    let number = REQUESTS.fetch_add(1, Ordering::Relaxed);
    let shortcuts = Proxy::new(
        bus,
        PORTAL,
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.portal.GlobalShortcuts",
    )
    .await?;
    let gone = pin!(left(bus, PORTAL).await?);
    let kept = pin!(async {
        let created = ask(
            bus,
            &format!("semwright_session_{number}"),
            async |options| {
                let mut options = options;
                let token = format!("semwright_{number}");
                options.insert("session_handle_token", token.into());
                shortcuts.call("CreateSession", &(options,)).await
            },
        )
        .await?;
        let session = created
            .get("session_handle")
            .and_then(|session| session.downcast_ref::<&str>().ok())
            .and_then(|session| OwnedObjectPath::try_from(session).ok())
            .ok_or_else(|| failed("the desktop gave no session"))?;
        let control = Proxy::new(
            bus,
            PORTAL,
            session.clone(),
            "org.freedesktop.portal.Session",
        )
        .await?;
        let outcome = keep_shortcut(bus, &shortcuts, &control, number, card, set).await;
        // Refused, for one. The desktop would otherwise keep the session.
        let _ = control.call_method("Close", &()).await;
        outcome
    });
    match select(kept, gone).await {
        Either::Left((outcome, _)) => outcome,
        Either::Right(_) => Err(failed("the desktop left")),
    }
}

async fn keep_shortcut(
    bus: &Connection,
    shortcuts: &Proxy<'_>,
    control: &Proxy<'_>,
    number: u32,
    card: &Line,
    set: impl Fn(Option<String>),
) -> zbus::Result<()> {
    let session = control.path();
    // Listening first, so nothing is missed.
    let mut news = stream::select(
        shortcuts.receive_all_signals().await?,
        control.receive_signal("Closed").await?,
    );
    let wanted: Options<'_> = HashMap::from([
        ("description", "Stop everything Semwright is doing".into()),
        ("preferred_trigger", "CTRL+ALT+SHIFT+s".into()),
    ]);
    let token = format!("semwright_shortcut_{number}");
    let mut bound = ask(bus, &token, async |options| {
        let wanted = [(STOP, &wanted)];
        let request = (session, wanted.as_slice(), "", options);
        shortcuts.call("BindShortcuts", &request).await
    })
    .await?;
    if let Some(bound) = bound.remove("shortcuts") {
        set(trigger(bound.try_into()?));
    }
    while let Some(news) = news.next().await {
        let header = news.header();
        let body = news.body();
        match header.member().map(|name| name.as_str()) {
            Some("Activated") => {
                let (from, id, _, _): (OwnedObjectPath, &str, u64, Answer) = body.deserialize()?;
                if from.as_str() == session.as_str() && id == STOP {
                    card.send(Command::Stop);
                }
            }
            Some("ShortcutsChanged") => {
                let (from, bound): (OwnedObjectPath, Bound) = body.deserialize()?;
                if from.as_str() == session.as_str() {
                    set(trigger(bound));
                }
            }
            Some("Closed") => break,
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
async fn ask(
    bus: &Connection,
    token: &str,
    request: impl AsyncFnOnce(Options<'_>) -> zbus::Result<OwnedObjectPath>,
) -> zbus::Result<Answer> {
    let name = bus
        .unique_name()
        .map(|name| name.as_str())
        .unwrap_or_default();
    let caller = name.trim_start_matches(':').replace('.', "_");
    // The place is known before the request, so a quick answer is not missed.
    let answers = Proxy::new(
        bus,
        PORTAL,
        format!("/org/freedesktop/portal/desktop/request/{caller}/{token}"),
        "org.freedesktop.portal.Request",
    )
    .await?;
    let mut answers = answers.receive_signal("Response").await?;
    request(HashMap::from([("handle_token", token.into())])).await?;
    let answer = answers
        .next()
        .await
        .ok_or_else(|| failed("the desktop left"))?;
    let (refused, answer): (u32, Answer) = answer.body().deserialize()?;
    if refused == 0 {
        Ok(answer)
    } else {
        Err(failed("the desktop refused"))
    }
}
