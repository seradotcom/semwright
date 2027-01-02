//! What the changes of a plan do to datablocks that the plan does not name.
//!
//! The replay in `effect` compares stored values. When Blender repeats a side effect while the
//! changes are replayed, nothing differs at the end, and when a side effect is only a result (a
//! lamp goes where the table it hangs from goes) no stored value changes at all. Both leave the
//! typed list silent. Here the document before the changes is compared with the document after
//! them, by stored values and by where Blender puts and shows every Object, and whatever no change
//! names is reported.
use crate::effect::{
    DatablockId, OpaqueChange, OpaqueKind, RelationTarget, StateDelta, StateDetail, TypedChange,
};
use schemars::JsonSchema;
use semwright_types::{Error, ErrorCode, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// Private bridge commands. `observe` alters the open document, so it is opened again afterwards.
pub const REFERENCES_COMMAND: &str = "driver.blender._effect.references";
pub const KEY_FRAMES_COMMAND: &str = "driver.blender._effect.key_frames";
pub const OBSERVE_COMMAND: &str = "driver.blender._effect.observe";

/// Datablocks named in one report; the count of the rest is always given.
pub const MAX_CONSEQUENCES: usize = 256;
/// Objects one observation shows when hidden and reads for their shape.
pub const MAX_FOCUS: usize = 1024;
/// Frames looked at besides the start, the middle and the end.
pub const MAX_FRAMES: usize = 24;
const MAX_CAUSES: usize = 8;
const MAX_NOT_CHECKED: usize = 16;
/// Blender works in single precision: smaller differences say nothing.
const TOLERANCE: f64 = 1e-4;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    /// Blender created it.
    Created,
    /// Blender removed it.
    Removed,
    /// Stored settings changed, such as a reference to something that is removed. See `settings`.
    Settings,
    /// It ends up in another place.
    Moved,
    /// It ends up turned in another direction.
    Turned,
    /// It ends up in another size.
    Resized,
    /// Its final geometry, its pose or what it instances is another one.
    Reshaped,
    /// It is no longer shown, or no longer rendered.
    Hidden,
    /// It is now shown, or now rendered.
    Shown,
    /// It stays as it is at the current frame, and moves at another one.
    LaterFrames,
    /// It uses something that changes, such as a material, a mesh or the Object that a camera
    /// focuses on, so it can look different.
    Uses,
}

/// One datablock that a plan changes without a change that names it for that.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Consequence {
    pub id: DatablockId,
    pub effects: BTreeSet<Effect>,
    /// Stored properties that end up different, for `settings`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub settings: Vec<String>,
    /// Place before and after, for `moved`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<[f64; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<[f64; 3]>,
    /// Changed datablocks it depends on, the nearest ones. Empty when no reference explains it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub because: Vec<DatablockId>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Consequences {
    pub items: Vec<Consequence>,
    /// Consequences found and not listed in `items`.
    pub more: usize,
    /// What could not be looked at. An empty `items` proves nothing about these.
    pub not_checked: Vec<String>,
}

impl Consequences {
    /// Leave out the second half of what is listed, and count it. False when nothing is left.
    pub fn halve(&mut self) -> bool {
        let keep = self.items.len() / 2;
        self.more += self.items.len() - keep;
        self.items.truncate(keep);
        keep > 0
    }

