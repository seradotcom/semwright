//! The status icon on Linux: a StatusNotifierItem and its menu, which the desktop's own panel
//! draws. KDE Plasma and most panels have a place for it; GNOME needs an extension for it.
//!
//! The panel reports what was chosen over D-Bus, and so can any other program of the session.
//! A choice here is therefore not proof of a person, which the caller has to allow for before
//! it lets "Resume" undo a pause.
use crate::{
    Indicator, draw,
    linux::{Command, Line},
    services::Shortcut,
    tray::{STOP_LABEL, Status, pause_label},
};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc::{self, Receiver, Sender},
    },
};
use zbus::{
    blocking::{Connection, Proxy},
    interface,
    zvariant::{ObjectPath, OwnedValue, StructureBuilder, Value},
};

const ITEM: &str = "/StatusNotifierItem";
const ITEM_INTERFACE: &str = "org.kde.StatusNotifierItem";
const MENU: &str = "/StatusNotifierItem/Menu";
const MENU_INTERFACE: &str = "com.canonical.dbusmenu";
const WATCHER: &str = "org.kde.StatusNotifierWatcher";
/// The panel picks the nearest size and scales it.
const SIZES: [i32; 3] = [22, 32, 64];

const SUMMARY: i32 = 1;
const LINE: i32 = 2;
const PAUSE: i32 = 3;
const RESUME: i32 = 4;
const STOP: i32 = 5;

/// The icon, for the thread that owns the surface.
#[derive(Clone)]
pub(crate) struct Tray {
    shared: Arc<Shared>,
    changed: Sender<()>,
}

struct Shared {
    status: Mutex<Status>,
    shortcut: Shortcut,
    card: Line,
    revision: Arc<AtomicU32>,
    placed: AtomicBool,
}

impl Shared {
    fn status(&self) -> MutexGuard<'_, Status> {
        self.status.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The item that is there to pause or resume now.
    fn toggle(&self) -> i32 {
        if self.status().paused { RESUME } else { PAUSE }
    }

    fn items(&self) -> [i32; 4] {
        [SUMMARY, LINE, self.toggle(), STOP]
    }

    fn properties(&self, item: i32) -> HashMap<&'static str, Value<'static>> {
        let label = |label: String| HashMap::from([("label", Value::from(plain(&label)))]);
        match item {
            SUMMARY => {
                let mut summary = label(self.status().summary.clone());
                summary.insert("enabled", false.into());
                summary
            }
            LINE => HashMap::from([("type", "separator".into())]),
            PAUSE => label(pause_label(false).into()),
            RESUME => label(pause_label(true).into()),
            STOP => {
                let shortcut = self.shortcut.lock().unwrap_or_else(PoisonError::into_inner);
                label(match &*shortcut {
                    Some(keys) => format!("{STOP_LABEL} ({keys})"),
                    None => STOP_LABEL.into(),
                })
            }
            _ => HashMap::from([("children-display", "submenu".into())]),
        }
    }
}

/// A menu label whose underscores do not mark shortcut letters.
fn plain(label: &str) -> String {
    label.replace('_', "__")
}

impl Tray {
    /// The icon, and the changes that [`announce`] passes on.
    pub fn new(card: Line, shortcut: Shortcut) -> (Self, Receiver<()>) {
        let (changed, news) = mpsc::channel();
        let shared = Arc::new(Shared {
            status: Mutex::default(),
            shortcut,
            card,
            revision: Arc::new(AtomicU32::new(1)),
            placed: AtomicBool::new(false),
        });
        (Self { shared, changed }, news)
    }

    /// Whether a panel has taken the icon.
    pub fn placed(&self) -> bool {
        self.shared.placed.load(Ordering::Relaxed)
    }

    pub fn set(&self, status: Status) {
        *self.shared.status() = status;
        self.menu_changed();
    }

    /// The number of the menu's current contents.
    pub fn revision(&self) -> Arc<AtomicU32> {
        self.shared.revision.clone()
    }

