//! Bounded native observation wire and projection validation.
//! Parsing this data does not establish authority: only the provider's isolated
//! process runner may admit it as native evidence for an authenticated plan.
use schemars::JsonSchema;
use semwright_effect_conformance::EffectEvaluation;
use semwright_project_graph::ProjectId;
use semwright_semantic_composition::{Digest, Owner, canonical_digest, strict_decode};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const NATIVE_VERSION: u32 = 1;
pub const PROBE_SOURCE: &str =
    include_str!("../../../../integrations/godot/authoring/native_observer.gd");
pub const MAX_OBSERVATION_BYTES: usize = 8_388_608;
pub const MAX_NATIVE_NODES: usize = 4096;
pub const MAX_NATIVE_TRACKS: usize = 2048;
pub const MAX_NATIVE_KEYS: usize = 16_384;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProbeMode {
    Inspect,
    SaveCandidate,
    ReopenCandidate,
    Play,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InputStep {
    pub tick: u32,
    pub action: String,
    pub pressed: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NativeRequest {
    pub version: u32,
    pub nonce: String,
    pub source_fingerprint: Digest,
    pub mode: ProbeMode,
    pub scene: String,
    pub ticks: u32,
    pub inputs: Vec<InputStep>,
    pub checkpoints: Vec<u32>,
    pub variables: Vec<String>,
    pub capture: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum NativeVerification {
    Inspect,
    Persistence,
    Play {
        ticks: u32,
        inputs: Vec<InputStep>,
        checkpoints: Vec<u32>,
        variables: Vec<String>,
        capture: bool,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NativeVerifyRequest {
    pub plan_id: String,
    pub scene: String,
    pub verification: NativeVerification,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NativeTrackPageRequest {
    pub plan_id: String,
    pub scene: String,
    pub cursor: Option<String>,
    pub limit: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NativeKeyPageRequest {
    pub plan_id: String,
    pub scene: String,
    pub player: String,
    pub library: String,
    pub animation: String,
    pub track_index: u32,
    pub cursor: Option<String>,
    pub limit: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum NativeQueryTarget {
    Node { logical_key: String },
    Resource { path: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NativeQueryRequest {
    pub plan_id: String,
    pub scene: String,
    pub target: NativeQueryTarget,
    #[serde(default)]
    pub properties: Vec<String>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NativeQueriedNode {
    pub path: String,
    pub class: String,
    pub instance_id: String,
    pub parent: Option<String>,
    pub owner: Option<String>,
    pub scene_file: String,
    pub logical_id: Option<String>,
    pub logical_key: Option<String>,
    pub groups: Vec<String>,
    pub properties: BTreeMap<String, NativeValue>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NativeQueriedResource {
    pub resource: NativeResourceRef,
    pub properties: BTreeMap<String, NativeValue>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum NativeQueryValue {
    Node { value: NativeQueriedNode },
    Resource { value: NativeQueriedResource },
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NativeQueryResponse {
    pub binding: NativeEvidenceBinding,
    pub query: NativeQueryValue,
    pub effects: EffectEvaluation,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NativeEvidenceBinding {
    pub owner: Owner,
    pub request_id: String,
    pub project: ProjectId,
    pub slug: String,
    pub scene: String,
    pub plan_digest: Digest,
    pub intent_digest: Digest,
    pub source_fingerprint: Digest,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum NativeVerifyResult {
    Inspect {
        binding: NativeEvidenceBinding,
        observation: NativeObservation,
    },
    Persistence {
        binding: NativeEvidenceBinding,
        writer: NativeObservation,
        reader: Box<NativeObservation>,
        evidence: semwright_effect_conformance::ObservedValue,
    },
    Play {
        binding: NativeEvidenceBinding,
        observation: NativeObservation,
    },
}

impl NativeVerifyResult {
    #[cfg(target_os = "linux")]
    pub(crate) fn binding(&self) -> &NativeEvidenceBinding {
        match self {
            Self::Inspect { binding, .. }
            | Self::Persistence { binding, .. }
            | Self::Play { binding, .. } => binding,
        }
    }
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NativeVerifyResponse {
    #[serde(flatten)]
    pub result: NativeVerifyResult,
    pub effects: EffectEvaluation,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NativeTrackPageResponse {
    pub binding: NativeEvidenceBinding,
    pub page: TrackPage,
    pub effects: EffectEvaluation,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NativeKeyPageResponse {
    pub binding: NativeEvidenceBinding,
    pub page: KeyPage,
    pub effects: EffectEvaluation,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NativeResourceRef {
    pub class: String,
    pub path: String,
    pub uid: Option<String>,
    pub instance_id: String,
    pub local_to_scene: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "type",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum NativeValue {
    Null,
    Bool(bool),
    Int(String),
    Float(f64),
    Text(String),
    Vector2([f64; 2]),
    Vector3([f64; 3]),
    Quaternion([f64; 4]),
    Color([f64; 4]),
    Transform2([f64; 6]),
    Transform3([f64; 12]),
    Numbers(Vec<f64>),
    Resource(NativeResourceRef),
    Unsupported(String),
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NativeNode {
    pub path: String,
    pub class: String,
    pub instance_id: String,
    pub parent: Option<String>,
    pub owner: Option<String>,
    pub scene_file: String,
    pub logical_id: Option<String>,
    pub logical_key: Option<String>,
    pub groups: Vec<String>,
    pub properties: BTreeMap<String, NativeValue>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NativeResource {
    pub binding: String,
    pub resource: NativeResourceRef,
    pub properties: BTreeMap<String, NativeValue>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NativeKey {
    pub time: f64,
    pub transition: f64,
    pub value: NativeValue,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NativeTrack {
    pub index: u32,
    pub track_type: u32,
    pub path: String,
    pub enabled: bool,
    pub interpolation: u32,
    pub imported: bool,
    pub key_count: u32,
    pub keys: Vec<NativeKey>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NativeAnimation {
    pub player: String,
    pub library: String,
    pub name: String,
    pub root: String,
    pub length: f64,
    pub loop_mode: u32,
    pub resource: NativeResourceRef,
    pub track_count: u32,
    pub tracks: Vec<NativeTrack>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NativeConnection {
    pub source: String,
    pub signal: String,
    pub target: String,
    pub method: String,
    pub flags: u32,
    pub binds: Vec<NativeValue>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NativeProjection {
    pub nodes: Vec<NativeNode>,
    pub resources: Vec<NativeResource>,
    pub animations: Vec<NativeAnimation>,
    pub connections: Vec<NativeConnection>,
    pub unknown: Vec<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NativeDependency {
    pub source: String,
    pub path: String,
    pub uid: Option<String>,
    pub sha256: Option<Digest>,
    pub exists: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RuntimeFrame {
    pub requested_tick: u32,
    pub native_frame: String,
    pub scene_instance: String,
    pub scene_path: String,
    pub state: Option<String>,
    pub fault: Option<String>,
    pub ticks: Option<u64>,
    pub events: Option<u64>,
    pub variables: BTreeMap<String, NativeValue>,
    pub positions: BTreeMap<String, NativeValue>,
    pub labels: BTreeMap<String, String>,
    pub capture_sha256: Option<Digest>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NativeObservation {
    pub version: u32,
    pub nonce: String,
    pub source_fingerprint: Digest,
    pub mode: ProbeMode,
    pub engine_version: String,
    pub process_id: String,
    pub loaded_scene: String,
    pub loaded_scene_sha256: Digest,
    pub candidate_sha256: Option<Digest>,
    pub authored: NativeProjection,
    pub live: Option<NativeProjection>,
    pub frames: Vec<RuntimeFrame>,
    pub dependencies: Vec<NativeDependency>,
    pub dependency_complete: bool,
    pub inputs_delivered: u32,
    pub elapsed_physics_frames: u32,
    pub failures: Vec<String>,
}
fn invalid(message: &str) -> semwright_types::Error {
    semwright_types::Error::invalid(message)
}
fn ensure(condition: bool, message: &str) -> semwright_types::Result<()> {
    if condition {
        Ok(())
    } else {
        Err(invalid(message))
    }
}
fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 48
        && value.as_bytes()[0].is_ascii_lowercase()
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}
fn finite(values: &[f64]) -> bool {
    values.iter().all(|v| v.is_finite() && v.abs() <= 1.0e12)
}
impl NativeRequest {
    pub fn validate(&self, declared_actions: &BTreeSet<String>) -> semwright_types::Result<()> {
        ensure(
            self.version == NATIVE_VERSION,
            "Native probe request version",
        )?;
        ensure(
            self.nonce.len() >= 16
                && self.nonce.len() <= 80
                && self
                    .nonce
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_'),
            "Native probe nonce",
        )?;
        let scene = self
            .scene
            .strip_prefix("res://scenes/")
            .and_then(|p| p.strip_suffix(".tscn"));
        ensure(
            scene.is_some_and(identifier),
            "Native observation requires a managed scene locator",
        )?;
        ensure(
            self.variables.len() <= 64
                && self.variables.iter().all(|v| identifier(v))
                && self.variables.iter().collect::<BTreeSet<_>>().len() == self.variables.len(),
            "Native variable readback scope",
        )?;
        ensure(
            self.inputs.len() <= 256 && self.checkpoints.len() <= 32 && self.ticks <= 3600,
            "Native scenario input/tick/checkpoint budget",
        )?;
        if self.mode != ProbeMode::Play {
            ensure(
                self.ticks == 0
                    && self.inputs.is_empty()
                    && self.checkpoints.is_empty()
                    && !self.capture,
                "Non-play native observation may not inject input or capture frames",
            )?;
        } else {
            ensure(
                self.ticks > 0 && !self.checkpoints.is_empty(),
                "Play requires bounded ticks and checkpoints",
            )?;
        }
        let mut previous = 0;
        let mut state = BTreeMap::new();
        for step in &self.inputs {
            ensure(
                step.tick > 0 && step.tick <= self.ticks && step.tick >= previous,
                "Native input ordering/tick range",
            )?;
            ensure(
                declared_actions.contains(&step.action),
                "Native scenario input action is not declared",
            )?;
            ensure(
                state.get(&step.action).copied().unwrap_or(false) != step.pressed,
                "Duplicate native input state transition",
            )?;
            state.insert(step.action.clone(), step.pressed);
            previous = step.tick;
        }
        ensure(
            state.values().all(|pressed| !pressed),
            "Native input sequence must release every held action",
        )?;
        previous = 0;
        for checkpoint in &self.checkpoints {
            ensure(
                *checkpoint > previous && *checkpoint <= self.ticks,
                "Native checkpoint ordering/range",
            )?;
            previous = *checkpoint;
        }
        Ok(())
    }
    pub fn loaded_scene(&self) -> String {
        if self.mode == ProbeMode::ReopenCandidate {
            self.scene.replace("res://scenes/", "res://__sw_saved/")
        } else {
            self.scene.clone()
        }
    }
}
impl NativeValue {
    fn validate(&self) -> semwright_types::Result<()> {
        let valid = match self {
            Self::Null | Self::Bool(_) => true,
            Self::Int(v) => v.len() <= 21 && v.parse::<i64>().is_ok(),
            Self::Float(v) => finite(&[*v]),
            Self::Text(v) => v.len() <= 8192 && !v.contains('\0'),
            Self::Vector2(v) => finite(v),
            Self::Vector3(v) => finite(v),
            Self::Quaternion(v) | Self::Color(v) => finite(v),
            Self::Transform2(v) => finite(v),
            Self::Transform3(v) => finite(v),
            Self::Numbers(v) => v.len() <= 256 && finite(v),
            Self::Resource(v) => {
                v.validate()?;
                true
            }
            Self::Unsupported(reason) => !reason.is_empty() && reason.len() <= 256,
        };
        ensure(valid, "Invalid or unbounded native value")
    }
    fn remove_ephemeral_identity(&mut self) {
        if let Self::Resource(resource) = self {
            resource.instance_id = "0".into();
            resource.uid = None;
        }
    }
}
fn ephemeral_instance_id(value: &str) -> bool {
    value
        .parse::<i64>()
        .is_ok_and(|instance_id| instance_id != 0)
        || value
            .parse::<u64>()
            .is_ok_and(|instance_id| instance_id != 0)
}

impl NativeResourceRef {
    fn validate(&self) -> semwright_types::Result<()> {
        ensure(
            !self.class.is_empty() && self.class.len() <= 128 && self.path.len() <= 1024,
            "Native resource identity bounds",
        )?;
        ensure(
            ephemeral_instance_id(&self.instance_id),
            "Native resource instance ID must be a nonzero int64/uint64 decimal string",
        )?;
        ensure(
            self.uid
                .as_ref()
                .is_none_or(|s| s.starts_with("uid://") && s.len() <= 80),
            "Native resource UID",
        )
    }
}
fn properties(values: &BTreeMap<String, NativeValue>) -> semwright_types::Result<()> {
    ensure(values.len() <= 128, "Native property scope limit")?;
    for (name, value) in values {
        ensure(
            !name.is_empty() && name.len() <= 128,
            "Native property name bound",
        )?;
        value.validate()?;
    }
    Ok(())
}
impl NativeProjection {
    pub fn validate(&self) -> semwright_types::Result<()> {
        ensure(
            !self.nodes.is_empty() && self.nodes.len() <= MAX_NATIVE_NODES,
            "Native node count",
        )?;
        ensure(
            self.resources.len() <= 4096
                && self.animations.len() <= 128
                && self.connections.len() <= 4096
                && self.unknown.len() <= 128,
            "Native projection collection budget",
        )?;
        let paths = self
            .nodes
            .iter()
            .map(|n| n.path.as_str())
            .collect::<BTreeSet<_>>();
        ensure(
            paths.len() == self.nodes.len() && paths.contains("."),
            "Duplicate or missing native root path",
        )?;
        for node in &self.nodes {
            ensure(
                node.path.len() <= 1024 && node.class.len() <= 128 && !node.class.is_empty(),
                "Native node path/class",
            )?;
            ensure(
                ephemeral_instance_id(&node.instance_id),
                "Native node instance ID must be a nonzero int64/uint64 decimal string",
            )?;
            ensure(
                node.parent
                    .as_ref()
                    .is_none_or(|p| paths.contains(p.as_str())),
                "Native parent absent from complete node scope",
            )?;
            ensure(
                node.owner
                    .as_ref()
                    .is_none_or(|p| paths.contains(p.as_str())),
                "Native owner absent from complete node scope",
            )?;
            ensure(
                node.groups.len() <= 64 && node.groups.iter().all(|g| g.len() <= 128),
                "Native groups bound",
            )?;
            if let Some(id) = &node.logical_id {
                semwright_project_graph::LogicalAssetId::parse(id.clone())
                    .map_err(|_| invalid("Invalid persistent native metadata ID"))?;
            }
            ensure(
                node.logical_key.as_ref().is_none_or(|k| k.len() <= 256),
                "Native logical key bound",
            )?;
            properties(&node.properties)?;
        }
        let mut bindings = BTreeSet::new();
        for resource in &self.resources {
            ensure(
                resource.binding.len() <= 2048 && bindings.insert(&resource.binding),
                "Duplicate resource binding",
            )?;
            resource.resource.validate()?;
            properties(&resource.properties)?;
        }
        let mut animations = BTreeSet::new();
        let mut tracks = 0usize;
        let mut keys = 0usize;
        for animation in &self.animations {
            ensure(
                paths.contains(animation.player.as_str())
                    && animation.name.len() <= 256
                    && animation.library.len() <= 256
                    && animation.root.len() <= 1024,
                "Native animation binding",
            )?;
            ensure(
                animations.insert((&animation.player, &animation.library, &animation.name)),
                "Duplicate native animation",
            )?;
            ensure(
                animation.length.is_finite()
                    && animation.length > 0.0
                    && animation.length <= 100_000.0,
                "Native animation length",
            )?;
            ensure(
                animation.track_count as usize == animation.tracks.len(),
                "Native animation metadata was truncated",
            )?;
            animation.resource.validate()?;
            for (index, track) in animation.tracks.iter().enumerate() {
                ensure(
                    track.index as usize == index && track.path.len() <= 2048,
                    "Native animation stable track order",
                )?;
                ensure(
                    track.key_count as usize == track.keys.len(),
                    "Native animation keys were truncated",
                )?;
                let mut time = -1.0;
                for key in &track.keys {
                    ensure(
                        key.time.is_finite()
                            && key.time >= time
                            && key.time >= 0.0
                            && key.time <= animation.length + 0.00001
                            && key.transition.is_finite(),
                        "Native key time/transition",
                    )?;
                    key.value.validate()?;
                    time = key.time;
                    keys += 1;
                }
                tracks += 1;
            }
        }
        ensure(
            tracks <= MAX_NATIVE_TRACKS && keys <= MAX_NATIVE_KEYS,
            "Native animation collection budget",
        )?;
        for connection in &self.connections {
            ensure(
                paths.contains(connection.source.as_str())
                    && paths.contains(connection.target.as_str()),
                "Native signal target outside scene scope",
            )?;
            ensure(
                connection.signal.len() <= 128
                    && connection.method.len() <= 128
                    && connection.binds.len() <= 16,
                "Native signal metadata bounds",
            )?;
            for value in &connection.binds {
                value.validate()?;
            }
        }
        ensure(
            self.unknown.iter().all(|s| !s.is_empty() && s.len() <= 512),
            "Native unknown coverage reasons",
        )
    }
    /// Stable content projection excludes process-local IDs and UID cache state.
    /// Resource sharing is retained as equivalence classes of observed bindings.
    pub fn stable_digest(&self) -> semwright_types::Result<Digest> {
        self.validate()?;
        let mut normalized = self.clone();
        let mut aliases: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for resource in &self.resources {
            aliases
                .entry(resource.resource.instance_id.clone())
                .or_default()
                .push(resource.binding.clone());
        }
        for node in &mut normalized.nodes {
            node.instance_id = "0".into();
            node.scene_file = normalized_path(&node.scene_file);
            node.groups.sort();
            for value in node.properties.values_mut() {
                normalize_value(value);
            }
        }
        for resource in &mut normalized.resources {
            let container_scoped = resource.resource.path.contains("::");
            normalize_resource(&mut resource.resource);
            // A subresource/imported-resource source hash describes the bytes of
            // its container file, not the semantic resource projection. A native
            // save necessarily changes the scene container bytes/path; persistence
            // separately compares saved/reopened scene digests and complete
            // dependency sentinels, so retaining this value here creates a false
            // projection mismatch after a semantically equivalent reopen.
            if container_scoped {
                resource.properties.remove("source_sha256");
            }
            for value in resource.properties.values_mut() {
                normalize_value(value);
            }
        }
        for animation in &mut normalized.animations {
            normalize_resource(&mut animation.resource);
            for track in &mut animation.tracks {
                for key in &mut track.keys {
                    normalize_value(&mut key.value);
                }
            }
        }
        for connection in &mut normalized.connections {
            for value in &mut connection.binds {
                normalize_value(value);
            }
        }
        normalized.nodes.sort_by(|a, b| a.path.cmp(&b.path));
        normalized
            .resources
            .sort_by(|a, b| a.binding.cmp(&b.binding));
        normalized.animations.sort_by(|a, b| {
            (&a.player, &a.library, &a.name).cmp(&(&b.player, &b.library, &b.name))
        });
        normalized.connections.sort_by(|a, b| {
            (&a.source, &a.signal, &a.target, &a.method)
                .cmp(&(&b.source, &b.signal, &b.target, &b.method))
        });
        normalized.unknown.sort();
        let mut aliases = aliases.into_values().collect::<Vec<_>>();
        for group in &mut aliases {
            group.sort();
        }
        aliases.sort();
        canonical_digest(&("godot-native-projection-v1", normalized, aliases))
            .map_err(|e| invalid(&e.to_string()))
    }
}
fn normalized_path(path: &str) -> String {
    if path.contains("::") {
        "<native-subresource>".into()
    } else {
        path.replace("res://__sw_saved/", "res://scenes/")
    }
}
fn normalize_resource(resource: &mut NativeResourceRef) {
    resource.instance_id = "0".into();
    resource.uid = None;
    resource.path = normalized_path(&resource.path);
}
fn normalize_value(value: &mut NativeValue) {
    value.remove_ephemeral_identity();
    if let NativeValue::Resource(resource) = value {
        normalize_resource(resource);
    }
}
impl NativeObservation {
    /// Data validation only. It does not accept caller-provided native evidence.
    pub fn validate(&self, request: &NativeRequest) -> semwright_types::Result<()> {
        ensure(
            self.version == NATIVE_VERSION
                && self.nonce == request.nonce
                && self.source_fingerprint == request.source_fingerprint
                && self.mode == request.mode,
            "Native observation request/source mismatch",
        )?;
        ensure(
            self.process_id.parse::<u32>().is_ok_and(|pid| pid > 0)
                && self.engine_version.len() <= 128
                && ["4.7.2.stable", "4.8.0.stable"]
                    .iter()
                    .any(|version| self.engine_version.starts_with(version)),
            "Native process/runtime identity mismatch",
        )?;
        ensure(
            self.loaded_scene == request.loaded_scene(),
            "Native loaded scene mismatch",
        )?;
        ensure(
            self.failures.is_empty(),
            "Native observation reported failures",
        )?;
        ensure(
            (self.mode == ProbeMode::SaveCandidate) == self.candidate_sha256.is_some(),
            "Missing or unexpected candidate save receipt",
        )?;
        self.authored.validate()?;
        if let Some(live) = &self.live {
            live.validate()?;
        }
        ensure(
            self.live.is_some() == (self.mode == ProbeMode::Play),
            "Native live readback mode mismatch",
        )?;
        ensure(
            self.frames.len() == request.checkpoints.len(),
            "Required runtime checkpoints were not all observed",
        )?;
        ensure(
            self.inputs_delivered as usize == request.inputs.len(),
            "Required input events were not all delivered",
        )?;
        ensure(
            self.dependencies.len() <= 4096,
            "Native dependency scope limit",
        )?;
        let mut dependencies = BTreeSet::new();
        for dependency in &self.dependencies {
            ensure(
                dependency.path.len() <= 1024
                    && dependency.source.len() <= 1024
                    && dependencies.insert((&dependency.source, &dependency.path)),
                "Native dependency identity/order",
            )?;
            ensure(
                !dependency.exists || dependency.sha256.is_some(),
                "Existing native dependency lacks bytes evidence",
            )?;
        }
        for (frame, tick) in self.frames.iter().zip(&request.checkpoints) {
            ensure(
                frame.requested_tick == *tick
                    && frame.native_frame.parse::<u64>().is_ok()
                    && ephemeral_instance_id(&frame.scene_instance),
                "Native frame binding mismatch",
            )?;
            ensure(
                frame.capture_sha256.is_some() == request.capture,
                "Required native frame capture missing or unexpected",
            )?;
            ensure(
                frame.variables.keys().cloned().collect::<BTreeSet<_>>()
                    == request.variables.iter().cloned().collect(),
                "Required runtime variable scope mismatch",
            )?;
            properties(&frame.variables)?;
            ensure(
                frame.positions.len() <= MAX_NATIVE_NODES && frame.labels.len() <= MAX_NATIVE_NODES,
                "Runtime node observation budget",
            )?;
            for value in frame.positions.values() {
                value.validate()?;
            }
            ensure(
                frame.labels.values().all(|text| text.len() <= 8192),
                "Runtime label readback limit",
            )?;
        }
        if self.mode == ProbeMode::Play {
            ensure(
                self.elapsed_physics_frames >= request.ticks,
                "Native physics did not execute the requested ticks",
            )?;
        } else {
            ensure(
                self.elapsed_physics_frames == 0,
                "Non-play probe changed its runtime tick scope",
            )?;
        }
        Ok(())
    }
    pub fn snapshot_digest(&self) -> semwright_types::Result<Digest> {
        canonical_digest(&(
            "godot-native-snapshot-v1",
            &self.nonce,
            &self.source_fingerprint,
            &self.process_id,
            self.authored.stable_digest()?,
            self.live
                .as_ref()
                .map(NativeProjection::stable_digest)
                .transpose()?,
        ))
        .map_err(|e| invalid(&e.to_string()))
    }

    /// Stable paging identity survives a fresh native process only when the
    /// managed source fingerprint and normalized native projection are equal.
    pub fn paging_snapshot_digest(&self) -> semwright_types::Result<Digest> {
        canonical_digest(&(
            "godot-native-paging-v1",
            &self.source_fingerprint,
            self.authored.stable_digest()?,
            self.live
                .as_ref()
                .map(NativeProjection::stable_digest)
                .transpose()?,
        ))
        .map_err(|e| invalid(&e.to_string()))
    }
}
pub fn decode_observation(
    bytes: &[u8],
    request: &NativeRequest,
) -> semwright_types::Result<NativeObservation> {
    ensure(
        bytes.len() <= MAX_OBSERVATION_BYTES,
        "Native observation byte budget",
    )?;
    let observation: NativeObservation =
        strict_decode(bytes).map_err(|e| invalid(&e.to_string()))?;
    observation.validate(request)?;
    Ok(observation)
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TrackSummary {
    pub player: String,
    pub library: String,
    pub animation: String,
    pub root: String,
    pub index: u32,
    pub track_type: u32,
    pub path: String,
    pub enabled: bool,
    pub key_count: u32,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TrackPage {
    pub snapshot: Digest,
    pub source_fingerprint: Digest,
    pub total: u32,
    pub tracks: Vec<TrackSummary>,
    pub next_cursor: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct KeySummary {
    pub index: u32,
    pub time: f64,
    pub transition: f64,
    pub value: NativeValue,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct KeyPage {
    pub snapshot: Digest,
    pub query_digest: Digest,
    pub source_fingerprint: Digest,
    pub player: String,
    pub library: String,
    pub animation: String,
    pub track_index: u32,
    pub total: u32,
    pub keys: Vec<KeySummary>,
    pub next_cursor: Option<String>,
}
fn cursor_offset(
    cursor: Option<&str>,
    snapshot: &Digest,
    total: usize,
) -> semwright_types::Result<usize> {
    let Some(cursor) = cursor else {
        return Ok(0);
    };
    ensure(cursor.len() <= 100, "Native track cursor bound")?;
    let fields = cursor.split('.').collect::<Vec<_>>();
    ensure(
        fields.len() == 3 && fields[0] == "gtr1" && fields[1] == snapshot.as_str(),
        "Stale native track cursor",
    )?;
    let offset = fields[2]
        .parse::<usize>()
        .map_err(|_| invalid("Invalid native track cursor offset"))?;
    ensure(
        offset <= total,
        "Native track cursor offset beyond collection",
    )?;
    Ok(offset)
}
pub fn track_page(
    observation: &NativeObservation,
    current_source: &Digest,
    cursor: Option<&str>,
    limit: u16,
) -> semwright_types::Result<TrackPage> {
    ensure(
        (1..=64).contains(&limit),
        "Native track page limit must be 1..64",
    )?;
    ensure(
        current_source == &observation.source_fingerprint,
        "Source changed after native observation; reacquire",
    )?;
    let snapshot = observation.paging_snapshot_digest()?;
    let mut animations = observation.authored.animations.iter().collect::<Vec<_>>();
    animations
        .sort_by(|a, b| (&a.player, &a.library, &a.name).cmp(&(&b.player, &b.library, &b.name)));
    let rows = animations
        .into_iter()
        .flat_map(|animation| {
            animation.tracks.iter().map(move |track| TrackSummary {
                player: animation.player.clone(),
                library: animation.library.clone(),
                animation: animation.name.clone(),
                root: animation.root.clone(),
                index: track.index,
                track_type: track.track_type,
                path: track.path.clone(),
                enabled: track.enabled,
                key_count: track.key_count,
            })
        })
        .collect::<Vec<_>>();
    let offset = cursor_offset(cursor, &snapshot, rows.len())?;
    let end = offset.saturating_add(usize::from(limit)).min(rows.len());
    Ok(TrackPage {
        snapshot: snapshot.clone(),
        source_fingerprint: current_source.clone(),
        total: rows.len() as u32,
        tracks: rows[offset..end].to_vec(),
        next_cursor: (end < rows.len()).then(|| format!("gtr1.{}.{end}", snapshot.as_str())),
    })
}
fn key_cursor_offset(
    cursor: Option<&str>,
    query: &Digest,
    total: usize,
) -> semwright_types::Result<usize> {
    let Some(cursor) = cursor else {
        return Ok(0);
    };
    ensure(cursor.len() <= 100, "Native key cursor bound")?;
    let fields = cursor.split('.').collect::<Vec<_>>();
    ensure(
        fields.len() == 3 && fields[0] == "gky1" && fields[1] == query.as_str(),
        "Stale native key cursor",
    )?;
    let offset = fields[2]
        .parse::<usize>()
        .map_err(|_| invalid("Invalid native key cursor offset"))?;
    ensure(
        offset <= total,
        "Native key cursor offset beyond collection",
    )?;
    Ok(offset)
}
pub fn key_page(
    observation: &NativeObservation,
    current_source: &Digest,
    player: &str,
    library: &str,
    animation: &str,
    track_index: u32,
    cursor: Option<&str>,
    limit: u16,
) -> semwright_types::Result<KeyPage> {
    ensure(
        (1..=64).contains(&limit),
        "Native key page limit must be 1..64",
    )?;
    ensure(
        current_source == &observation.source_fingerprint,
        "Source changed after native observation; reacquire",
    )?;
    ensure(
        !player.is_empty()
            && player.len() <= 1024
            && !player.chars().any(char::is_control)
            && library.len() <= 256
            && !library.chars().any(char::is_control)
            && !animation.is_empty()
            && animation.len() <= 256
            && !animation.chars().any(char::is_control),
        "Native key page selector bounds",
    )?;
    let snapshot = observation.paging_snapshot_digest()?;
    let native_animation = observation
        .authored
        .animations
        .iter()
        .find(|candidate| {
            candidate.player == player
                && candidate.library == library
                && candidate.name == animation
        })
        .ok_or_else(|| invalid("Native animation page target missing"))?;
    let track = native_animation
        .tracks
        .get(track_index as usize)
        .filter(|track| track.index == track_index)
        .ok_or_else(|| invalid("Native animation track page target missing"))?;
    let query_digest = canonical_digest(&(
        "godot-native-key-page-v1",
        &snapshot,
        player,
        library,
        animation,
        track_index,
    ))
    .map_err(|error| invalid(&error.to_string()))?;
    let offset = key_cursor_offset(cursor, &query_digest, track.keys.len())?;
    let end = offset
        .saturating_add(usize::from(limit))
        .min(track.keys.len());
    let keys = track.keys[offset..end]
        .iter()
        .enumerate()
        .map(|(relative, key)| KeySummary {
            index: (offset + relative) as u32,
            time: key.time,
            transition: key.transition,
            value: key.value.clone(),
        })
        .collect::<Vec<_>>();
    Ok(KeyPage {
        snapshot,
        query_digest: query_digest.clone(),
        source_fingerprint: current_source.clone(),
        player: player.to_owned(),
        library: library.to_owned(),
        animation: animation.to_owned(),
        track_index,
        total: track.keys.len() as u32,
        keys,
        next_cursor: (end < track.keys.len())
            .then(|| format!("gky1.{}.{end}", query_digest.as_str())),
    })
}
fn query_property_set(properties: &[String]) -> semwright_types::Result<BTreeSet<&str>> {
    ensure(properties.len() <= 32, "Native query property count")?;
    let mut requested = BTreeSet::new();
    for property in properties {
        ensure(
            !property.is_empty()
                && property.len() <= 96
                && property
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_'),
            "Native query property name",
        )?;
        ensure(
            requested.insert(property.as_str()),
            "Duplicate native query property",
        )?;
    }
    Ok(requested)
}

fn select_properties(
    source: &BTreeMap<String, NativeValue>,
    requested: &BTreeSet<&str>,
) -> semwright_types::Result<BTreeMap<String, NativeValue>> {
    let mut selected = BTreeMap::new();
    for property in requested {
        let value = source.get(*property).ok_or_else(|| {
            semwright_types::Error::new(
                semwright_types::ErrorCode::NotFound,
                format!("Native query property not observed: {property}"),
            )
        })?;
        selected.insert((*property).to_owned(), value.clone());
    }
    Ok(selected)
}

/// Return one bounded target from an already admitted native observation.
///
/// This is a model-facing projection only. It performs no I/O and does not
/// establish authority; callers must obtain the observation through the trusted
/// plan/session-bound native inspect path first.
pub fn query_projection(
    observation: &NativeObservation,
    target: &NativeQueryTarget,
    properties: &[String],
) -> semwright_types::Result<NativeQueryValue> {
    let requested = query_property_set(properties)?;
    match target {
        NativeQueryTarget::Node { logical_key } => {
            ensure(
                !logical_key.is_empty()
                    && logical_key.len() <= 256
                    && !logical_key.chars().any(char::is_control)
                    && !logical_key.contains(".."),
                "Native node query logical key",
            )?;
            let matches = observation
                .authored
                .nodes
                .iter()
                .filter(|node| node.logical_key.as_deref() == Some(logical_key.as_str()))
                .collect::<Vec<_>>();
            if matches.is_empty() {
                return Err(semwright_types::Error::new(
                    semwright_types::ErrorCode::NotFound,
                    "Managed native node query target was not observed",
                ));
            }
            ensure(
                matches.len() == 1,
                "Managed native node logical key collision",
            )?;
            let node = matches[0];
            Ok(NativeQueryValue::Node {
                value: NativeQueriedNode {
                    path: node.path.clone(),
                    class: node.class.clone(),
                    instance_id: node.instance_id.clone(),
                    parent: node.parent.clone(),
                    owner: node.owner.clone(),
                    scene_file: node.scene_file.clone(),
                    logical_id: node.logical_id.clone(),
                    logical_key: node.logical_key.clone(),
                    groups: node.groups.clone(),
                    properties: select_properties(&node.properties, &requested)?,
                },
            })
        }
        NativeQueryTarget::Resource { path } => {
            ensure(
                path.starts_with("res://")
                    && path.len() <= 1024
                    && !path.contains("..")
                    && !path.chars().any(char::is_control),
                "Native resource query path",
            )?;
            let matches = observation
                .authored
                .resources
                .iter()
                .filter(|resource| resource.resource.path == *path)
                .collect::<Vec<_>>();
            if matches.is_empty() {
                return Err(semwright_types::Error::new(
                    semwright_types::ErrorCode::NotFound,
                    "Managed native resource query target was not observed",
                ));
            }
            let first_digest = canonical_digest(&(&matches[0].resource, &matches[0].properties))
                .map_err(|error| {
                    invalid(&format!("Native resource query canonicalization: {error}"))
                })?;
            for resource in matches.iter().skip(1) {
                let digest = canonical_digest(&(&resource.resource, &resource.properties))
                    .map_err(|error| {
                        invalid(&format!("Native resource query canonicalization: {error}"))
                    })?;
                ensure(
                    digest == first_digest,
                    "Native resource path resolves to ambiguous resources",
                )?;
            }
            let resource = matches[0];
            Ok(NativeQueryValue::Resource {
                value: NativeQueriedResource {
                    resource: resource.resource.clone(),
                    properties: select_properties(&resource.properties, &requested)?,
                },
            })
        }
    }
}

type DependencySentinel = (String, String, bool, Option<Digest>);

fn dependency_sentinels(
    observation: &NativeObservation,
) -> semwright_types::Result<Vec<DependencySentinel>> {
    ensure(
        observation.dependency_complete,
        "Persistence requires complete native dependency enumeration",
    )?;
    let mut rows = observation
        .dependencies
        .iter()
        .map(|dependency| {
            (
                normalized_path(&dependency.source),
                normalized_path(&dependency.path),
                dependency.exists,
                dependency.sha256.clone(),
            )
        })
        .collect::<Vec<_>>();
    rows.sort();
    ensure(
        rows.windows(2).all(|pair| pair[0] != pair[1]),
        "Normalized native dependency identity collision",
    )?;
    Ok(rows)
}

/// Build F's existing persistence value from two separately admitted native runs.
/// This function checks coherence; it does not turn client JSON into trusted evidence.
pub fn persistence_value(
    writer: &NativeObservation,
    reader: &NativeObservation,
) -> semwright_types::Result<semwright_effect_conformance::ObservedValue> {
    ensure(
        writer.mode == ProbeMode::SaveCandidate && reader.mode == ProbeMode::ReopenCandidate,
        "Persistence requires native save and a fresh-process reopen",
    )?;
    ensure(
        fresh_process_executions(&writer.process_id, &reader.process_id)?
            && writer.nonce != reader.nonce
            && writer.source_fingerprint == reader.source_fingerprint,
        "Persistence process/source binding mismatch",
    )?;
    ensure(
        dependency_sentinels(writer)? == dependency_sentinels(reader)?,
        "External native dependency sentinel changed across save/reopen",
    )?;
    let saved = writer
        .candidate_sha256
        .clone()
        .ok_or_else(|| invalid("Native candidate hash missing"))?;
    Ok(semwright_effect_conformance::ObservedValue::Reopened {
        writer_process: writer.process_id.clone(),
        reader_process: reader.process_id.clone(),
        before_projection: writer.authored.stable_digest()?,
        after_projection: reader.authored.stable_digest()?,
        saved_digest: saved,
        reopened_digest: reader.loaded_scene_sha256.clone(),
    })
}

// Numeric PIDs identify direct fixture launches. Host-managed launches are
// qualified by the authenticated, fresh Host job incarnation after wire decode.
// The observer still emits only a positive numeric PID; decode_observation
// rejects a wire-supplied Host qualifier.
fn fresh_process_executions(writer: &str, reader: &str) -> semwright_types::Result<bool> {
    fn identity(value: &str) -> semwright_types::Result<(Option<&str>, u32)> {
        let (job, pid) = if let Some(qualified) = value.strip_prefix("host-job:") {
            let (job, pid) = qualified
                .split_once(':')
                .ok_or_else(|| invalid("Malformed native Host process identity"))?;
            ensure(
                !job.is_empty()
                    && job.len() <= 128
                    && job
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'),
                "Malformed native Host job identity",
            )?;
            (Some(job), pid)
        } else {
            (None, value)
        };
        let pid = pid
            .parse::<u32>()
            .ok()
            .filter(|pid| *pid > 0)
            .ok_or_else(|| invalid("Malformed native process PID"))?;
        Ok((job, pid))
    }
    let writer = identity(writer)?;
    let reader = identity(reader)?;
    Ok(match (writer.0, reader.0) {
        (Some(writer), Some(reader)) => writer != reader,
        (None, None) => writer.1 != reader.1,
        _ => false,
    })
}