    /// The report when the document could not be observed at all.
    pub fn unknown(reason: &str) -> Self {
        Self {
            not_checked: vec![format!("what the changes do to other datablocks: {reason}")],
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawReferences {
    ids: Vec<DatablockId>,
    /// `[user, used]` positions in `ids`.
    uses: Vec<[usize; 2]>,
    complete: bool,
}

/// Which datablock uses which, before the changes.
#[derive(Debug, Clone, Default)]
pub struct References {
    uses: BTreeMap<DatablockId, BTreeSet<DatablockId>>,
    users: BTreeMap<DatablockId, BTreeSet<DatablockId>>,
    complete: bool,
}

impl References {
    pub fn parse(value: Value) -> Result<Self> {
        let raw: RawReferences = serde_json::from_value(value).map_err(|_| malformed())?;
        let mut out = Self {
            complete: raw.complete,
            ..Self::default()
        };
        for [user, used] in raw.uses {
            let (Some(user), Some(used)) = (raw.ids.get(user), raw.ids.get(used)) else {
                return Err(malformed());
            };
            out.uses
                .entry(user.clone())
                .or_default()
                .insert(used.clone());
            out.users
                .entry(used.clone())
                .or_default()
                .insert(user.clone());
        }
        Ok(out)
    }

    fn step<'a>(
        map: &'a BTreeMap<DatablockId, BTreeSet<DatablockId>>,
        id: &DatablockId,
    ) -> impl Iterator<Item = &'a DatablockId> {
        map.get(id).into_iter().flatten()
    }

    /// Everything that depends on one of `changed`, however indirectly. A scene holds everything,
    /// so it does not make the rest of its content depend on a change.
    fn dependents<'a>(
        &self,
        changed: impl Iterator<Item = &'a DatablockId>,
    ) -> BTreeSet<DatablockId> {
        let mut found = BTreeSet::new();
        let mut frontier: VecDeque<DatablockId> = changed.cloned().collect();
        while let Some(item) = frontier.pop_front() {
            for user in Self::step(&self.users, &item) {
                if user.root != "scenes" && found.insert(user.clone()) {
                    frontier.push_back(user.clone());
                }
            }
        }
        found
    }

    /// Objects that show `data`, also through what they instance.
    fn shown_by(&self, data: &DatablockId) -> BTreeSet<DatablockId> {
        let mut seen = BTreeSet::new();
        let mut frontier = vec![data];
        while let Some(item) = frontier.pop() {
            for user in Self::step(&self.users, item) {
                // An Object is shown by what instances it, never by an Object that it is only
                // parent or target of.
                let through = item.root != "objects"
                    || matches!(user.root.as_str(), "collections" | "node_groups");
                if user.root != "scenes" && through && seen.insert(user) {
                    frontier.push(user);
                }
            }
        }
        seen.into_iter()
            .filter(|id| id.root == "objects")
            .cloned()
            .collect()
    }

    /// The nearest changed datablocks that `id` depends on. Without one, the nearest that use it: a
    /// collection hides what is in it, and an Object can hand a material to its mesh.
    fn causes(&self, id: &DatablockId, changed: &Touched) -> Vec<DatablockId> {
        for map in [&self.uses, &self.users] {
            let mut seen = BTreeSet::from([id.clone()]);
            let mut level = vec![id.clone()];
            while !level.is_empty() {
                let mut next = Vec::new();
                for item in &level {
                    for other in Self::step(map, item) {
                        if other.root != "scenes" && seen.insert(other.clone()) {
                            next.push(other.clone());
                        }
                    }
                }
                let mut found: Vec<_> = next
                    .iter()
                    .filter(|other| changed.0.contains_key(*other))
                    .cloned()
                    .collect();
                if !found.is_empty() {
                    found.sort();
                    found.truncate(MAX_CAUSES);
                    return found;
                }
                level = next;
            }
        }
        vec![]
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct Place {
    scene: String,
    name: String,
    /// Rows of the final matrix without the last one; `null` when Blender did not work it out.
    matrix: Option<[f64; 12]>,
    shape: Option<String>,
    /// What it instances and how its bones stand, in world space: only comparable while the
    /// Object itself stays where it is.
    drawn: Option<String>,
    shown: bool,
    rendered: bool,
    later: BTreeMap<String, String>,
}

/// Where every Object ends up in one state of the document.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Observation {
    places: Vec<Place>,
    gaps: Vec<String>,
}

impl Observation {
    pub fn parse(value: Value) -> Result<Self> {
        serde_json::from_value(value).map_err(|_| malformed())
    }

    fn index(&self) -> BTreeMap<(&str, &str), &Place> {
        self.places
            .iter()
            .map(|place| ((place.scene.as_str(), place.name.as_str()), place))
            .collect()
    }
}

/// Where the actions of a document have keys. A movement that starts and ends where it was shows
/// only there.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyFrames {
    actions: BTreeMap<String, BTreeSet<i64>>,
    complete: bool,
}

impl KeyFrames {
    pub fn parse(value: Value) -> Result<Self> {
        serde_json::from_value(value).map_err(|_| malformed())
    }