    /// The panel has to read the menu again.
    pub fn menu_changed(&self) {
        self.shared.revision.fetch_add(1, Ordering::Relaxed);
        let _ = self.changed.send(());
    }

    /// Offer the icon to the panel, and again to each one that takes its place.
    pub fn keep_placed(&self, bus: &Connection) -> zbus::Result<()> {
        // Inside `block_on`, because the first object starts a task on zbus's own runtime.
        zbus::block_on(async {
            let server = bus.inner().object_server();
            server.at(ITEM, Item(self.shared.clone())).await?;
            server.at(MENU, Menu(self.shared.clone())).await
        })?;
        let watcher = Proxy::new(bus, WATCHER, "/StatusNotifierWatcher", WATCHER)?;
        // Not `receive_owner_changed`: its iterator panics when it is dropped outside zbus's
        // runtime, as it is here.
        let names = Proxy::new(
            bus,
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
        )?;
        let owners = names.receive_signal_with_args("NameOwnerChanged", &[(0, WATCHER)])?;
        let name = bus.unique_name().map(|name| name.to_string());
        let name = name.unwrap_or_default();
        let offer = || {
            let taken = watcher.call_method("RegisterStatusNotifierItem", &name);
            self.shared.placed.store(taken.is_ok(), Ordering::Relaxed);
        };
        offer();
        for owner in owners {
            let body = owner.body();
            let (_, _, owner): (&str, &str, &str) = body.deserialize()?;
            if owner.is_empty() {
                self.shared.placed.store(false, Ordering::Relaxed);
            } else {
                offer();
            }
        }
        self.shared.placed.store(false, Ordering::Relaxed);
        Ok(())
    }
}

/// Tell the panel to read the icon and its menu again after each change.
pub(crate) fn announce(
    bus: &Connection,
    revision: &AtomicU32,
    changes: &Receiver<()>,
) -> zbus::Result<()> {
    while changes.recv().is_ok() {
        // One reading covers all the changes so far.
        while changes.try_recv().is_ok() {}
        let signal = |name| bus.emit_signal(None::<&str>, ITEM, ITEM_INTERFACE, name, &());
        signal("NewIcon")?;
        signal("NewToolTip")?;
        signal("NewTitle")?;
        let body = (revision.load(Ordering::Relaxed), 0i32);
        bus.emit_signal(None::<&str>, MENU, MENU_INTERFACE, "LayoutUpdated", &body)?;
    }
    Ok(())
}

struct Item(Arc<Shared>);

/// Width, height and pixels: alpha, red, green and blue for each.
type Picture = (i32, i32, Vec<u8>);

fn pictures(indicator: Indicator) -> Vec<Picture> {
    SIZES
        .into_iter()
        .filter_map(|size| {
            let picture = draw::status_icon(size, indicator, false)?;
            let pixels = picture.pixels().iter().flat_map(|pixel| {
                let color = pixel.demultiply();
                [color.alpha(), color.red(), color.green(), color.blue()]
            });
            Some((size, size, pixels.collect()))
        })
        .collect()
}