    /// The frames to look at in every state of the document, and how many more have keys. The
    /// actions that `touched` names or that differ between both go first.
    pub fn to_look_at(&self, other: &Self, touched: &Touched) -> (Vec<i64>, usize) {
        let names: BTreeSet<_> = self.actions.keys().chain(other.actions.keys()).collect();
        let (mut first, mut rest) = (BTreeSet::new(), BTreeSet::new());
        for name in names {
            let (a, b) = (self.actions.get(name), other.actions.get(name));
            let id = DatablockId {
                root: "actions".into(),
                name: name.clone(),
            };
            let into = if a != b || touched.0.contains_key(&id) {
                &mut first
            } else {
                &mut rest
            };
            into.extend(a.into_iter().chain(b).flatten().copied());
        }
        let first = spread(first.into_iter().collect(), MAX_FRAMES);
        let rest: Vec<i64> = rest
            .into_iter()
            .filter(|at| !first.0.contains(at))
            .collect();
        let rest = spread(rest, MAX_FRAMES - first.0.len());
        ([first.0, rest.0].concat(), first.1 + rest.1)
    }

    pub fn complete(&self) -> bool {
        self.complete
    }
}

/// At most `room` of these, evenly chosen, and how many were left out.
fn spread(all: Vec<i64>, room: usize) -> (Vec<i64>, usize) {
    if all.len() <= room {
        return (all, 0);
    }
    let chosen: Vec<i64> = (0..room)
        .map(|index| all[index * all.len() / room])
        .collect();
    let left = all.len() - chosen.len();
    (chosen, left)
}

fn malformed() -> Error {
    Error::new(
        ErrorCode::PluginProtocolError,
        "Blender observation has an unexpected shape",
    )
}

/// What a list of changes says by itself: per datablock, the properties it names.
#[derive(Debug, Clone, Default)]
pub struct Touched(BTreeMap<DatablockId, Touch>);

#[derive(Debug, Clone, Default)]
struct Touch {
    properties: BTreeSet<String>,
    created: bool,
    removed: bool,
    /// Put into a collection or taken out of one.
    placed: bool,
    /// Something in it is another one: a value, a pointer, its members or its content.
    altered: bool,
}

impl Touched {
    fn touch(&mut self, id: &DatablockId) -> &mut Touch {
        self.0.entry(id.clone()).or_default()
    }

    pub fn by(typed: &[TypedChange], opaque: &[OpaqueChange]) -> Self {
        let mut out = Self::default();
        for change in typed {
            match change {
                TypedChange::CreateDatablock { id, .. } => out.touch(id).created = true,
                TypedChange::CreateObject {
                    name, collection, ..
                } => {
                    out.touch(&DatablockId {
                        root: "objects".into(),
                        name: name.clone(),
                    })
                    .created = true;
                    if let Some(collection) = collection {
                        let touch = out.touch(collection);
                        touch.altered = true;
                        touch.properties.insert("objects".into());
                    }
                }
                TypedChange::SetProperty { id, property, .. }
                | TypedChange::SetPointer { id, property, .. } => {
                    let touch = out.touch(id);
                    touch.altered = true;
                    touch.properties.insert(property.clone());
                }
                TypedChange::Link {
                    id,
                    property,
                    member,
                }
                | TypedChange::Unlink {
                    id,
                    property,
                    member,
                } => {
                    let touch = out.touch(id);
                    touch.altered = true;
                    touch.properties.insert(property.clone());
                    out.touch(member).placed = true;
                }
                TypedChange::RemoveDatablock { id } => out.touch(id).removed = true,
            }
        }
        for change in opaque {
            let Some(id) = &change.id else { continue };
            let touch = out.touch(id);
            match change.kind {
                OpaqueKind::Added => touch.created = true,
                OpaqueKind::Removed => touch.removed = true,
                _ => {
                    touch.altered = true;
                    touch.properties.extend(change.sections.iter().cloned());
                }
            }
        }
        out
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Objects that one of these changes can reach, to be looked at closely.
    pub fn reach(&self, references: &References) -> BTreeSet<String> {
        references
            .dependents(self.0.keys())
            .iter()
            .chain(self.0.keys())
            .filter(|id| id.root == "objects")
            .map(|id| id.name.clone())
            .collect()
    }

    /// Whether a change names `id` for what `known` says.
    fn says(&self, id: &DatablockId, known: impl Fn(&Touch) -> bool) -> bool {
        self.0
            .get(id)
            .is_some_and(|touch| touch.created || touch.removed || known(touch))
    }
}

/// Properties of an Object that say where it goes.
fn places_it(property: &str) -> bool {
    const STARTS: &[&str] = &[
        "location", "rotation", "scale", "delta_", "matrix_", "parent",
    ];
    const NAMES: &[&str] = &[
        "constraints",
        "animation_data",
        "rigid_body",
        "track_axis",
        "up_axis",
    ];
    STARTS.iter().any(|start| property.starts_with(start)) || NAMES.contains(&property)
}

fn shapes_it(property: &str) -> bool {
    property == "modifiers"
        || property == "data"
        || property == "show_only_shape_key"
        || property == "active_shape_key_index"
        || property == "pose"
        || property.starts_with("instance_")
}

fn hides_it(property: &str) -> bool {
    property.starts_with("hide_")
}

/// Everything known about the document before and after one list of changes.
pub struct Comparison<'a> {
    pub touched: &'a Touched,
    pub references: &'a References,
    /// Stored values, before against after.
    pub delta: &'a StateDelta,
    pub before_details: &'a [StateDetail],
    pub after_details: &'a [StateDetail],
    pub before: &'a Observation,
    pub after: &'a Observation,
}

#[derive(Default)]
struct Found {
    effects: BTreeSet<Effect>,
    settings: BTreeSet<String>,
    places: Option<([f64; 3], [f64; 3])>,
}

pub fn consequences(comparison: &Comparison<'_>) -> Consequences {
    let Comparison {
        touched,
        references,
        ..
    } = comparison;
    let mut found: BTreeMap<DatablockId, Found> = BTreeMap::new();
    let mut not_checked = BTreeSet::new();
    stored(comparison, &mut found);
    placed(comparison, &mut found, &mut not_checked);
    used(comparison, &mut found);
    if !references.complete {
        not_checked.insert(
            "which datablock uses which, so what follows from a change can be missing".to_owned(),
        );
    }
    not_checked.extend(comparison.before.gaps.iter().cloned());
    not_checked.extend(comparison.after.gaps.iter().cloned());
    let mut items: Vec<Consequence> = found
        .into_iter()
        .map(|(id, found)| Consequence {
            because: references.causes(&id, touched),
            id,
            effects: found.effects,
            settings: found.settings.into_iter().collect(),
            from: found.places.map(|(from, _)| from),
            to: found.places.map(|(_, to)| to),
        })
        .collect();
    // What certainly changes goes first; what only uses changed data can be a long list.
    items.sort_by_key(|item| {
        (
            item.effects.iter().all(|effect| *effect == Effect::Uses),
            item.effects.first().copied(),
            item.id.clone(),
        )
    });
    let unsaid = not_checked.len().saturating_sub(MAX_NOT_CHECKED);
    let mut not_checked: Vec<String> = not_checked.into_iter().take(MAX_NOT_CHECKED).collect();
    if unsaid > 0 {
        not_checked.push(format!("{unsaid} more things"));
    }
    let more = items.len().saturating_sub(MAX_CONSEQUENCES);
    items.truncate(MAX_CONSEQUENCES);
    Consequences {
        items,
        more,
        not_checked,
    }
}