#[interface(name = "org.kde.StatusNotifierItem")]
impl Item {
    #[zbus(property)]
    fn category(&self) -> &str {
        "ApplicationStatus"
    }
    #[zbus(property)]
    fn id(&self) -> &str {
        "semwright"
    }
    #[zbus(property(emits_changed_signal = "false"))]
    fn title(&self) -> String {
        self.0.status().summary.clone()
    }
    /// Always in view: hiding it would hide the way to stop.
    #[zbus(property)]
    fn status(&self) -> &str {
        "Active"
    }
    #[zbus(property)]
    fn window_id(&self) -> i32 {
        0
    }
    #[zbus(property)]
    fn icon_name(&self) -> &str {
        ""
    }
    #[zbus(property(emits_changed_signal = "false"))]
    fn icon_pixmap(&self) -> Vec<Picture> {
        let indicator = self.0.status().indicator;
        pictures(indicator)
    }
    #[zbus(property)]
    fn overlay_icon_name(&self) -> &str {
        ""
    }
    #[zbus(property)]
    fn overlay_icon_pixmap(&self) -> Vec<Picture> {
        Vec::new()
    }
    #[zbus(property)]
    fn attention_icon_name(&self) -> &str {
        ""
    }
    #[zbus(property)]
    fn attention_icon_pixmap(&self) -> Vec<Picture> {
        Vec::new()
    }
    #[zbus(property)]
    fn attention_movie_name(&self) -> &str {
        ""
    }
    #[zbus(property(emits_changed_signal = "false"))]
    fn tool_tip(&self) -> (String, Vec<Picture>, String, String) {
        let summary = self.0.status().summary.clone();
        (String::new(), Vec::new(), summary, String::new())
    }
    /// A click opens the menu, whichever button it was.
    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn menu(&self) -> ObjectPath<'static> {
        ObjectPath::from_static_str_unchecked(MENU)
    }
    fn activate(&self, _x: i32, _y: i32) {}
    fn secondary_activate(&self, _x: i32, _y: i32) {}
    fn context_menu(&self, _x: i32, _y: i32) {}
    fn scroll(&self, _delta: i32, _orientation: &str) {}
}

struct Menu(Arc<Shared>);

type Properties = HashMap<&'static str, Value<'static>>;
/// An item, its properties, and the items inside it.
type Layout = (i32, Properties, Vec<Value<'static>>);

impl Menu {
    fn chosen(&self, item: i32, event: &str) {
        if event != "clicked" {
            return;
        }
        // A panel can still show the menu from before a change, where the choice was the
        // opposite one.
        if item == self.0.toggle() {
            self.0.card.send(match item {
                RESUME => Command::Resume,
                _ => Command::Pause,
            });
        } else if item == STOP {
            self.0.card.send(Command::Stop);
        }
    }
}

#[interface(name = "com.canonical.dbusmenu")]
impl Menu {
    #[zbus(property)]
    fn version(&self) -> u32 {
        3
    }
    #[zbus(property)]
    fn text_direction(&self) -> &str {
        "ltr"
    }
    #[zbus(property)]
    fn status(&self) -> &str {
        "normal"
    }
    #[zbus(property)]
    fn icon_theme_path(&self) -> Vec<String> {
        Vec::new()
    }
    fn get_layout(&self, parent: i32, depth: i32, _names: Vec<String>) -> (u32, Layout) {
        let inside = if parent == 0 && depth != 0 {
            let items = self.0.items().into_iter().map(|item| {
                let item = StructureBuilder::new()
                    .add_field(item)
                    .add_field(self.0.properties(item))
                    .add_field(Vec::<Value<'_>>::new())
                    .build();
                item.map(Value::from)
            });
            items.filter_map(Result::ok).collect()
        } else {
            Vec::new()
        };
        let revision = self.0.revision.load(Ordering::Relaxed);
        (revision, (parent, self.0.properties(parent), inside))
    }
    fn get_group_properties(&self, items: Vec<i32>, _names: Vec<String>) -> Vec<(i32, Properties)> {
        let items = if items.is_empty() {
            self.0.items().to_vec()
        } else {
            items
        };
        items
            .into_iter()
            .take(16)
            .map(|item| (item, self.0.properties(item)))
            .collect()
    }
    fn get_property(&self, item: i32, name: &str) -> zbus::fdo::Result<Value<'static>> {
        self.0
            .properties(item)
            .remove(name)
            .ok_or_else(|| zbus::fdo::Error::InvalidArgs("no such property".into()))
    }
    fn event(&self, item: i32, event: &str, _data: OwnedValue, _time: u32) {
        self.chosen(item, event);
    }
    fn event_group(&self, events: Vec<(i32, String, OwnedValue, u32)>) -> Vec<i32> {
        for (item, event, _, _) in events.iter().take(16) {
            self.chosen(*item, event);
        }
        Vec::new()
    }
    fn about_to_show(&self, _item: i32) -> bool {
        false
    }
    fn about_to_show_group(&self, _items: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        (Vec::new(), Vec::new())
    }
}