/// Stored differences that no change names.
fn stored(comparison: &Comparison<'_>, found: &mut BTreeMap<DatablockId, Found>) {
    let touched = comparison.touched;
    for (ids, effect) in [
        (&comparison.delta.added, Effect::Created),
        (&comparison.delta.removed, Effect::Removed),
    ] {
        for id in ids {
            if !touched.says(id, |_| false) {
                found.entry(id.clone()).or_default().effects.insert(effect);
            }
        }
    }
    // Members that a change creates, removes or places explain a collection that holds others.
    let expected = |target: &RelationTarget| match target {
        RelationTarget::Datablock(id) => touched.says(id, |touch| touch.placed),
        RelationTarget::Marker(_) => false,
    };
    let members_change = touched
        .0
        .values()
        .any(|touch| touch.created || touch.removed || touch.placed);
    let before: BTreeMap<_, _> = comparison
        .before_details
        .iter()
        .map(|detail| (detail.id(), detail))
        .collect();
    let after: BTreeMap<_, _> = comparison
        .after_details
        .iter()
        .map(|detail| (detail.id(), detail))
        .collect();
    for change in &comparison.delta.changed {
        let id = &change.id;
        let mut settings = BTreeSet::new();
        if let (Some(old), Some(new)) = (before.get(id), after.get(id)) {
            settings.extend(differing(&old.properties, &new.properties));
            settings.extend(differing(&old.pointers, &new.pointers));
            settings.extend(differing(&old.content, &new.content));
            for name in differing(&old.collections, &new.collections) {
                let members = |detail: &StateDetail| {
                    detail
                        .collections
                        .get(&name)
                        .map(|collection| collection.members.clone())
                        .unwrap_or_default()
                };
                let (was, now) = (members(old), members(new));
                let explained = was
                    .iter()
                    .filter(|member| !now.contains(member))
                    .chain(now.iter().filter(|member| !was.contains(member)))
                    .all(&expected);
                if !explained {
                    settings.insert(name);
                }
            }
        } else {
            settings.extend(
                change
                    .aspects
                    .iter()
                    .map(|aspect| format!("{aspect:?}").to_lowercase()),
            );
        }
        // Blender keeps a few settings per member next to the list of members.
        if id.root == "scenes" && members_change {
            settings.remove("view_layers");
        }
        for (members, beside) in [
            ("objects", "collection_objects"),
            ("children", "collection_children"),
        ] {
            let held = |details: &BTreeMap<DatablockId, &StateDetail>| {
                details
                    .get(id)
                    .and_then(|detail| detail.collections.get(members).cloned())
            };
            if id.root == "collections" && held(&before) != held(&after) {
                settings.remove(beside);
            }
        }
        if let Some(touch) = touched.0.get(id) {
            if touch.created || touch.removed {
                continue;
            }
            settings.retain(|name| !touch.properties.contains(name));
        }
        if !settings.is_empty() {
            let entry = found.entry(id.clone()).or_default();
            entry.effects.insert(Effect::Settings);
            entry.settings = settings;
        }
    }
}

fn differing<V: PartialEq>(a: &BTreeMap<String, V>, b: &BTreeMap<String, V>) -> Vec<String> {
    a.keys()
        .chain(b.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter(|key| a.get(*key) != b.get(*key))
        .cloned()
        .collect()
}

/// Objects that end up elsewhere, in another shape or hidden.
fn placed(
    comparison: &Comparison<'_>,
    found: &mut BTreeMap<DatablockId, Found>,
    not_checked: &mut BTreeSet<String>,
) {
    let touched = comparison.touched;
    let after = comparison.after.index();
    for ((scene, name), old) in comparison.before.index() {
        // An Object without a place on both sides was created, removed or taken out of the scene,
        // and that is a stored difference.
        let Some(new) = after.get(&(scene, name)) else {
            continue;
        };
        let id = DatablockId {
            root: "objects".into(),
            name: name.into(),
        };
        let mut effects = BTreeSet::new();
        let mut places = None;
        let own_place = touched.says(&id, |touch| {
            touch.properties.iter().any(|name| places_it(name))
        });
        match (&old.matrix, &new.matrix) {
            (Some(from), Some(to)) if !own_place => {
                let change = compare_matrices(from, to);
                if change.contains(&Effect::Moved) {
                    places = Some((position(from), position(to)));
                }
                let still = change.is_empty();
                effects.extend(change);
                if still
                    && let (Some(was), Some(now)) = (&old.drawn, &new.drawn)
                    && was != now
                    && !touched.says(&id, |touch| {
                        touch.properties.iter().any(|name| shapes_it(name))
                    })
                {
                    effects.insert(Effect::Reshaped);
                }
                if still
                    && old.shape == new.shape
                    && old.drawn == new.drawn
                    && old
                        .later
                        .iter()
                        .any(|(frame, was)| new.later.get(frame).is_some_and(|now| now != was))
                {
                    effects.insert(Effect::LaterFrames);
                }
            }
            (Some(_), None) | (None, Some(_)) if !own_place => {
                not_checked.insert(format!("where {name} ends up"));
            }
            _ => {}
        }
        if let (Some(was), Some(now)) = (&old.shape, &new.shape)
            && was != now
            && !touched.says(&id, |touch| {
                touch.properties.iter().any(|name| shapes_it(name))
            })
        {
            effects.insert(Effect::Reshaped);
        }
        if !touched.says(&id, |touch| {
            touch.placed || touch.properties.iter().any(|name| hides_it(name))
        }) {
            for (was, now) in [(old.shown, new.shown), (old.rendered, new.rendered)] {
                if was != now {
                    effects.insert(if now { Effect::Shown } else { Effect::Hidden });
                }
            }
        }
        if !effects.is_empty() {
            let entry = found.entry(id).or_default();
            entry.effects.extend(effects);
            entry.places = entry.places.or(places);
        }
    }
}

fn position(matrix: &[f64; 12]) -> [f64; 3] {
    // Adding zero turns -0.0 into 0.0.
    [matrix[3], matrix[7], matrix[11]].map(|value| (value * 1000.0).round() / 1000.0 + 0.0)
}

fn compare_matrices(from: &[f64; 12], to: &[f64; 12]) -> BTreeSet<Effect> {
    let mut out = BTreeSet::new();
    let apart = |a: f64, b: f64| (a - b).abs() > TOLERANCE * a.abs().max(b.abs()).max(1.0);
    if [3, 7, 11]
        .iter()
        .any(|index| apart(from[*index], to[*index]))
    {
        out.insert(Effect::Moved);
    }
    for axis in 0..3 {
        let column = |matrix: &[f64; 12]| [matrix[axis], matrix[axis + 4], matrix[axis + 8]];
        let length =
            |column: [f64; 3]| column.iter().map(|value| value * value).sum::<f64>().sqrt();
        let (a, b) = (column(from), column(to));
        let (size_a, size_b) = (length(a), length(b));
        if apart(size_a, size_b) {
            out.insert(Effect::Resized);
        }
        if size_a > TOLERANCE
            && size_b > TOLERANCE
            && (0..3).any(|index| apart(a[index] / size_a, b[index] / size_b))
        {
            out.insert(Effect::Turned);
        }
    }
    out
}

/// Datablocks that decide how something looks, and read where an Object is without moving anything:
/// what a camera focuses on, the Object that gives a material its coordinates, a driven light.
fn looks(root: &str) -> bool {
    matches!(
        root,
        "cameras" | "lights" | "linestyles" | "materials" | "textures" | "worlds"
    )
}

/// What uses changed data. Where a changed Object takes others along is measured instead.
fn used(comparison: &Comparison<'_>, found: &mut BTreeMap<DatablockId, Found>) {
    let (touched, references) = (comparison.touched, comparison.references);
    let mut users = BTreeSet::new();
    for (changed, touch) in &touched.0 {
        if touch.altered
            && !touch.created
            && !touch.removed
            && !matches!(changed.root.as_str(), "scenes" | "objects")
        {
            users.extend(references.shown_by(changed));
        }
    }
    let elsewhere = found.iter().filter(|(_, found)| {
        found.effects.iter().any(|effect| {
            matches!(
                effect,
                Effect::Moved | Effect::Turned | Effect::Resized | Effect::LaterFrames
            )
        })
    });
    let moving = touched.0.iter().filter(|(_, touch)| touch.altered);
    for object in elsewhere.map(|(id, _)| id).chain(moving.map(|(id, _)| id)) {
        if object.root != "objects" {
            continue;
        }
        let mut seen = BTreeSet::new();
        let mut frontier = vec![object];
        while let Some(item) = frontier.pop() {
            for user in References::step(&references.users, item) {
                if !seen.insert(user) {
                    continue;
                }
                if looks(&user.root) {
                    if user.root == "worlds" {
                        users.insert(user.clone());
                    }
                    users.extend(references.shown_by(user));
                } else if user.root == "node_groups" {
                    frontier.push(user);
                }
            }
        }
    }
    for user in users {
        if !touched.says(&user, |_| user.root != "objects") {
            found.entry(user).or_default().effects.insert(Effect::Uses);
        }
    }
}
