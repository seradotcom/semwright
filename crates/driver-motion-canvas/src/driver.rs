//! Driver Protocol v7 adapter for bounded, Semwright-managed Motion Canvas projects.
use crate::{
    Result,
    diff::SemanticDiff,
    edit::{self, Operation},
    model::*,
    refs::{self, Kind, ObjectRef, Reference},
    renderer::{JobView, RenderManager, RenderState},
    security,
    semantic::{self, NodeTypeDescriptor},
    store::{ProjectStore, Snapshot},
    validate::{self, RenderPlan},
};
use async_trait::async_trait;
use schemars::{JsonSchema, schema_for};
use semwright_driver_sdk::{
    Capability, Driver, DriverExecutionContext, DriverInterfaces, artifact_output_tag,
    descriptor_digest, workspace_mount,
};
use semwright_types::{
    CommandDescriptor, Error, ErrorCode, Idempotency, JobArtifact, JobProgress, Risk,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

#[path = "composition.rs"]
mod composition;
#[path = "runtime_probe.rs"]
mod runtime_probe;

const ID: &str = "motion-canvas";
const SCOPE: &str = "driver:motion-canvas";

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct EmptyArgs {}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DoctorArgs {
    #[serde(default)]
    probe_runtime: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CreateArgs {
    // The legacy wire remains deserialized into the complete Project and then
    // passes project_valid(); the descriptor uses the bounded envelope so the
    // Registry never recursively expands every nested authoring/node schema.
    #[schemars(with = "ProjectInspectSchema")]
    project: Project,
    #[serde(default)]
    dry_run: bool,
}
// Schema-only envelope for the legacy transactional surface. Operation remains
// the runtime decode type and rejects unknown/malformed operation bodies. The
// catalog exposes the required discriminator without recursively expanding every
// operation payload into every diff/apply descriptor.
#[allow(dead_code)]
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum LegacyOperationTagSchema {
    SettingsPatch,
    ThemePatch,
    VariableSet,
    VariableRemove,
    SceneCreate,
    ScenePatch,
    SceneDuplicate,
    SceneRemove,
    SceneReorder,
    NodeCreate,
    NodePatch,
    NodeRemove,
    NodeReparent,
    NodeReorder,
    AnimationAdd,
    AnimationPatch,
    AnimationRemove,
    AnimationGroup,
    CueUpsert,
    CueRemove,
    AudioSet,
    AssetRemove,
    CodeHighlight,
    CameraFocus,
    DiagramEdgeCreate,
    ComponentCreate,
    AnimationPreset,
}
#[allow(dead_code)]
#[derive(Debug, Clone, JsonSchema)]
struct LegacyOperationSchema {
    op: LegacyOperationTagSchema,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ApplyArgs {
    expected_fingerprint: String,
    #[schemars(with = "Vec<LegacyOperationSchema>")]
    operations: Vec<Operation>,
    #[serde(default)]
    dry_run: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AssetImportArgs {
    expected_fingerprint: String,
    id: String,
    kind: AssetKind,
    source: String,
    #[serde(default)]
    expected_sha256: Option<String>,
    #[serde(default)]
    provenance: Option<String>,
    #[serde(default)]
    license: Option<String>,
    #[serde(default)]
    dry_run: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SceneScopeArgs {
    #[serde(default)]
    scene_ref: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SemanticDescribeArgs {
    kind: NodeKind,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NodeInspectArgs {
    node_ref: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NodePropertyGetArgs {
    node_ref: String,
    property: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
enum NodePropertyEdit {
    Set { value: Value },
    Reset,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NodePropertySetArgs {
    expected_fingerprint: String,
    node_ref: String,
    property: String,
    edit: NodePropertyEdit,
    #[serde(default)]
    dry_run: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RenderPlanArgs {
    profile: RenderProfile,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RenderStartArgs {
    expected_fingerprint: String,
    profile: RenderProfile,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct JobArgs {
    job_ref: String,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DoctorOutput {
    driver_version: String,
    motion_canvas_version: String,
    node_version: String,
    managed_schema_version: u32,
    renderer_mode: String,
    network: bool,
    project_mounted: bool,
    media_mounted: bool,
    output_mounted: bool,
    runtime_mounted: bool,
    render_available: bool,
    renderer_reason: String,
    active_jobs: usize,
    capability_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    runtime_probe: Option<runtime_probe::RuntimeVersionProbe>,
}
// Schema-only view for the legacy deep-inspection response. Runtime Project
// validation remains complete; this avoids recursively embedding Motion authoring IR.
#[allow(dead_code)]
#[derive(Debug, Clone, JsonSchema)]
struct ProjectInspectSceneSchema {
    id: String,
    name: String,
    duration_ms: u64,
    nodes: Vec<Value>,
    animations: Vec<Value>,
    cues: Vec<Value>,
    transition: Option<Value>,
}
#[allow(dead_code)]
#[derive(Debug, Clone, JsonSchema)]
struct ProjectInspectSchema {
    authoring: Option<Value>,
    schema_version: u32,
    component_version: u32,
    id: String,
    generation: String,
    revision: u64,
    settings: Settings,
    theme: Theme,
    variables: BTreeMap<String, Value>,
    scenes: Vec<ProjectInspectSceneSchema>,
    assets: Vec<Asset>,
    audio: Vec<AudioTrack>,
}
#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SnapshotOutput {
    #[schemars(with = "ProjectInspectSchema")]
    project: Project,
    fingerprint: String,
    refs: Vec<ObjectRef>,
    generated: Vec<crate::compiler::GeneratedFile>,
}
#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ValidationOutput {
    valid: bool,
    fingerprint: String,
    revision: u64,
    generated_fingerprint: String,
}
#[derive(Debug, Clone, Copy, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ProjectMode {
    Managed,
    ManagedIsland,
    External,
    Empty,
}
#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ProjectDetectOutput {
    mode: ProjectMode,
    package_json: bool,
    project_entry: bool,
    motion_canvas_version: Option<String>,
    exact_runtime_match: bool,
    mutation_supported: bool,
    managed_root: Option<String>,
    bridge: Option<String>,
}
#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MutationOutput {
    applied: bool,
    source_fingerprint: Option<String>,
    resulting_fingerprint: String,
    revision: u64,
    diff: SemanticDiff,
    generated: Vec<crate::compiler::GeneratedFile>,
    refs: Vec<ObjectRef>,
}
#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct IslandCreateOutput {
    applied: bool,
    managed_root: String,
    semantic_file: String,
    bridge: String,
    import_example: Option<String>,
    mutation: MutationOutput,
}
#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SceneItem {
    id: String,
    name: String,
    duration_ms: u64,
    reference: String,
}
#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NodeItem {
    id: String,
    name: String,
    kind: NodeKind,
    parent: Option<String>,
    reference: String,
}
#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SemanticTypesOutput {
    motion_canvas_version: String,
    managed_type_count: usize,
    items: Vec<NodeTypeDescriptor>,
}
#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NodeInspectOutput {
    fingerprint: String,
    revision: u64,
    reference: String,
    node: Node,
    semantic_type: NodeTypeDescriptor,
}
#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NodePropertyOutput {
    fingerprint: String,
    revision: u64,
    node_ref: String,
    descriptor: crate::semantic::PropertyDescriptor,
    is_set: bool,
    value: Value,
}
#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AssetItem {
    id: String,
    kind: AssetKind,
    path: String,
    sha256: String,
    bytes: u64,
    reference: String,
}
#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CueItem {
    id: String,
    name: String,
    at_ms: u64,
    reference: String,
}
#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AnimationItem {
    id: String,
    target: String,
    property: AnimatedProperty,
    reference: String,
}
#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ListOutput<T> {
    fingerprint: String,
    revision: u64,
    items: Vec<T>,
}

fn imported_asset(
    id: &str,
    kind: AssetKind,
    source: &str,
    bytes: &[u8],
    provenance: Option<String>,
    license: Option<String>,
) -> Result<Asset> {
    if bytes.is_empty() || bytes.len() > MAX_ASSET_BYTES {
        return Err(Error::invalid("Imported asset byte size is invalid"));
    }
    let extension = Path::new(source)
        .extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| Error::invalid("Imported asset requires a supported file extension"))?;
    let dimensions = match kind {
        AssetKind::Image if extension == "png" => {
            let evidence = security::inspect_png(bytes)?;
            Some([evidence.width, evidence.height])
        }
        AssetKind::Font if matches!(extension.as_str(), "ttf" | "otf") => {
            crate::fonts::inspect(bytes)?;
            None
        }
        AssetKind::Svg if extension == "svg" => {
            let text = std::str::from_utf8(bytes)
                .map_err(|_| Error::invalid("SVG asset must be UTF-8"))?;
            security::validate_svg(text)?;
            None
        }
        AssetKind::Video if extension == "mp4" => {
            if bytes.len() < 12 || &bytes[4..8] != b"ftyp" {
                return Err(Error::invalid(
                    "MP4 asset has an invalid container signature",
                ));
            }
            None
        }
        AssetKind::Video if extension == "webm" => {
            if !bytes.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) {
                return Err(Error::invalid(
                    "WebM asset has an invalid container signature",
                ));
            }
            None
        }
        AssetKind::Audio if extension == "wav" => {
            if bytes.len() < 12 || !bytes.starts_with(b"RIFF") || &bytes[8..12] != b"WAVE" {
                return Err(Error::invalid(
                    "WAV asset has an invalid container signature",
                ));
            }
            None
        }
        AssetKind::Audio if extension == "ogg" => {
            if !bytes.starts_with(b"OggS") {
                return Err(Error::invalid(
                    "Ogg asset has an invalid container signature",
                ));
            }
            None
        }
        AssetKind::Audio if extension == "mp3" => {
            let frame_sync = bytes.len() >= 2 && bytes[0] == 0xff && bytes[1] & 0xe0 == 0xe0;
            if !bytes.starts_with(b"ID3") && !frame_sync {
                return Err(Error::invalid("MP3 asset has an invalid stream signature"));
            }
            None
        }
        _ => {
            return Err(Error::invalid(
                "Asset kind and extension are not in the managed import allowlist",
            ));
        }
    };
    Ok(Asset {
        id: id.into(),
        kind,
        path: format!("assets/{id}.{extension}"),
        sha256: security::sha256(bytes),
        bytes: bytes.len() as u64,
        dimensions,
        duration_ms: None,
        provenance,
        license,
    })
}

fn external_motion_canvas_version(bytes: &[u8]) -> Result<Option<String>> {
    let package: Value = serde_json::from_slice(bytes)?;
    let object = package
        .as_object()
        .ok_or_else(|| Error::invalid("External package.json must contain an object"))?;
    for section in ["dependencies", "devDependencies"] {
        if let Some(dependencies) = object.get(section).and_then(Value::as_object)
            && let Some(value) = dependencies.get("@motion-canvas/core")
        {
            let version = value.as_str().ok_or_else(|| {
                Error::invalid("Motion Canvas dependency version must be a string")
            })?;
            if version.is_empty() || version.len() > 64 || version.chars().any(char::is_control) {
                return Err(Error::invalid(
                    "Motion Canvas dependency version exceeds bounds",
                ));
            }
            return Ok(Some(version.into()));
        }
    }
    Ok(None)
}

pub struct MotionDriver {
    composition: composition::CompositionRuntime,
    roots: BTreeMap<String, PathBuf>,
    store: Option<ProjectStore>,
    renderer: RenderManager,
    renderer_reason: String,
}
impl MotionDriver {
    fn store_for_project_root(root: &Path) -> Result<ProjectStore> {
        let island = root.join(crate::store::ISLAND_DIR);
        if !root.join(crate::store::SEMANTIC_FILE).try_exists()?
            && island.join(crate::store::SEMANTIC_FILE).try_exists()?
        {
            ProjectStore::open_island(crate::security::canonical_path(&island)?)
        } else {
            ProjectStore::open(root)
        }
    }

    pub fn production() -> Result<Self> {
        let roots: BTreeMap<String, PathBuf> =
            ["project", "media", "output", "runtime", "fontconfig"]
                .into_iter()
                .filter_map(|name| {
                    workspace_mount(name)
                        .ok()
                        .filter(|path| path.is_dir())
                        .map(|path| (name.to_owned(), path))
                })
                .collect();
        let store = roots
            .get("project")
            .map(|root| Self::store_for_project_root(root))
            .transpose()?;
        let host_tools = std::env::var_os("SEMWRIGHT_DRIVER_HOST_TOOLS").is_some();
        let required = ["project", "output", "runtime", "fontconfig"];
        let missing = required
            .into_iter()
            .filter(|name| !roots.contains_key(*name))
            .collect::<Vec<_>>();
        let host_managed = host_tools && missing.is_empty();
        let renderer_reason = if host_managed {
            "Host-managed protocol-v7 runtime tools are available".into()
        } else if !host_tools {
            "Host-managed runtime-tool authority is absent".into()
        } else {
            format!(
                "Host-managed runtime mounts are missing: {}",
                missing.join(",")
            )
        };
        let output = roots
            .get("output")
            .cloned()
            .unwrap_or_else(|| PathBuf::from("."));
        let renderer = RenderManager::new(host_managed, output);
        Ok(Self {
            composition: Default::default(),
            roots,
            store,
            renderer,
            renderer_reason,
        })
    }
    #[cfg(test)]
    pub fn for_project_root(root: &Path) -> Result<Self> {
        let mut roots = BTreeMap::new();
        roots.insert("project".into(), root.to_path_buf());
        let renderer = RenderManager::new(false, root.join("test-output"));
        Ok(Self {
            composition: Default::default(),
            roots,
            store: Some(Self::store_for_project_root(root)?),
            renderer,
            renderer_reason: "Test harness has no owner-approved render runtime".into(),
        })
    }
    #[cfg(test)]
    pub fn for_project_and_media_roots(project: &Path, media: &Path) -> Result<Self> {
        let mut driver = Self::for_project_root(project)?;
        driver.roots.insert("media".into(), media.to_path_buf());
        Ok(driver)
    }
    fn store(&self) -> Result<&ProjectStore> {
        self.store
            .as_ref()
            .ok_or_else(|| Error::new(ErrorCode::Unavailable, "Project grant is not mounted"))
    }
    fn load(&self) -> Result<Snapshot> {
        self.store()?.load()
    }
    fn optional_project_file(&self, relative: &str, limit: usize) -> Result<Option<Vec<u8>>> {
        let root = self
            .roots
            .get("project")
            .ok_or_else(|| Error::new(ErrorCode::Unavailable, "Project grant is not mounted"))?;
        match crate::store::read_granted_file(root, relative, limit) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.code == ErrorCode::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }
    fn detect_project(&self) -> Result<ProjectDetectOutput> {
        let semantic =
            self.optional_project_file(crate::store::SEMANTIC_FILE, MAX_PROJECT_BYTES)?;
        let island_semantic = self.optional_project_file(
            &format!(
                "{}/{}",
                crate::store::ISLAND_DIR,
                crate::store::SEMANTIC_FILE
            ),
            MAX_PROJECT_BYTES,
        )?;
        let package = self.optional_project_file("package.json", 65_536)?;
        let project_entry = self
            .optional_project_file("src/project.ts", 262_144)?
            .is_some();
        let version = package
            .as_deref()
            .map(external_motion_canvas_version)
            .transpose()?
            .flatten();
        if let Some(bytes) = semantic {
            validate::parse(&bytes)?;
            return Ok(ProjectDetectOutput {
                mode: ProjectMode::Managed,
                package_json: package.is_some(),
                project_entry,
                motion_canvas_version: Some(MOTION_CANVAS_VERSION.into()),
                exact_runtime_match: true,
                mutation_supported: true,
                managed_root: Some(".".into()),
                bridge: None,
            });
        }
        if let Some(bytes) = island_semantic {
            validate::parse(&bytes)?;
            let exact = version.as_deref() == Some(MOTION_CANVAS_VERSION);
            return Ok(ProjectDetectOutput {
                mode: ProjectMode::ManagedIsland,
                package_json: package.is_some(),
                project_entry,
                motion_canvas_version: version,
                exact_runtime_match: exact,
                mutation_supported: exact && project_entry,
                managed_root: Some(crate::store::ISLAND_DIR.into()),
                bridge: Some(format!(
                    "{}/{}",
                    crate::store::ISLAND_DIR,
                    crate::store::ISLAND_BRIDGE
                )),
            });
        }
        Ok(ProjectDetectOutput {
            mode: if package.is_some() || project_entry {
                ProjectMode::External
            } else {
                ProjectMode::Empty
            },
            package_json: package.is_some(),
            project_entry,
            exact_runtime_match: version.as_deref() == Some(MOTION_CANVAS_VERSION),
            motion_canvas_version: version,
            mutation_supported: false,
            managed_root: None,
            bridge: None,
        })
    }

    fn ensure_island_runtime_compatible(&self) -> Result<()> {
        let Some(store) = &self.store else {
            return Err(Error::new(
                ErrorCode::Unavailable,
                "Project grant is not mounted",
            ));
        };
        if !store.is_island() {
            return Ok(());
        }
        let detected = self.detect_project()?;
        if detected.mode == ProjectMode::ManagedIsland && detected.mutation_supported {
            return Ok(());
        }
        Err(Error::new(
            ErrorCode::Conflict,
            "Managed island host is no longer an exact Motion Canvas 3.17.2 project; mutation and new renders are refused",
        ))
    }

    fn parse<T: DeserializeOwned>(args: Value) -> Result<T> {
        serde_json::from_value(args).map_err(Into::into)
    }
    fn schema<T: JsonSchema>() -> Result<Value> {
        Ok(serde_json::to_value(schema_for!(T))?)
    }
    fn cap<T: JsonSchema, O: JsonSchema>(
        name: &str,
        description: &str,
        risk: Risk,
        idempotency: Idempotency,
        dry_run: bool,
    ) -> Result<Capability> {
        Ok(Capability {
            descriptor: CommandDescriptor {
                name: name.into(),
                version: "1".into(),
                description: description.into(),
                input_schema: Self::schema::<T>()?,
                output_schema: Self::schema::<O>()?,
                requires: vec![SCOPE.into()],
                risk,
                idempotency,
                timeout_ms: 30_000,
                dry_run,
                interactive_consent: false,
                backends: vec![SCOPE.into()],
            },
            aliases: vec![],
            tags: vec!["motion-canvas".into(), "managed".into()],
            object_types: vec!["motion-project".into()],
        })
    }
    fn render_execute_capability() -> Result<Capability> {
        let mut capability = Self::cap::<RenderStartArgs, JobView>(
            "driver.motion-canvas.render.execute",
            "Render a bounded Motion Canvas frame sequence synchronously with protocol progress, artifacts and cooperative cancellation",
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
            false,
        )?;
        capability.descriptor.timeout_ms = 300_000;
        capability
            .tags
            .push(artifact_output_tag("image/png-sequence")?);
        Ok(capability)
    }

    fn catalog() -> Result<Vec<Capability>> {
        let mut capabilities = vec![
            Self::cap::<DoctorArgs, DoctorOutput>(
                "driver.motion-canvas.doctor",
                "Inspect bounded Motion Canvas driver and renderer prerequisites",
                Risk::ReadOnly,
                Idempotency::ReadOnly,
                true,
            )?,
            Self::cap::<EmptyArgs, SemanticTypesOutput>(
                "driver.motion-canvas.semantic.types",
                "List the version-pinned managed Motion Canvas node types and typed property surface",
                Risk::ReadOnly,
                Idempotency::ReadOnly,
                true,
            )?,
            Self::cap::<SemanticDescribeArgs, NodeTypeDescriptor>(
                "driver.motion-canvas.semantic.describe",
                "Describe one managed node type and its safe upstream property mapping",
                Risk::ReadOnly,
                Idempotency::ReadOnly,
                true,
            )?,
            Self::cap::<EmptyArgs, ProjectDetectOutput>(
                "driver.motion-canvas.project.detect",
                "Detect managed or external Motion Canvas project metadata without executing project code",
                Risk::ReadOnly,
                Idempotency::ReadOnly,
                true,
            )?,
            Self::cap::<EmptyArgs, SnapshotOutput>(
                "driver.motion-canvas.project.inspect",
                "Inspect the authoritative managed semantic project, refs and deterministic generated inventory",
                Risk::ReadOnly,
                Idempotency::ReadOnly,
                true,
            )?,
            Self::cap::<EmptyArgs, ValidationOutput>(
                "driver.motion-canvas.project.validate",
                "Validate the managed project and deterministic compiler without writing",
                Risk::ReadOnly,
                Idempotency::ReadOnly,
                true,
            )?,
            Self::cap::<CreateArgs, MutationOutput>(
                "driver.motion-canvas.project.create",
                "Create a managed semwright-motion.json project or truthfully dry-run creation",
                Risk::MutatingReversible,
                Idempotency::NonIdempotent,
                true,
            )?,
            Self::cap::<CreateArgs, IslandCreateOutput>(
                "driver.motion-canvas.project.island.create",
                "Create an isolated Semwright-managed scene island inside an exact-version external Motion Canvas project without editing human TypeScript",
                Risk::MutatingReversible,
                Idempotency::NonIdempotent,
                true,
            )?,
            Self::cap::<ApplyArgs, MutationOutput>(
                "driver.motion-canvas.project.diff",
                "Validate refs and compute semantic/generated impact without writing",
                Risk::ReadOnly,
                Idempotency::ReadOnly,
                true,
            )?,
            Self::cap::<ApplyArgs, MutationOutput>(
                "driver.motion-canvas.project.apply",
                "Apply an atomic bounded semantic transaction or dry-run it",
                Risk::MutatingReversible,
                Idempotency::NonIdempotent,
                true,
            )?,
            Self::cap::<EmptyArgs, ListOutput<SceneItem>>(
                "driver.motion-canvas.scene.list",
                "List managed scenes with revision-bound refs",
                Risk::ReadOnly,
                Idempotency::ReadOnly,
                true,
            )?,
            Self::cap::<SceneScopeArgs, ListOutput<NodeItem>>(
                "driver.motion-canvas.node.list",
                "List managed nodes, optionally scoped to a scene ref",
                Risk::ReadOnly,
                Idempotency::ReadOnly,
                true,
            )?,
            Self::cap::<NodeInspectArgs, NodeInspectOutput>(
                "driver.motion-canvas.node.inspect",
                "Inspect one revision-bound managed node together with its semantic type descriptor",
                Risk::ReadOnly,
                Idempotency::ReadOnly,
                true,
            )?,
            Self::cap::<NodePropertyGetArgs, NodePropertyOutput>(
                "driver.motion-canvas.node.property.get",
                "Read one canonical typed property from a revision-bound managed node",
                Risk::ReadOnly,
                Idempotency::ReadOnly,
                true,
            )?,
            Self::cap::<NodePropertySetArgs, MutationOutput>(
                "driver.motion-canvas.node.property.set",
                "Set or reset one registry-approved managed node property atomically",
                Risk::MutatingReversible,
                Idempotency::NonIdempotent,
                true,
            )?,
            Self::cap::<AssetImportArgs, MutationOutput>(
                "driver.motion-canvas.asset.import",
                "Import a bounded local media file from the owner-granted media root into the managed project",
                Risk::MutatingReversible,
                Idempotency::NonIdempotent,
                true,
            )?,
            Self::cap::<EmptyArgs, ListOutput<AssetItem>>(
                "driver.motion-canvas.asset.list",
                "List local managed media assets with hashes and refs",
                Risk::ReadOnly,
                Idempotency::ReadOnly,
                true,
            )?,
            Self::cap::<SceneScopeArgs, ListOutput<CueItem>>(
                "driver.motion-canvas.cue.list",
                "List named timing cues, optionally scoped to a scene ref",
                Risk::ReadOnly,
                Idempotency::ReadOnly,
                true,
            )?,
            Self::cap::<SceneScopeArgs, ListOutput<AnimationItem>>(
                "driver.motion-canvas.animation.list",
                "List declarative animations, optionally scoped to a scene ref",
                Risk::ReadOnly,
                Idempotency::ReadOnly,
                true,
            )?,
            Self::cap::<RenderPlanArgs, RenderPlan>(
                "driver.motion-canvas.render.plan",
                "Validate a bounded deterministic frame render plan",
                Risk::ReadOnly,
                Idempotency::ReadOnly,
                true,
            )?,
            Self::cap::<RenderStartArgs, JobView>(
                "driver.motion-canvas.render.start",
                "Start a bounded driver-local Motion Canvas render job",
                Risk::MutatingReversible,
                Idempotency::NonIdempotent,
                false,
            )?,
            Self::render_execute_capability()?,
            Self::cap::<JobArgs, JobView>(
                "driver.motion-canvas.render.status",
                "Inspect the observed phase of a driver-local render job",
                Risk::ReadOnly,
                Idempotency::ReadOnly,
                true,
            )?,
            Self::cap::<JobArgs, JobView>(
                "driver.motion-canvas.render.cancel",
                "Request cancellation of a driver-local render job and its child process tree",
                Risk::MutatingReversible,
                Idempotency::Idempotent,
                false,
            )?,
            Self::cap::<JobArgs, JobView>(
                "driver.motion-canvas.render.result",
                "Return validated render artifact metadata for a terminal job",
                Risk::ReadOnly,
                Idempotency::ReadOnly,
                true,
            )?,
        ];
        capabilities.extend(composition::catalog()?);
        Ok(capabilities)
    }
    fn ref_for(snapshot: &Snapshot, kind: Kind, id: &str) -> String {
        Reference::new(&snapshot.project, &snapshot.source_sha256, kind, id).encode()
    }
    fn checked_scene(snapshot: &Snapshot, value: &str) -> Result<String> {
        let reference = Reference::decode(value)?;
        reference.check(&snapshot.project, &snapshot.source_sha256, Kind::Scene)?;
        Ok(reference.id)
    }
    fn mutation_struct(
        source: Option<String>,
        snapshot: &Snapshot,
        diff: SemanticDiff,
        applied: bool,
    ) -> MutationOutput {
        MutationOutput {
            applied,
            source_fingerprint: source,
            resulting_fingerprint: snapshot.source_sha256.clone(),
            revision: snapshot.project.revision,
            diff,
            generated: snapshot.generated.inventory(),
            refs: refs::all(&snapshot.project, &snapshot.source_sha256),
        }
    }
    fn mutation_output(
        source: Option<String>,
        snapshot: &Snapshot,
        diff: SemanticDiff,
        applied: bool,
    ) -> Result<Value> {
        Ok(serde_json::to_value(Self::mutation_struct(
            source, snapshot, diff, applied,
        ))?)
    }
    fn prospective_output(
        source: Option<String>,
        prepared: edit::PreparedTransaction,
    ) -> Result<Value> {
        let fingerprint = security::sha256(&serde_json::to_vec_pretty(&prepared.project)?);
        let snapshot = Snapshot {
            project: prepared.project,
            source_sha256: fingerprint,
            generated: prepared.generated,
            generated_dir: None,
        };
        Self::mutation_output(source, &snapshot, prepared.diff, false)
    }
    fn checked_render_input(&self, args: Value) -> Result<RenderStartArgs> {
        Self::parse(args)
    }

    fn prepare_render(&self, input: &RenderStartArgs) -> Result<Snapshot> {
        self.ensure_island_runtime_compatible()?;
        let mut snapshot = self.load()?;
        if input.expected_fingerprint != snapshot.source_sha256 {
            return Err(Error::new(
                ErrorCode::StaleReference,
                "Managed project fingerprint changed; inspect again",
            ));
        }
        let generated = self.store()?.materialize(&snapshot)?;
        snapshot.generated_dir = Some(generated);
        Ok(snapshot)
    }

    async fn start_render_from_input(
        &self,
        input: RenderStartArgs,
        context: &DriverExecutionContext,
    ) -> Result<JobView> {
        context.check_cancelled()?;
        let snapshot = self.prepare_render(&input)?;
        let project_root = self
            .roots
            .get("project")
            .ok_or_else(|| Error::new(ErrorCode::Unavailable, "Project grant is not mounted"))?;
        self.renderer
            .start_host(&snapshot, project_root, input.profile, context)
            .await
    }

    async fn execute_render_with_context(
        &self,
        input: RenderStartArgs,
        context: &DriverExecutionContext,
    ) -> Result<JobView> {
        context.check_cancelled()?;
        let started = self.start_render_from_input(input, context).await?;
        let job_ref = started.job_ref.clone();
        context.report_progress(
            JobProgress {
                completed: 0,
                total: None,
                message: Some("Motion Canvas render queued".into()),
            },
            vec![],
        )?;
        let cancellation = context.cancellation();
        let mut last_state = Some(started.state);
        loop {
            tokio::select! {
                _ = cancellation.cancelled() => {
                    let _ = self.renderer.cancel_host(&job_ref, context).await;
                    return Err(Error::new(ErrorCode::Cancelled, "Motion Canvas render cancelled by request"));
                }
                _ = tokio::time::sleep(Duration::from_millis(50)) => {}
            }
            let view = self.renderer.status_host(&job_ref, context).await?;
            if last_state.as_ref() != Some(&view.state) {
                last_state = Some(view.state.clone());
                let message = match view.state {
                    RenderState::Queued => "Motion Canvas render queued",
                    RenderState::Starting => "Motion Canvas renderer starting",
                    RenderState::Rendering => "Motion Canvas frames rendering",
                    RenderState::Succeeded => "Motion Canvas render succeeded",
                    RenderState::Failed => "Motion Canvas render failed",
                    RenderState::Cancelled => "Motion Canvas render cancelled",
                };
                context.report_progress(
                    JobProgress {
                        completed: u64::from(matches!(view.state, RenderState::Succeeded)),
                        total: matches!(view.state, RenderState::Succeeded).then_some(1),
                        message: Some(message.into()),
                    },
                    if let (RenderState::Succeeded, Some(artifact)) = (&view.state, &view.artifact)
                    {
                        vec![JobArtifact {
                            name: "motion-canvas-frame-sequence-manifest".into(),
                            reference: artifact.manifest.clone(),
                            media_type: Some("application/json".into()),
                            sha256: Some(artifact.manifest_sha256.clone()),
                            bytes: Some(artifact.manifest_bytes),
                        }]
                    } else {
                        vec![]
                    },
                )?;
            }
            match view.state {
                RenderState::Succeeded => return Ok(view),
                RenderState::Cancelled => {
                    return Err(Error::new(
                        ErrorCode::Cancelled,
                        "Motion Canvas render cancelled",
                    ));
                }
                RenderState::Failed => {
                    // A terminal renderer failure is still an observed JobView outcome.
                    // Returning the declared output preserves the allowlisted failure
                    // class without exposing renderer stderr or untrusted messages.
                    return Ok(view);
                }
                RenderState::Queued | RenderState::Starting | RenderState::Rendering => {}
            }
        }
    }

    async fn dispatch(&mut self, command: &str, args: Value) -> Result<Value> {
        match command {
            "driver.motion-canvas.doctor" => {
                let input: DoctorArgs = Self::parse(args)?;
                if input.probe_runtime {
                    return Err(Error::new(
                        ErrorCode::ProtocolMismatch,
                        "Runtime package probe requires Host session context",
                    ));
                }
                Ok(serde_json::to_value(DoctorOutput {
                    driver_version: env!("CARGO_PKG_VERSION").into(),
                    motion_canvas_version: MOTION_CANVAS_VERSION.into(),
                    node_version: NODE_VERSION.into(),
                    managed_schema_version: SCHEMA_VERSION,
                    renderer_mode: "pinned_vite_playwright_harness".into(),
                    network: false,
                    project_mounted: self.roots.contains_key("project"),
                    media_mounted: self.roots.contains_key("media"),
                    output_mounted: self.roots.contains_key("output"),
                    runtime_mounted: self.roots.contains_key("runtime"),
                    render_available: self.renderer.available(),
                    renderer_reason: self.renderer_reason.clone(),
                    active_jobs: self.renderer.active_count().await,
                    capability_count: Self::catalog()?.len(),
                    runtime_probe: None,
                })?)
            }
            "driver.motion-canvas.semantic.types" => {
                let _: EmptyArgs = Self::parse(args)?;
                let items = semantic::node_types();
                Ok(serde_json::to_value(SemanticTypesOutput {
                    motion_canvas_version: MOTION_CANVAS_VERSION.into(),
                    managed_type_count: items.len(),
                    items,
                })?)
            }
            "driver.motion-canvas.semantic.describe" => {
                let input: SemanticDescribeArgs = Self::parse(args)?;
                let item = semantic::node_types()
                    .into_iter()
                    .find(|item| item.kind == input.kind)
                    .ok_or_else(|| Error::invalid("Unknown managed Motion Canvas node type"))?;
                Ok(serde_json::to_value(item)?)
            }
            "driver.motion-canvas.project.detect" => {
                let _: EmptyArgs = Self::parse(args)?;
                Ok(serde_json::to_value(self.detect_project()?)?)
            }
            "driver.motion-canvas.project.inspect" => {
                let _: EmptyArgs = Self::parse(args)?;
                let snapshot = self.load()?;
                Ok(serde_json::to_value(SnapshotOutput {
                    refs: refs::all(&snapshot.project, &snapshot.source_sha256),
                    generated: snapshot.generated.inventory(),
                    fingerprint: snapshot.source_sha256,
                    project: snapshot.project,
                })?)
            }
            "driver.motion-canvas.project.validate" => {
                let _: EmptyArgs = Self::parse(args)?;
                let snapshot = self.load()?;
                Ok(serde_json::to_value(ValidationOutput {
                    valid: true,
                    fingerprint: snapshot.source_sha256,
                    revision: snapshot.project.revision,
                    generated_fingerprint: snapshot.generated.fingerprint()?,
                })?)
            }
            "driver.motion-canvas.project.create" => {
                let input: CreateArgs = Self::parse(args)?;
                if input.project.authoring.is_some() {
                    return Err(Error::new(
                        ErrorCode::Conflict,
                        "Authoring binding is server-owned; create high-level projects through composition.plan/apply",
                    ));
                }
                if matches!(
                    self.detect_project()?.mode,
                    ProjectMode::External | ProjectMode::ManagedIsland
                ) {
                    return Err(Error::new(
                        ErrorCode::Conflict,
                        "External or managed-island Motion Canvas projects require project.island.create; root takeover is refused",
                    ));
                }
                validate::project_valid(&input.project)?;
                if !input.project.assets.is_empty() || !input.project.audio.is_empty() {
                    return Err(Error::invalid(
                        "Create projects without media; import bounded media through asset.import before attaching audio",
                    ));
                }
                let generated = crate::compiler::compile(&input.project)?;
                let fingerprint = security::sha256(&serde_json::to_vec_pretty(&input.project)?);
                let provisional = Snapshot {
                    project: input.project.clone(),
                    source_sha256: fingerprint,
                    generated,
                    generated_dir: None,
                };
                if input.dry_run {
                    return Self::mutation_output(
                        None,
                        &provisional,
                        SemanticDiff::default(),
                        false,
                    );
                }
                let saved = self.store()?.create(&input.project)?;
                Self::mutation_output(None, &saved, SemanticDiff::default(), true)
            }
            "driver.motion-canvas.project.island.create" => {
                let input: CreateArgs = Self::parse(args)?;
                if input.project.authoring.is_some() {
                    return Err(Error::new(
                        ErrorCode::Conflict,
                        "Authoring binding is server-owned; create high-level projects through composition.plan/apply",
                    ));
                }
                let detected = self.detect_project()?;
                if detected.mode != ProjectMode::External
                    || !detected.project_entry
                    || !detected.exact_runtime_match
                {
                    return Err(Error::new(
                        ErrorCode::Conflict,
                        "Managed island requires an external project with src/project.ts and exact Motion Canvas 3.17.2",
                    ));
                }
                validate::project_valid(&input.project)?;
                if !input.project.assets.is_empty() || !input.project.audio.is_empty() {
                    return Err(Error::invalid(
                        "Create islands without media; import bounded media through asset.import after creation",
                    ));
                }
                let generated = crate::compiler::compile(&input.project)?;
                let fingerprint = security::sha256(&serde_json::to_vec_pretty(&input.project)?);
                let provisional = Snapshot {
                    project: input.project.clone(),
                    source_sha256: fingerprint,
                    generated,
                    generated_dir: None,
                };
                let mutation = if input.dry_run {
                    Self::mutation_struct(None, &provisional, SemanticDiff::default(), false)
                } else {
                    let project_root = self.roots.get("project").ok_or_else(|| {
                        Error::new(ErrorCode::Unavailable, "Project grant is not mounted")
                    })?;
                    let island_root = ProjectStore::create_island_root(project_root)?;
                    let island_store = ProjectStore::open_island(island_root)?;
                    let saved = island_store.create(&input.project)?;
                    self.store = Some(island_store);
                    Self::mutation_struct(None, &saved, SemanticDiff::default(), true)
                };
                let import_example = (!input.project.scenes.is_empty()).then(|| {
                    "import {scene0} from '../.semwright/motion/managed-scenes';".to_string()
                });
                Ok(serde_json::to_value(IslandCreateOutput {
                    applied: !input.dry_run,
                    managed_root: crate::store::ISLAND_DIR.into(),
                    semantic_file: format!(
                        "{}/{}",
                        crate::store::ISLAND_DIR,
                        crate::store::SEMANTIC_FILE
                    ),
                    bridge: format!(
                        "{}/{}",
                        crate::store::ISLAND_DIR,
                        crate::store::ISLAND_BRIDGE
                    ),
                    import_example,
                    mutation,
                })?)
            }
            "driver.motion-canvas.project.diff" | "driver.motion-canvas.project.apply" => {
                let input: ApplyArgs = Self::parse(args)?;
                if command.ends_with(".apply") {
                    self.ensure_island_runtime_compatible()?;
                }
                let current = self.load()?;
                if input.expected_fingerprint != current.source_sha256 {
                    return Err(Error::new(
                        ErrorCode::StaleReference,
                        "Managed project fingerprint changed; inspect again",
                    ));
                }
                let prepared =
                    edit::prepare(&current.project, &current.source_sha256, &input.operations)?;
                if command.ends_with(".diff") || input.dry_run {
                    return Self::prospective_output(Some(current.source_sha256), prepared);
                }
                let source = current.source_sha256;
                let diff = prepared.diff.clone();
                let saved = self.store()?.commit(&source, &prepared.project)?;
                Self::mutation_output(Some(source), &saved, diff, true)
            }
            "driver.motion-canvas.scene.list" => {
                let _: EmptyArgs = Self::parse(args)?;
                let s = self.load()?;
                let items = s
                    .project
                    .scenes
                    .iter()
                    .map(|x| SceneItem {
                        id: x.id.clone(),
                        name: x.name.clone(),
                        duration_ms: x.duration_ms,
                        reference: Self::ref_for(&s, Kind::Scene, &x.id),
                    })
                    .collect();
                Ok(serde_json::to_value(ListOutput {
                    fingerprint: s.source_sha256,
                    revision: s.project.revision,
                    items,
                })?)
            }
            "driver.motion-canvas.node.list" => {
                let input: SceneScopeArgs = Self::parse(args)?;
                let s = self.load()?;
                let scene = input
                    .scene_ref
                    .as_deref()
                    .map(|r| Self::checked_scene(&s, r))
                    .transpose()?;
                let items = s
                    .project
                    .scenes
                    .iter()
                    .filter(|x| scene.as_ref().is_none_or(|id| &x.id == id))
                    .flat_map(|x| x.nodes.iter())
                    .map(|n| NodeItem {
                        id: n.id.clone(),
                        name: n.name.clone(),
                        kind: n.kind,
                        parent: n.parent.clone(),
                        reference: Self::ref_for(&s, Kind::Node, &n.id),
                    })
                    .collect();
                Ok(serde_json::to_value(ListOutput {
                    fingerprint: s.source_sha256,
                    revision: s.project.revision,
                    items,
                })?)
            }
            "driver.motion-canvas.node.inspect" => {
                let input: NodeInspectArgs = Self::parse(args)?;
                let snapshot = self.load()?;
                let reference = Reference::decode(&input.node_ref)?;
                reference.check(&snapshot.project, &snapshot.source_sha256, Kind::Node)?;
                let node = snapshot
                    .project
                    .scenes
                    .iter()
                    .flat_map(|scene| scene.nodes.iter())
                    .find(|node| node.id == reference.id)
                    .cloned()
                    .ok_or_else(|| {
                        Error::new(ErrorCode::StaleReference, "Managed node no longer exists")
                    })?;
                let semantic_type = semantic::node_types()
                    .into_iter()
                    .find(|item| item.kind == node.kind)
                    .expect("all managed node kinds are registered");
                Ok(serde_json::to_value(NodeInspectOutput {
                    fingerprint: snapshot.source_sha256.clone(),
                    revision: snapshot.project.revision,
                    reference: Self::ref_for(&snapshot, Kind::Node, &node.id),
                    node,
                    semantic_type,
                })?)
            }
            "driver.motion-canvas.node.property.get" => {
                let input: NodePropertyGetArgs = Self::parse(args)?;
                let snapshot = self.load()?;
                let reference = Reference::decode(&input.node_ref)?;
                reference.check(&snapshot.project, &snapshot.source_sha256, Kind::Node)?;
                let node = snapshot
                    .project
                    .scenes
                    .iter()
                    .flat_map(|scene| scene.nodes.iter())
                    .find(|node| node.id == reference.id)
                    .ok_or_else(|| {
                        Error::new(ErrorCode::StaleReference, "Managed node no longer exists")
                    })?;
                let descriptor = semantic::property(node.kind, &input.property)
                    .ok_or_else(|| Error::invalid("Unknown canonical property for node type"))?;
                let value = if descriptor.storage == crate::semantic::PropertyStorage::Semantic {
                    node.properties
                        .semantic
                        .get(&input.property)
                        .map(serde_json::to_value)
                        .transpose()?
                        .unwrap_or(Value::Null)
                } else {
                    serde_json::to_value(&node.properties)?
                        .as_object()
                        .and_then(|object| object.get(&input.property))
                        .cloned()
                        .unwrap_or(Value::Null)
                };
                Ok(serde_json::to_value(NodePropertyOutput {
                    fingerprint: snapshot.source_sha256.clone(),
                    revision: snapshot.project.revision,
                    node_ref: Self::ref_for(&snapshot, Kind::Node, &node.id),
                    descriptor,
                    is_set: !value.is_null(),
                    value,
                })?)
            }
            "driver.motion-canvas.node.property.set" => {
                let input: NodePropertySetArgs = Self::parse(args)?;
                self.ensure_island_runtime_compatible()?;
                let current = self.load()?;
                if input.expected_fingerprint != current.source_sha256 {
                    return Err(Error::new(
                        ErrorCode::StaleReference,
                        "Managed project fingerprint changed; inspect again",
                    ));
                }
                let reference = Reference::decode(&input.node_ref)?;
                reference.check(&current.project, &current.source_sha256, Kind::Node)?;
                let node = current
                    .project
                    .scenes
                    .iter()
                    .flat_map(|scene| scene.nodes.iter())
                    .find(|node| node.id == reference.id)
                    .ok_or_else(|| {
                        Error::new(ErrorCode::StaleReference, "Managed node no longer exists")
                    })?;
                let descriptor = semantic::property(node.kind, &input.property)
                    .ok_or_else(|| Error::invalid("Unknown canonical property for node type"))?;
                let mut patch = serde_json::Map::new();
                if descriptor.storage == crate::semantic::PropertyStorage::Semantic {
                    let mut values = node.properties.semantic.clone();
                    match input.edit {
                        NodePropertyEdit::Set { value } => {
                            let value: SemanticValue = serde_json::from_value(value)?;
                            values.insert(input.property.clone(), value);
                        }
                        NodePropertyEdit::Reset => {
                            values.remove(&input.property);
                        }
                    }
                    patch.insert("semantic".into(), serde_json::to_value(values)?);
                } else {
                    let value = match input.edit {
                        NodePropertyEdit::Set { value } => value,
                        NodePropertyEdit::Reset
                            if matches!(input.property.as_str(), "filters" | "pixel_effects") =>
                        {
                            json!([])
                        }
                        NodePropertyEdit::Reset => Value::Null,
                    };
                    patch.insert(input.property.clone(), value);
                }
                let prepared = edit::prepare(
                    &current.project,
                    &current.source_sha256,
                    &[Operation::NodePatch {
                        node_ref: input.node_ref,
                        patch: Value::Object(patch),
                        name: None,
                    }],
                )?;
                if input.dry_run {
                    return Self::prospective_output(Some(current.source_sha256), prepared);
                }
                let source = current.source_sha256;
                let diff = prepared.diff.clone();
                let saved = self.store()?.commit(&source, &prepared.project)?;
                Self::mutation_output(Some(source), &saved, diff, true)
            }
            "driver.motion-canvas.asset.import" => {
                let input: AssetImportArgs = Self::parse(args)?;
                self.ensure_island_runtime_compatible()?;
                let current = self.load()?;
                if input.expected_fingerprint != current.source_sha256 {
                    return Err(Error::new(
                        ErrorCode::StaleReference,
                        "Managed project fingerprint changed; inspect again",
                    ));
                }
                if !security::identifier(&input.id) {
                    return Err(Error::invalid("Asset ID is not canonical"));
                }
                security::relative_path(&input.source)?;
                let media = self.roots.get("media").ok_or_else(|| {
                    Error::new(ErrorCode::Unavailable, "Media grant is not mounted")
                })?;
                let bytes = crate::store::read_granted_file(media, &input.source, MAX_ASSET_BYTES)?;
                if let Some(expected) = &input.expected_sha256
                    && (!security::digest(expected) || security::sha256(&bytes) != *expected)
                {
                    return Err(Error::new(
                        ErrorCode::StaleReference,
                        "Imported media bytes do not match the expected content digest",
                    ));
                }
                let asset = imported_asset(
                    &input.id,
                    input.kind,
                    &input.source,
                    &bytes,
                    input.provenance,
                    input.license,
                )?;
                if current
                    .project
                    .assets
                    .iter()
                    .any(|existing| existing.id == asset.id || existing.path == asset.path)
                {
                    return Err(Error::new(
                        ErrorCode::Conflict,
                        "Managed asset ID or destination already exists",
                    ));
                }
                if self.store()?.root().join(&asset.path).try_exists()? {
                    return Err(Error::new(
                        ErrorCode::Conflict,
                        "Managed asset destination already exists on disk",
                    ));
                }
                let project = crate::authoring::register_asset(&current.project, asset.clone())?;
                let generated = crate::compiler::compile(&project)?;
                let diff = crate::diff::between(&current.project, &project)?;
                if input.dry_run {
                    return Self::prospective_output(
                        Some(current.source_sha256),
                        edit::PreparedTransaction {
                            project,
                            diff,
                            generated,
                            render_invalidated: true,
                        },
                    );
                }
                let source = current.source_sha256;
                self.store()?.install_asset(&asset.path, &bytes)?;
                match self.store()?.commit(&source, &project) {
                    Ok(saved) => Self::mutation_output(Some(source), &saved, diff, true),
                    Err(error) => match self.store()?.load() {
                        Ok(observed)
                            if observed.project.revision == project.revision
                                && observed.project.assets.iter().any(|existing| {
                                    existing.id == asset.id
                                        && existing.path == asset.path
                                        && existing.sha256 == asset.sha256
                                }) =>
                        {
                            Err(error.uncertain())
                        }
                        Ok(observed)
                            if !observed
                                .project
                                .assets
                                .iter()
                                .any(|existing| existing.path == asset.path) =>
                        {
                            match self
                                .store()?
                                .remove_asset_if_matches(&asset.path, &asset.sha256)
                            {
                                Ok(()) => Err(error),
                                Err(rollback_error) => Err(Error::new(
                                    ErrorCode::Conflict,
                                    format!(
                                        "Asset import failed and rollback could not be proven: {rollback_error}"
                                    ),
                                )
                                .uncertain()),
                            }
                        }
                        Ok(_) | Err(_) => Err(error.uncertain()),
                    },
                }
            }
            "driver.motion-canvas.asset.list" => {
                let _: EmptyArgs = Self::parse(args)?;
                let s = self.load()?;
                let items = s
                    .project
                    .assets
                    .iter()
                    .map(|a| AssetItem {
                        id: a.id.clone(),
                        kind: a.kind,
                        path: a.path.clone(),
                        sha256: a.sha256.clone(),
                        bytes: a.bytes,
                        reference: Self::ref_for(&s, Kind::Asset, &a.id),
                    })
                    .collect();
                Ok(serde_json::to_value(ListOutput {
                    fingerprint: s.source_sha256,
                    revision: s.project.revision,
                    items,
                })?)
            }
            "driver.motion-canvas.cue.list" => {
                let input: SceneScopeArgs = Self::parse(args)?;
                let s = self.load()?;
                let scene = input
                    .scene_ref
                    .as_deref()
                    .map(|r| Self::checked_scene(&s, r))
                    .transpose()?;
                let items = s
                    .project
                    .scenes
                    .iter()
                    .filter(|x| scene.as_ref().is_none_or(|id| &x.id == id))
                    .flat_map(|x| x.cues.iter())
                    .map(|c| CueItem {
                        id: c.id.clone(),
                        name: c.name.clone(),
                        at_ms: c.time_ms,
                        reference: Self::ref_for(&s, Kind::Cue, &c.id),
                    })
                    .collect();
                Ok(serde_json::to_value(ListOutput {
                    fingerprint: s.source_sha256,
                    revision: s.project.revision,
                    items,
                })?)
            }
            "driver.motion-canvas.animation.list" => {
                let input: SceneScopeArgs = Self::parse(args)?;
                let s = self.load()?;
                let scene = input
                    .scene_ref
                    .as_deref()
                    .map(|r| Self::checked_scene(&s, r))
                    .transpose()?;
                let items = s
                    .project
                    .scenes
                    .iter()
                    .filter(|x| scene.as_ref().is_none_or(|id| &x.id == id))
                    .flat_map(|x| x.animations.iter())
                    .map(|a| AnimationItem {
                        id: a.id.clone(),
                        target: a.target.clone(),
                        property: a.property.clone(),
                        reference: Self::ref_for(&s, Kind::Animation, &a.id),
                    })
                    .collect();
                Ok(serde_json::to_value(ListOutput {
                    fingerprint: s.source_sha256,
                    revision: s.project.revision,
                    items,
                })?)
            }
            "driver.motion-canvas.render.plan" => {
                let input: RenderPlanArgs = Self::parse(args)?;
                let s = self.load()?;
                Ok(serde_json::to_value(validate::render_plan(
                    &s.project,
                    &input.profile,
                )?)?)
            }
            "driver.motion-canvas.render.start" => {
                let input = self.checked_render_input(args)?;
                let _ = self.prepare_render(&input)?;
                Err(Error::new(
                    ErrorCode::Unsupported,
                    "render.start requires Host-managed runtime-tool execution context",
                ))
            }
            "driver.motion-canvas.render.execute" => Err(Error::new(
                ErrorCode::Unsupported,
                "render.execute requires Host-managed runtime-tool execution context",
            )),
            "driver.motion-canvas.render.status"
            | "driver.motion-canvas.render.cancel"
            | "driver.motion-canvas.render.result" => {
                let input: JobArgs = Self::parse(args)?;
                let reference = Reference::decode(&input.job_ref)?;
                if reference.kind != Kind::RenderJob {
                    return Err(Error::invalid("Expected a render job ref"));
                }
                Err(Error::new(
                    ErrorCode::Unsupported,
                    "render job control requires Host-managed runtime-tool execution context",
                ))
            }
            _ => Err(Error::new(
                ErrorCode::Unsupported,
                "Unsupported Motion Canvas capability",
            )),
        }
    }
}
#[async_trait]
impl Driver for MotionDriver {
    fn id(&self) -> &str {
        ID
    }
    fn version(&self) -> &str {
        env!("CARGO_PKG_VERSION")
    }
    fn interfaces(&self) -> DriverInterfaces {
        DriverInterfaces {
            cooperative_cancellation: true,
            progress: true,
            artifacts: true,
            health: true,
            host_tools: std::env::var_os("SEMWRIGHT_DRIVER_HOST_TOOLS").is_some(),
            ..DriverInterfaces::default()
        }
    }
    async fn capabilities(&mut self) -> Result<Vec<Capability>> {
        Self::catalog()
    }
    async fn execute(&mut self, command: &str, digest: &str, args: Value) -> Result<Value> {
        if command.starts_with("driver.motion-canvas.composition.") {
            return Err(Error::new(
                ErrorCode::ProtocolMismatch,
                "Composition requires host session context",
            ));
        }
        let capability = Self::catalog()?
            .into_iter()
            .find(|c| c.descriptor.name == command)
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::Unsupported,
                    "Unsupported Motion Canvas capability",
                )
            })?;
        if descriptor_digest(&capability.descriptor)? != digest {
            return Err(Error::new(
                ErrorCode::StaleReference,
                "Pinned capability descriptor changed",
            ));
        }
        let validator = jsonschema::validator_for(&capability.descriptor.input_schema)
            .map_err(|_| Error::new(ErrorCode::Internal, "Invalid embedded capability schema"))?;
        if !validator.is_valid(&args) {
            return Err(Error::invalid(
                "Capability arguments do not match the strict schema",
            ));
        }
        let value = self.dispatch(command, args).await?;
        let validator = jsonschema::validator_for(&capability.descriptor.output_schema)
            .map_err(|_| Error::new(ErrorCode::Internal, "Invalid embedded output schema"))?;
        if !validator.is_valid(&value) {
            return Err(Error::new(
                ErrorCode::PluginProtocolError,
                "Motion Canvas driver produced output outside its descriptor schema",
            ));
        }
        Ok(value)
    }
    async fn execute_with_context(
        &mut self,
        command: &str,
        digest: &str,
        args: Value,
        context: DriverExecutionContext,
    ) -> Result<Value> {
        context.check_cancelled()?;
        if command.starts_with("driver.motion-canvas.composition.") {
            return self
                .execute_composition(command, digest, args, &context)
                .await;
        }
        let runtime_command = matches!(
            command,
            "driver.motion-canvas.render.start"
                | "driver.motion-canvas.render.execute"
                | "driver.motion-canvas.render.status"
                | "driver.motion-canvas.render.cancel"
                | "driver.motion-canvas.render.result"
        ) || (command == "driver.motion-canvas.doctor"
            && args.get("probe_runtime") == Some(&Value::Bool(true)));
        if !runtime_command {
            return self.execute(command, digest, args).await;
        }
        let capability = Self::catalog()?
            .into_iter()
            .find(|capability| capability.descriptor.name == command)
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::Unsupported,
                    "Unsupported Motion Canvas render capability",
                )
            })?;
        if descriptor_digest(&capability.descriptor)? != digest {
            return Err(Error::new(
                ErrorCode::StaleReference,
                "Pinned capability descriptor changed",
            ));
        }
        let validator = jsonschema::validator_for(&capability.descriptor.input_schema)
            .map_err(|_| Error::new(ErrorCode::Internal, "Invalid embedded capability schema"))?;
        if !validator.is_valid(&args) {
            return Err(Error::invalid(
                "Capability arguments do not match the strict schema",
            ));
        }
        let value = match command {
            "driver.motion-canvas.doctor" => {
                let input: DoctorArgs = Self::parse(args)?;
                if !input.probe_runtime
                    || !self.renderer.available()
                    || !self.roots.contains_key("runtime")
                {
                    return Err(Error::new(
                        ErrorCode::Unavailable,
                        "Host-managed Motion Canvas runtime mount is unavailable",
                    ));
                }
                let observed = runtime_probe::inspect(&context).await?;
                let mut value = self.dispatch(command, json!({})).await?;
                value["runtime_probe"] = serde_json::to_value(observed)?;
                value
            }
            "driver.motion-canvas.render.start" => {
                let input = self.checked_render_input(args)?;
                let source = input.expected_fingerprint.clone();
                let view = self.start_render_from_input(input, &context).await?;
                self.record_authoring_render(&context, &view, &source)?;
                serde_json::to_value(view)?
            }
            "driver.motion-canvas.render.execute" => {
                let input = self.checked_render_input(args)?;
                let source = input.expected_fingerprint.clone();
                let view = self.execute_render_with_context(input, &context).await?;
                self.record_authoring_render(&context, &view, &source)?;
                serde_json::to_value(view)?
            }
            "driver.motion-canvas.render.status"
            | "driver.motion-canvas.render.cancel"
            | "driver.motion-canvas.render.result" => {
                let input: JobArgs = Self::parse(args)?;
                let reference = Reference::decode(&input.job_ref)?;
                if reference.kind != Kind::RenderJob {
                    return Err(Error::invalid("Expected a render job ref"));
                }
                let view = if command.ends_with(".status") {
                    self.renderer.status_host(&input.job_ref, &context).await?
                } else if command.ends_with(".cancel") {
                    self.renderer.cancel_host(&input.job_ref, &context).await?
                } else {
                    self.renderer.result_host(&input.job_ref, &context).await?
                };
                serde_json::to_value(view)?
            }
            _ => unreachable!("runtime_command is exhaustively matched"),
        };
        let validator = jsonschema::validator_for(&capability.descriptor.output_schema)
            .map_err(|_| Error::new(ErrorCode::Internal, "Invalid embedded output schema"))?;
        if !validator.is_valid(&value) {
            return Err(Error::new(
                ErrorCode::PluginProtocolError,
                "Motion Canvas driver produced output outside its descriptor schema",
            ));
        }
        Ok(value)
    }
    async fn health(&mut self) -> Result<Value> {
        self.dispatch("driver.motion-canvas.doctor", json!({}))
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use semwright_recipes::Executor;

    #[test]
    fn catalog_response_fits_driver_protocol_frame_budget() {
        let capabilities = MotionDriver::catalog().unwrap();
        let digest = semwright_driver_sdk::capabilities_digest(&capabilities).unwrap();
        let response = semwright_driver_sdk::Response::Capabilities {
            id: "catalog-size".into(),
            capabilities,
            digest,
        };
        let bytes = serde_json::to_vec(&response).unwrap();
        assert!(
            bytes.len() <= semwright_types::MAX_FRAME,
            "Motion Canvas catalog is {} bytes but protocol budget is {}",
            bytes.len(),
            semwright_types::MAX_FRAME
        );
    }

    #[test]
    fn every_motion_capability_schema_fits_registry_budget() {
        for capability in MotionDriver::catalog().unwrap() {
            semwright_registry::bounds::schema_budget(&capability.descriptor.input_schema, true)
                .unwrap_or_else(|error| {
                    panic!(
                        "{} input schema exceeded Registry budget: {error:?}",
                        capability.descriptor.name
                    )
                });
            semwright_registry::bounds::schema_budget(&capability.descriptor.output_schema, true)
                .unwrap_or_else(|error| {
                    panic!(
                        "{} output schema exceeded Registry budget: {error:?}",
                        capability.descriptor.name
                    )
                });
        }
    }

    #[test]
    fn legacy_apply_schema_preserves_operation_discriminator_and_runtime_strictness() {
        let capability = MotionDriver::catalog()
            .unwrap()
            .into_iter()
            .find(|capability| capability.descriptor.name == "driver.motion-canvas.project.apply")
            .expect("project.apply capability");
        semwright_registry::bounds::schema_budget(&capability.descriptor.input_schema, true)
            .unwrap();
        let validator = jsonschema::validator_for(&capability.descriptor.input_schema).unwrap();

        let valid = json!({
            "expected_fingerprint": "a".repeat(64),
            "operations": [{"op":"settings_patch","patch":{"fps":60}}],
            "dry_run": true
        });
        assert!(validator.is_valid(&valid));
        assert!(serde_json::from_value::<ApplyArgs>(valid).is_ok());

        let unknown_tag = json!({
            "expected_fingerprint": "a".repeat(64),
            "operations": [{"op":"shell","command":"echo unsafe"}],
            "dry_run": true
        });
        assert!(!validator.is_valid(&unknown_tag));
        assert!(serde_json::from_value::<ApplyArgs>(unknown_tag).is_err());

        let malformed_known_tag = json!({
            "expected_fingerprint": "a".repeat(64),
            "operations": [{"op":"settings_patch","unknown":true}],
            "dry_run": true
        });
        assert!(
            validator.is_valid(&malformed_known_tag),
            "bounded descriptor intentionally validates the operation tag, not every legacy body"
        );
        assert!(
            serde_json::from_value::<ApplyArgs>(malformed_known_tag).is_err(),
            "runtime Operation decoding must remain strict"
        );
    }

    #[test]
    fn project_inspect_schema_is_registry_bounded_and_accepts_real_output_shape() {
        let capability = MotionDriver::catalog()
            .unwrap()
            .into_iter()
            .find(|capability| capability.descriptor.name == "driver.motion-canvas.project.inspect")
            .expect("project.inspect capability");
        semwright_registry::bounds::schema_budget(&capability.descriptor.input_schema, true)
            .unwrap();
        semwright_registry::bounds::schema_budget(&capability.descriptor.output_schema, true)
            .unwrap();

        let output = serde_json::to_value(SnapshotOutput {
            project: Project::empty("inspect-schema-fixture".into()),
            fingerprint: "a".repeat(64),
            refs: vec![],
            generated: vec![],
        })
        .unwrap();
        let validator = jsonschema::validator_for(&capability.descriptor.output_schema).unwrap();
        assert!(
            validator.is_valid(&output),
            "compact project.inspect schema rejected the driver's own validated output"
        );
    }

    /// Recover the catalog as it was before the motion library, rejecting any other shape.
    fn remove_motion_library_delta(catalog: &mut [Capability]) {
        let plan = catalog
            .iter_mut()
            .find(|cap| cap.descriptor.name == "driver.motion-canvas.composition.plan")
            .expect("composition plan");
        assert_eq!(plan.descriptor.version, "1.2");
        assert_eq!(plan.tags.pop().as_deref(), Some("film-motion-library-v1"));
        plan.descriptor.version = "1.1".into();
        let mut owners = Vec::new();
        for capability in catalog {
            for (direction, schema) in [
                ("input", &mut capability.descriptor.input_schema),
                ("output", &mut capability.descriptor.output_schema),
            ] {
                let mut changed = false;
                if let Some(kinds) = schema
                    .pointer_mut("/$defs/ValueKind/enum")
                    .and_then(Value::as_array_mut)
                {
                    let before = kinds.len();
                    kinds.retain(|kind| kind != "pixel_effect_list");
                    assert_eq!(kinds.len() + 1, before);
                    changed = true;
                }
                if let Some(properties) = schema
                    .pointer_mut("/$defs/Properties/properties")
                    .and_then(Value::as_object_mut)
                {
                    assert_eq!(
                        properties.remove("pixel_effects").expect("effect list")["items"],
                        json!({"$ref": "#/$defs/PixelEffect"})
                    );
                    changed = true;
                }
                if let Some(targets) = schema
                    .pointer_mut("/$defs/AnimatedProperty/oneOf")
                    .and_then(Value::as_array_mut)
                {
                    assert_eq!(
                        targets.pop().expect("effect target")["required"],
                        json!(["pixel_effect"])
                    );
                    changed = true;
                }
                if let Some(definitions) = schema.get_mut("$defs").and_then(Value::as_object_mut) {
                    for name in [
                        "PixelEffect",
                        "PixelEffectKind",
                        "PixelEffectTarget",
                        "PixelParameter",
                    ] {
                        changed |= definitions.remove(name).is_some();
                    }
                }
                if changed {
                    owners.push(format!("{}:{direction}", capability.descriptor.name));
                }
            }
        }
        owners.sort_unstable();
        assert_eq!(
            owners,
            [
                "driver.motion-canvas.animation.list:output",
                "driver.motion-canvas.node.inspect:output",
                "driver.motion-canvas.node.property.get:output",
                "driver.motion-canvas.semantic.describe:output",
                "driver.motion-canvas.semantic.types:output",
            ]
        );
    }

    #[test]
    fn capability_catalog_and_manifest_are_stable_goldens() {
        fn embedded_scalar<T: JsonSchema>() -> Value {
            let mut schema = MotionDriver::schema::<T>().unwrap();
            let object = schema.as_object_mut().expect("scalar schema object");
            object.remove("$schema");
            object.remove("title");
            schema
        }

        // Every golden in the chain is checked before failing, so one run reports all
        // digests that moved instead of only the first. The values reflect schemars 1.2.3,
        // which emits the serde tag first in internally tagged enums; the schemas are
        // otherwise unchanged from 1.2.2.
        let mut golden_mismatches = Vec::new();
        let mut check_golden = |label: &str, actual: String, expected: &str| {
            if actual != expected {
                golden_mismatches.push(format!("{label}: {actual} (expected {expected})"));
            }
        };
        let catalog = MotionDriver::catalog().unwrap();
        let composed_digest = semwright_driver_sdk::capabilities_digest(&catalog).unwrap();
        check_golden(
            "composed catalog",
            composed_digest.clone(),
            "8e8a48f60db1368c765a5eaba95e3f6e60bb29f0c68d4937cabaec8fdb1a6595",
        );
        let observed_doctor = catalog
            .iter()
            .find(|capability| capability.descriptor.name == "driver.motion-canvas.doctor")
            .expect("doctor capability");
        eprintln!(
            "MC_RUNTIME_CATALOG_G1 {}",
            json!({
                "schema_version": 1,
                "capability_count": catalog.len(),
                "composed_digest": &composed_digest,
                "doctor_input_schema": &observed_doctor.descriptor.input_schema,
                "doctor_output_schema": &observed_doctor.descriptor.output_schema,
            })
        );

        // Recover the exact prior catalog by removing only the five optional
        // Host diagnostics and their two definitions. No other schema or
        // permission change can inherit the previous catalog's golden.
        let mut observer_catalog = catalog.clone();
        // Remove only the reviewed motion library delta: its discovery tag, one property
        // kind, the optional pixel effect list and the effect animation target.
        remove_motion_library_delta(&mut observer_catalog);
        check_golden(
            "catalog changes beyond the reviewed motion library",
            semwright_driver_sdk::capabilities_digest(&observer_catalog).unwrap(),
            "727a625a9c0417b07185d097b2309fd5993e3f7bdeee2107bcf3f36a84792704",
        );
        // The only admitted capability catalog delta for Film v2 is the
        // composition.plan descriptor version and its explicit discovery tag.
        // Recover the exact reviewed predecessor before applying any of the
        // historical schema reversions below. All earlier goldens stay fixed.
        let plan_count = observer_catalog
            .iter()
            .filter(|cap| cap.descriptor.name == "driver.motion-canvas.composition.plan")
            .count();
        assert_eq!(plan_count, 1);
        let plan = observer_catalog
            .iter_mut()
            .find(|cap| cap.descriptor.name == "driver.motion-canvas.composition.plan")
            .unwrap();
        assert_eq!(plan.descriptor.version, "1.1");
        assert_eq!(plan.tags.pop().as_deref(), Some("film-v2-subject-blend-v1"));
        assert!(
            !plan
                .tags
                .iter()
                .any(|tag| tag == "film-v2-subject-blend-v1")
        );
        plan.descriptor.version = "1".into();
        check_golden(
            "catalog changes beyond the reviewed subject blend discovery delta",
            semwright_driver_sdk::capabilities_digest(&observer_catalog).unwrap(),
            "304b74b172ca52e25f2061850ba2509d5753f7564e397a238600468ebdac5b79",
        );
        let mut expected_failure = embedded_scalar::<crate::renderer::HostFailure>();
        let expected_definitions = expected_failure
            .as_object_mut()
            .unwrap()
            .remove("$defs")
            .expect("Host failure kind definition");
        assert_eq!(expected_definitions.as_object().unwrap().len(), 1);
        let expected_kind = expected_definitions["HostFailureKind"].clone();
        assert!(!expected_kind.is_null());
        let mut expected_field = embedded_scalar::<Option<crate::renderer::HostFailure>>();
        expected_field.as_object_mut().unwrap().remove("$defs");
        expected_field["description"] =
            json!("Separate from renderer-controlled errorClass strings and never reconstructed.");
        let mut terminal_owners = Vec::new();
        for capability in &mut observer_catalog {
            for (direction, schema) in [
                ("input", &mut capability.descriptor.input_schema),
                ("output", &mut capability.descriptor.output_schema),
            ] {
                if schema.pointer("/properties/host_failure").is_none() {
                    continue;
                }
                assert_eq!(direction, "output");
                assert_eq!(schema["title"], "JobView");
                assert!(
                    !schema
                        .get("required")
                        .and_then(Value::as_array)
                        .is_some_and(|required| required
                            .iter()
                            .any(|field| { field.as_str() == Some("host_failure") }))
                );
                assert_eq!(
                    schema["properties"]
                        .as_object_mut()
                        .unwrap()
                        .remove("host_failure"),
                    Some(expected_field.clone())
                );
                let definitions = schema["$defs"].as_object_mut().unwrap();
                assert_eq!(
                    definitions.remove("HostFailure"),
                    Some(expected_failure.clone())
                );
                assert_eq!(
                    definitions.remove("HostFailureKind"),
                    Some(expected_kind.clone())
                );
                terminal_owners.push(capability.descriptor.name.clone());
            }
        }
        terminal_owners.sort_unstable();
        assert_eq!(
            terminal_owners,
            [
                "driver.motion-canvas.render.cancel",
                "driver.motion-canvas.render.execute",
                "driver.motion-canvas.render.result",
                "driver.motion-canvas.render.start",
                "driver.motion-canvas.render.status",
            ]
        );
        check_golden(
            "catalog changes beyond the optional original Host failure metadata",
            semwright_driver_sdk::capabilities_digest(&observer_catalog).unwrap(),
            "0124c50dd468eca4532271c023bbd1093f8f0b77f665c782162b5f719f96770c",
        );

        // Recover the prior catalog by removing only the four optional frame
        // lists added for bounded native text-pixel observation. An unrelated
        // schema change must still fail the earlier digest and every old golden.
        let mut font_catalog = observer_catalog;
        let frame_schema = embedded_scalar::<Vec<u64>>();
        let mut profile_frame_schema = frame_schema.clone();
        profile_frame_schema["description"] = json!(concat!(
            "Selected native playback frames for bounded read-only glyph paint observation.\n",
            "Empty retains the legacy profile and has no serialized field."
        ));
        for (name, direction, model_pointer) in [
            (
                "driver.motion-canvas.render.plan",
                "input",
                "/$defs/RenderProfile",
            ),
            (
                "driver.motion-canvas.render.start",
                "input",
                "/$defs/RenderProfile",
            ),
            (
                "driver.motion-canvas.render.execute",
                "input",
                "/$defs/RenderProfile",
            ),
            ("driver.motion-canvas.render.plan", "output", ""),
        ] {
            assert_eq!(
                font_catalog
                    .iter()
                    .filter(|capability| capability.descriptor.name == name)
                    .count(),
                1
            );
            let capability = font_catalog
                .iter_mut()
                .find(|capability| capability.descriptor.name == name)
                .unwrap();
            let schema = if direction == "input" {
                &mut capability.descriptor.input_schema
            } else {
                &mut capability.descriptor.output_schema
            };
            let model = if model_pointer.is_empty() {
                schema
            } else {
                schema
                    .pointer_mut(model_pointer)
                    .expect("render profile schema")
            };
            assert!(
                !model
                    .get("required")
                    .and_then(Value::as_array)
                    .is_some_and(|required| required
                        .iter()
                        .any(|field| { field.as_str() == Some("text_pixel_observation_frames") }))
            );
            let properties = model
                .get_mut("properties")
                .and_then(Value::as_object_mut)
                .expect("render model properties");
            assert_eq!(
                properties.remove("text_pixel_observation_frames"),
                Some(if direction == "input" {
                    profile_frame_schema.clone()
                } else {
                    frame_schema.clone()
                })
            );
        }
        check_golden(
            "catalog changes beyond the optional native text-pixel frame lists",
            semwright_driver_sdk::capabilities_digest(&font_catalog).unwrap(),
            "8396eb1dfef21535e8afbc087f3414ea8fa8ee996bd4ba3375c0b379435ea034",
        );

        // Remove only the reviewed doctor extension, retaining the font catalog.
        assert_eq!(
            font_catalog
                .iter()
                .filter(|capability| {
                    capability.descriptor.name == "driver.motion-canvas.doctor"
                })
                .count(),
            1
        );
        let doctor = font_catalog
            .iter_mut()
            .find(|capability| capability.descriptor.name == "driver.motion-canvas.doctor")
            .unwrap();
        let legacy_input = MotionDriver::schema::<EmptyArgs>().unwrap();
        let mut expected_input = legacy_input.clone();
        assert_eq!(expected_input["title"], "EmptyArgs");
        expected_input["title"] = json!("DoctorArgs");
        expected_input["properties"] = json!({
            "probe_runtime": {"default": false, "type": "boolean"}
        });
        assert_eq!(doctor.descriptor.input_schema, expected_input);
        doctor.descriptor.input_schema = legacy_input;

        let output = doctor
            .descriptor
            .output_schema
            .as_object_mut()
            .expect("doctor output schema object");
        let properties = output
            .get_mut("properties")
            .and_then(Value::as_object_mut)
            .expect("doctor output properties");
        assert_eq!(properties.len(), 15);
        assert_eq!(
            properties.remove("runtime_probe"),
            Some(json!({"anyOf": [
                {"$ref": "#/$defs/RuntimeVersionProbe"},
                {"type": "null"}
            ]}))
        );
        let definitions = output.remove("$defs").expect("doctor probe definitions");
        let mut definitions = definitions.as_object().unwrap().clone();
        let mut definition_names = definitions.keys().cloned().collect::<Vec<_>>();
        definition_names.sort_unstable();
        assert_eq!(definition_names, ["ProbeState", "RuntimeVersionProbe"]);
        assert_eq!(
            definitions.remove("ProbeState"),
            Some(json!({
                "type": "string",
                "enum": ["observed", "package_not_found", "invalid_package", "scope_violation"]
            }))
        );
        let mut probe = definitions.remove("RuntimeVersionProbe").unwrap();
        probe
            .get_mut("required")
            .and_then(Value::as_array_mut)
            .expect("probe required fields")
            .sort_by(|left, right| left.as_str().cmp(&right.as_str()));
        assert_eq!(
            probe,
            json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "schema_version": embedded_scalar::<u32>(),
                    "operation": embedded_scalar::<String>(),
                    "requested": embedded_scalar::<bool>(),
                    "source": embedded_scalar::<String>(),
                    "state": {"$ref": "#/$defs/ProbeState"},
                    "expected_motion_canvas_version": embedded_scalar::<String>(),
                    "expected_node_version": embedded_scalar::<String>(),
                    "observed_node_version": embedded_scalar::<String>(),
                    "observed_core_version": embedded_scalar::<Option<String>>(),
                    "observed_two_d_version": embedded_scalar::<Option<String>>(),
                    "observed_vite_plugin_version": embedded_scalar::<Option<String>>(),
                    "compatible": embedded_scalar::<Option<bool>>(),
                    "reason_code": embedded_scalar::<String>(),
                    "render_performed": embedded_scalar::<bool>(),
                    "scene_mutation_performed": embedded_scalar::<bool>(),
                    "browser_probe_performed": embedded_scalar::<bool>()
                },
                "required": [
                    "browser_probe_performed", "expected_motion_canvas_version",
                    "expected_node_version", "observed_node_version", "operation",
                    "reason_code", "render_performed", "requested",
                    "scene_mutation_performed", "schema_version", "source", "state"
                ]
            })
        );
        assert!(definitions.is_empty());
        let digest = semwright_driver_sdk::capabilities_digest(&font_catalog).unwrap();

        // The reviewed font import extension changes only AssetKind::Font and
        // the optional expected_sha256 input. Recover the prior catalog through
        // exactly those schema deltas before accepting its new fixed golden.
        let mut legacy_catalog = font_catalog;
        let mut font_schema_owners = Vec::new();
        let mut digest_input_count = 0;
        for capability in &mut legacy_catalog {
            let name = capability.descriptor.name.clone();
            for (direction, schema) in [
                ("input", &mut capability.descriptor.input_schema),
                ("output", &mut capability.descriptor.output_schema),
            ] {
                if let Some(kinds) = schema.pointer_mut("/$defs/AssetKind/enum") {
                    assert_eq!(*kinds, json!(["image", "svg", "video", "audio", "font"]));
                    *kinds = json!(["image", "svg", "video", "audio"]);
                    font_schema_owners.push(format!("{name}:{direction}"));
                }
                if name == "driver.motion-canvas.asset.import" && direction == "input" {
                    let properties = schema
                        .get_mut("properties")
                        .and_then(Value::as_object_mut)
                        .expect("asset.import input properties");
                    assert_eq!(properties.len(), 8);
                    assert_eq!(
                        properties.remove("expected_sha256"),
                        Some(json!({"default":null,"type":["string","null"]}))
                    );
                    digest_input_count += 1;
                }
            }
        }
        font_schema_owners.sort_unstable();
        assert_eq!(
            font_schema_owners,
            [
                "driver.motion-canvas.asset.import:input",
                "driver.motion-canvas.asset.list:output",
                "driver.motion-canvas.project.create:input",
                "driver.motion-canvas.project.inspect:output",
                "driver.motion-canvas.project.island.create:input",
            ]
        );
        assert_eq!(digest_input_count, 1);
        check_golden(
            "catalog changes beyond the reviewed font import extension",
            semwright_driver_sdk::capabilities_digest(&legacy_catalog).unwrap(),
            "d6f68d2465cd2ccc878b235f4fe8ba9f74109e6ec9e3cd346102c02017064272",
        );
        check_golden(
            "font catalog",
            digest,
            "d9c572cdb417ef222b11dfd04bfc41cfc749b2463cccac3e51ab8543a445dbf2",
        );
        assert!(golden_mismatches.is_empty(), "{golden_mismatches:#?}");

        let manifest_bytes = include_bytes!("../driver.manifest.example.json");
        assert_eq!(
            crate::security::sha256(manifest_bytes),
            "cd9a6ea28c18ba27e19e04bcc429ec15d132f78a71d3acc51c92d66c179d0e2f"
        );
        let manifest: semwright_driver_sdk::Manifest =
            serde_json::from_slice(manifest_bytes).unwrap();
        #[cfg(not(windows))]
        manifest.validate().unwrap();
        // This is the Linux deployment example, not a Windows-native runtime.
        #[cfg(windows)]
        assert_eq!(
            manifest.validate().unwrap_err().code,
            ErrorCode::InvalidArgument
        );
    }

    struct RecipeCatalog {
        descriptors: BTreeMap<String, CommandDescriptor>,
    }

    #[async_trait::async_trait]
    impl semwright_recipes::Executor for RecipeCatalog {
        fn describe(&self, command: &str) -> semwright_types::Result<CommandDescriptor> {
            self.descriptors.get(command).cloned().ok_or_else(|| {
                Error::new(
                    ErrorCode::NotFound,
                    "Recipe references an unknown Motion Canvas capability",
                )
            })
        }

        async fn execute(
            &self,
            _request: semwright_types::ExecuteRequest,
            _cancellation: tokio_util::sync::CancellationToken,
        ) -> semwright_types::Result<Value> {
            Err(Error::new(
                ErrorCode::Unsupported,
                "Recipe golden executor validates only; it never executes",
            ))
        }
    }

    #[test]
    fn launch_film_recipe_validates_against_real_driver_catalog() {
        let recipe =
            semwright_recipes::parse(include_str!("../../../recipes/demo/launch-film.yaml"))
                .unwrap();
        let descriptors = MotionDriver::catalog()
            .unwrap()
            .into_iter()
            .map(|capability| (capability.descriptor.name.clone(), capability.descriptor))
            .collect::<BTreeMap<_, _>>();
        let executor = RecipeCatalog { descriptors };

        for step in &recipe.steps {
            let descriptor = executor.describe(&step.command).unwrap();
            let validator = jsonschema::validator_for(&descriptor.input_schema).unwrap();
            assert!(
                validator.is_valid(&step.args),
                "recipe step {} arguments do not match {}",
                step.id,
                step.command
            );
        }
        let plan = recipe.validate(&executor).unwrap();
        assert_eq!(plan["valid"], true);
        assert_eq!(plan["name"], "launch-film-source-check");
        assert_eq!(recipe.steps.len(), 3);
    }

    #[test]
    fn catalog_is_curated_and_descriptor_names_are_owned() {
        let catalog = MotionDriver::catalog().unwrap();
        assert_eq!(catalog.len(), 33);
        assert!(
            catalog
                .iter()
                .all(|c| c.descriptor.name.starts_with("driver.motion-canvas."))
        );
        assert!(
            catalog
                .iter()
                .all(|c| c.descriptor.backends == [SCOPE.to_string()])
        );
        assert!(
            catalog
                .iter()
                .all(|c| c.descriptor.requires == [SCOPE.to_string()])
        );
    }

    #[tokio::test]
    async fn inspect_is_read_only_and_returns_revision_bound_refs() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::write(
            root.join(crate::store::SEMANTIC_FILE),
            include_bytes!("../../../fixtures/motion-canvas/hello-text/semwright-motion.json"),
        )
        .unwrap();
        let mut driver = MotionDriver::for_project_root(&root).unwrap();
        let value = driver
            .dispatch("driver.motion-canvas.project.inspect", json!({}))
            .await
            .unwrap();
        assert_eq!(value["project"]["id"], "hello-text");
        assert!(
            value["refs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["id"] == "title")
        );
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
    }
}

#[cfg(test)]
mod driver_tests {
    use super::*;
    use crate::model::{Node, NodeKind, Properties, Scene};
    use semwright_driver_sdk::Driver;

    fn fixture() -> Project {
        let mut p = Project::empty("driver-fixture".into());
        p.generation = "0123456789abcdef0123456789abcdef".into();
        p.scenes.push(Scene {
            id: "main".into(),
            name: "Main".into(),
            duration_ms: 1000,
            nodes: vec![Node {
                id: "title".into(),
                name: "Title".into(),
                kind: NodeKind::Text,
                parent: None,
                properties: Properties {
                    text: Some("driver".into()),
                    ..Default::default()
                },
            }],
            animations: vec![],
            cues: vec![],
            transition: None,
        });
        p
    }
    fn png_asset() -> Vec<u8> {
        let mut bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&[0x23, 0x42, 0x61, 0xff]).unwrap();
        }
        bytes
    }
    async fn call(driver: &mut MotionDriver, name: &str, args: Value) -> Result<Value> {
        let cap = driver
            .capabilities()
            .await?
            .into_iter()
            .find(|c| c.descriptor.name == name)
            .ok_or_else(|| Error::new(ErrorCode::NotFound, "test capability missing"))?;
        let digest = descriptor_digest(&cap.descriptor)?;
        driver.execute(name, &digest, args).await
    }

    #[test]
    fn protocol_v7_host_managed_render_contract_is_explicit() {
        let temp = tempfile::tempdir().unwrap();
        let driver =
            MotionDriver::for_project_root(&std::fs::canonicalize(temp.path()).unwrap()).unwrap();
        let interfaces = Driver::interfaces(&driver);
        assert!(interfaces.cooperative_cancellation);
        assert!(interfaces.progress);
        assert!(interfaces.artifacts);
        assert!(!interfaces.dynamic_capabilities);
        assert!(!interfaces.events);
        assert!(!interfaces.native_refs);

        let capability = MotionDriver::catalog()
            .unwrap()
            .into_iter()
            .find(|capability| capability.descriptor.name == "driver.motion-canvas.render.execute")
            .unwrap();
        assert_eq!(capability.descriptor.timeout_ms, 300_000);
        assert!(
            capability
                .tags
                .iter()
                .any(|tag| tag == "artifact-out:image/png-sequence")
        );

        let manifest: semwright_driver_sdk::Manifest =
            serde_json::from_slice(include_bytes!("../driver.manifest.example.json")).unwrap();
        assert_eq!(manifest.protocol, 7);
        assert_eq!(manifest.request_timeout_ms, 300_000);
        assert!(manifest.interfaces.cooperative_cancellation);
        assert!(manifest.interfaces.progress);
        assert!(manifest.interfaces.artifacts);
        assert!(manifest.interfaces.host_tools);
        assert!(!manifest.interfaces.native_refs);
        assert_eq!(manifest.tools.len(), 1);
        assert_eq!(manifest.tools[0].name, "motion-node");
        assert_eq!(
            manifest.tools[0].mounts,
            ["project", "output", "runtime", "fontconfig"]
        );
        #[cfg(not(windows))]
        manifest.validate().unwrap();
        // This is the Linux deployment example, not a Windows-native runtime.
        #[cfg(windows)]
        assert_eq!(
            manifest.validate().unwrap_err().code,
            ErrorCode::InvalidArgument
        );
    }

    #[tokio::test]
    async fn catalog_is_strict_bounded_and_namespace_owned() {
        let temp = tempfile::tempdir().unwrap();
        let mut driver =
            MotionDriver::for_project_root(&std::fs::canonicalize(temp.path()).unwrap()).unwrap();
        let caps = driver.capabilities().await.unwrap();
        assert_eq!(caps.len(), 33);
        let mut names = std::collections::BTreeSet::new();
        for cap in caps {
            assert!(cap.descriptor.name.starts_with("driver.motion-canvas."));
            assert_eq!(cap.descriptor.backends, [SCOPE.to_string()]);
            assert!(names.insert(cap.descriptor.name));
        }
    }

    #[tokio::test]
    async fn doctor_reports_fail_closed_renderer_and_no_network() {
        let temp = tempfile::tempdir().unwrap();
        let mut driver =
            MotionDriver::for_project_root(&std::fs::canonicalize(temp.path()).unwrap()).unwrap();
        let out = call(&mut driver, "driver.motion-canvas.doctor", json!({}))
            .await
            .unwrap();
        assert_eq!(out["motion_canvas_version"], MOTION_CANVAS_VERSION);
        assert_eq!(out["node_version"], NODE_VERSION);
        assert!(out.get("runtime_probe").is_none());
        assert_eq!(out["network"], false);
        assert_eq!(out["render_available"], false);
        assert_eq!(
            out["capability_count"],
            MotionDriver::catalog().unwrap().len()
        );
    }

    #[tokio::test]
    async fn doctor_probe_requires_host_context_and_does_not_mint_observation() {
        let temp = tempfile::tempdir().unwrap();
        let mut driver =
            MotionDriver::for_project_root(&std::fs::canonicalize(temp.path()).unwrap()).unwrap();
        let error = call(
            &mut driver,
            "driver.motion-canvas.doctor",
            json!({"probe_runtime":true}),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, ErrorCode::ProtocolMismatch);
        assert!(!temp.path().join("evidence").exists());
    }

    #[tokio::test]
    async fn doctor_probe_opt_in_is_strict_and_false_preserves_metadata_only() {
        let temp = tempfile::tempdir().unwrap();
        let mut driver =
            MotionDriver::for_project_root(&std::fs::canonicalize(temp.path()).unwrap()).unwrap();
        for args in [
            json!({"probe_runtime":"true"}),
            json!({"probe_runtime":false,"path":"foreign"}),
        ] {
            assert!(
                call(&mut driver, "driver.motion-canvas.doctor", args)
                    .await
                    .is_err()
            );
        }
        let output = call(
            &mut driver,
            "driver.motion-canvas.doctor",
            json!({"probe_runtime":false}),
        )
        .await
        .unwrap();
        assert!(output.get("runtime_probe").is_none());
        assert_eq!(output["motion_canvas_version"], MOTION_CANVAS_VERSION);
    }

    #[tokio::test]
    async fn external_detection_never_enables_mutation() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        std::fs::create_dir(root.join("src")).unwrap();
        std::fs::write(root.join("src/project.ts"), b"").unwrap();
        std::fs::write(
            root.join("package.json"),
            serde_json::to_vec(&json!({"dependencies":{"@motion-canvas/core":"3.17.2"}})).unwrap(),
        )
        .unwrap();
        let mut driver = MotionDriver::for_project_root(&root).unwrap();
        let out = call(
            &mut driver,
            "driver.motion-canvas.project.detect",
            json!({}),
        )
        .await
        .unwrap();
        assert_eq!(out["mode"], "external");
        assert_eq!(out["project_entry"], true);
        assert_eq!(out["motion_canvas_version"], MOTION_CANVAS_VERSION);
        assert_eq!(out["exact_runtime_match"], true);
        assert_eq!(out["mutation_supported"], false);
    }

    #[tokio::test]
    async fn legacy_create_rejects_server_owned_authoring_binding() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let mut driver = MotionDriver::for_project_root(&root).unwrap();
        let film: semwright_motion_authoring::Film = semwright_semantic_composition::strict_decode(
            include_bytes!("../../../fixtures/composition/motion/technical.json"),
        )
        .unwrap();
        let (project, _) = crate::authoring::project(&film, None).unwrap();
        assert!(project.authoring.is_some());

        let error = call(
            &mut driver,
            "driver.motion-canvas.project.create",
            json!({"project":project,"dry_run":true}),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, ErrorCode::Conflict);
        assert!(!root.join(crate::store::SEMANTIC_FILE).exists());
    }

    #[tokio::test]
    async fn create_dry_run_is_pure_then_atomic_create_and_inspect() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let mut driver = MotionDriver::for_project_root(&root).unwrap();
        let p = fixture();
        let dry = call(
            &mut driver,
            "driver.motion-canvas.project.create",
            json!({"project":p,"dry_run":true}),
        )
        .await
        .unwrap();
        assert_eq!(dry["applied"], false);
        assert!(!root.join(crate::store::SEMANTIC_FILE).exists());
        let p = fixture();
        let created = call(
            &mut driver,
            "driver.motion-canvas.project.create",
            json!({"project":p,"dry_run":false}),
        )
        .await
        .unwrap();
        assert_eq!(created["applied"], true);
        let inspected = call(
            &mut driver,
            "driver.motion-canvas.project.inspect",
            json!({}),
        )
        .await
        .unwrap();
        assert_eq!(created["resulting_fingerprint"], inspected["fingerprint"]);
        assert_eq!(inspected["project"]["id"], "driver-fixture");
    }

    #[tokio::test]
    async fn apply_uses_exact_fingerprint_and_real_dry_run() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let mut driver = MotionDriver::for_project_root(&root).unwrap();
        call(
            &mut driver,
            "driver.motion-canvas.project.create",
            json!({"project":fixture(),"dry_run":false}),
        )
        .await
        .unwrap();
        let inspect = call(
            &mut driver,
            "driver.motion-canvas.project.inspect",
            json!({}),
        )
        .await
        .unwrap();
        let fp = inspect["fingerprint"].as_str().unwrap().to_string();
        let op = json!({"op":"settings_patch","patch":{"fps":60}});
        let dry = call(
            &mut driver,
            "driver.motion-canvas.project.apply",
            json!({"expected_fingerprint":fp,"operations":[op],"dry_run":true}),
        )
        .await
        .unwrap();
        assert_eq!(dry["applied"], false);
        assert_eq!(
            call(
                &mut driver,
                "driver.motion-canvas.project.inspect",
                json!({})
            )
            .await
            .unwrap()["project"]["settings"]["fps"],
            30
        );
        let stale = call(
            &mut driver,
            "driver.motion-canvas.project.apply",
            json!({"expected_fingerprint":"f".repeat(64),"operations":[],"dry_run":false}),
        )
        .await
        .unwrap_err();
        assert_eq!(stale.code, ErrorCode::StaleReference);
    }

    #[tokio::test]
    async fn asset_import_is_bounded_atomic_and_dry_run_is_pure() {
        let project_dir = tempfile::tempdir().unwrap();
        let media_dir = tempfile::tempdir().unwrap();
        let project_root = std::fs::canonicalize(project_dir.path()).unwrap();
        let media_root = std::fs::canonicalize(media_dir.path()).unwrap();
        let bytes = png_asset();
        std::fs::write(media_root.join("pixel.png"), &bytes).unwrap();
        std::fs::write(
            media_root.join("active.svg"),
            b"<svg><script>alert(1)</script></svg>",
        )
        .unwrap();
        let mut driver =
            MotionDriver::for_project_and_media_roots(&project_root, &media_root).unwrap();
        call(
            &mut driver,
            "driver.motion-canvas.project.create",
            json!({"project":fixture(),"dry_run":false}),
        )
        .await
        .unwrap();
        let inspected = call(
            &mut driver,
            "driver.motion-canvas.project.inspect",
            json!({}),
        )
        .await
        .unwrap();
        let fingerprint = inspected["fingerprint"].as_str().unwrap().to_owned();
        let dry = call(&mut driver, "driver.motion-canvas.asset.import", json!({
            "expected_fingerprint":fingerprint,"id":"pixel","kind":"image","source":"pixel.png","dry_run":true
        })).await.unwrap();
        assert_eq!(dry["applied"], false);
        assert!(!project_root.join("assets/pixel.png").exists());
        let saved = call(&mut driver, "driver.motion-canvas.asset.import", json!({
            "expected_fingerprint":fingerprint,"id":"pixel","kind":"image","source":"pixel.png","dry_run":false
        })).await.unwrap();
        assert_eq!(saved["applied"], true);
        assert_eq!(
            std::fs::read(project_root.join("assets/pixel.png")).unwrap(),
            bytes
        );
        let list = call(&mut driver, "driver.motion-canvas.asset.list", json!({}))
            .await
            .unwrap();
        assert_eq!(list["items"].as_array().unwrap().len(), 1);
        assert_eq!(list["items"][0]["sha256"], security::sha256(&png_asset()));
        let stale = call(&mut driver, "driver.motion-canvas.asset.import", json!({
            "expected_fingerprint":fingerprint,"id":"second","kind":"image","source":"pixel.png","dry_run":false
        })).await.unwrap_err();
        assert_eq!(stale.code, ErrorCode::StaleReference);
        let current = call(
            &mut driver,
            "driver.motion-canvas.project.inspect",
            json!({}),
        )
        .await
        .unwrap();
        let current_fp = current["fingerprint"].as_str().unwrap();
        let traversal = call(&mut driver, "driver.motion-canvas.asset.import", json!({
            "expected_fingerprint":current_fp,"id":"escape","kind":"image","source":"../pixel.png","dry_run":true
        })).await.unwrap_err();
        assert_eq!(traversal.code, ErrorCode::InvalidArgument);
        let active_svg = call(&mut driver, "driver.motion-canvas.asset.import", json!({
            "expected_fingerprint":current_fp,"id":"active","kind":"svg","source":"active.svg","dry_run":true
        })).await.unwrap_err();
        assert_eq!(active_svg.code, ErrorCode::InvalidArgument);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn asset_import_rejects_media_symlink_escape() {
        use std::os::unix::fs::symlink;
        let project_dir = tempfile::tempdir().unwrap();
        let media_dir = tempfile::tempdir().unwrap();
        let outside = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(outside.path(), png_asset()).unwrap();
        symlink(outside.path(), media_dir.path().join("outside.png")).unwrap();
        let project_root = std::fs::canonicalize(project_dir.path()).unwrap();
        let media_root = std::fs::canonicalize(media_dir.path()).unwrap();
        let mut driver =
            MotionDriver::for_project_and_media_roots(&project_root, &media_root).unwrap();
        call(
            &mut driver,
            "driver.motion-canvas.project.create",
            json!({"project":fixture(),"dry_run":false}),
        )
        .await
        .unwrap();
        let inspected = call(
            &mut driver,
            "driver.motion-canvas.project.inspect",
            json!({}),
        )
        .await
        .unwrap();
        let error = call(&mut driver, "driver.motion-canvas.asset.import", json!({
            "expected_fingerprint":inspected["fingerprint"],"id":"outside","kind":"image","source":"outside.png","dry_run":true
        })).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::PermissionDenied);
    }

    #[tokio::test]
    async fn semantic_introspection_and_property_mutation_are_revision_bound() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        std::fs::write(
            root.join(crate::store::SEMANTIC_FILE),
            include_bytes!(
                "../../../fixtures/motion-canvas/semantic-complete/semwright-motion.json"
            ),
        )
        .unwrap();
        let mut driver = MotionDriver::for_project_root(&root).unwrap();

        let types = call(
            &mut driver,
            "driver.motion-canvas.semantic.types",
            json!({}),
        )
        .await
        .unwrap();
        assert_eq!(types["motion_canvas_version"], MOTION_CANVAS_VERSION);
        assert_eq!(types["managed_type_count"], 20);
        assert!(
            types["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["kind"] == "polygon" && item["upstream_class"] == "Polygon")
        );

        let described = call(
            &mut driver,
            "driver.motion-canvas.semantic.describe",
            json!({"kind":"polygon"}),
        )
        .await
        .unwrap();
        assert!(
            described["properties"]
                .as_array()
                .unwrap()
                .iter()
                .any(|property| property["semantic_name"] == "sides"
                    && property["upstream_name"] == "sides")
        );

        let listed = call(&mut driver, "driver.motion-canvas.node.list", json!({}))
            .await
            .unwrap();
        let polygon = listed["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == "polygon")
            .unwrap();
        let old_ref = polygon["reference"].as_str().unwrap().to_owned();
        let fingerprint = listed["fingerprint"].as_str().unwrap().to_owned();

        let inspected = call(
            &mut driver,
            "driver.motion-canvas.node.inspect",
            json!({"node_ref":old_ref}),
        )
        .await
        .unwrap();
        assert_eq!(inspected["node"]["kind"], "polygon");
        assert_eq!(inspected["semantic_type"]["upstream_class"], "Polygon");

        let before = call(
            &mut driver,
            "driver.motion-canvas.node.property.get",
            json!({"node_ref":old_ref,"property":"sides"}),
        )
        .await
        .unwrap();
        assert_eq!(before["value"], 6.0);
        assert_eq!(before["descriptor"]["storage"], "semantic");

        let dry = call(
            &mut driver,
            "driver.motion-canvas.node.property.set",
            json!({
                "expected_fingerprint":fingerprint,
                "node_ref":old_ref,
                "property":"sides",
                "edit":{"mode":"set","value":8.0},
                "dry_run":true
            }),
        )
        .await
        .unwrap();
        assert_eq!(dry["applied"], false);

        let applied = call(
            &mut driver,
            "driver.motion-canvas.node.property.set",
            json!({
                "expected_fingerprint":fingerprint,
                "node_ref":old_ref,
                "property":"sides",
                "edit":{"mode":"set","value":8.0},
                "dry_run":false
            }),
        )
        .await
        .unwrap();
        assert_eq!(applied["applied"], true);
        assert_eq!(applied["revision"], 2);

        let stale = call(
            &mut driver,
            "driver.motion-canvas.node.property.get",
            json!({"node_ref":old_ref,"property":"sides"}),
        )
        .await
        .unwrap_err();
        assert_eq!(stale.code, ErrorCode::StaleReference);

        let refreshed = call(&mut driver, "driver.motion-canvas.node.list", json!({}))
            .await
            .unwrap();
        let new_ref = refreshed["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == "polygon")
            .unwrap()["reference"]
            .as_str()
            .unwrap()
            .to_owned();
        let after = call(
            &mut driver,
            "driver.motion-canvas.node.property.get",
            json!({"node_ref":new_ref,"property":"sides"}),
        )
        .await
        .unwrap();
        assert_eq!(after["value"], 8.0);

        let invalid = call(
            &mut driver,
            "driver.motion-canvas.node.property.set",
            json!({
                "expected_fingerprint":refreshed["fingerprint"],
                "node_ref":new_ref,
                "property":"smooth_corners",
                "edit":{"mode":"set","value":true},
                "dry_run":true
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(invalid.code, ErrorCode::InvalidArgument);
    }

    fn write_external_project(root: &Path, version: &str, source: &[u8]) {
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/project.ts"), source).unwrap();
        std::fs::write(
            root.join("package.json"),
            serde_json::to_vec_pretty(&json!({
                "dependencies": {"@motion-canvas/core": version}
            }))
            .unwrap(),
        )
        .unwrap();
    }

    #[tokio::test]
    async fn managed_island_preserves_external_typescript_and_refreshes_owned_bridge() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let human_source = b"import {makeProject} from '@motion-canvas/core';\nexport default makeProject({scenes: []});\n";
        write_external_project(&root, "3.17.1", human_source);
        let mut driver = MotionDriver::for_project_root(&root).unwrap();

        let mismatch = call(
            &mut driver,
            "driver.motion-canvas.project.island.create",
            json!({"project":fixture(),"dry_run":true}),
        )
        .await
        .unwrap_err();
        assert_eq!(mismatch.code, ErrorCode::Conflict);
        assert!(!root.join(".semwright").exists());
        assert_eq!(
            std::fs::read(root.join("src/project.ts")).unwrap(),
            human_source
        );

        write_external_project(&root, MOTION_CANVAS_VERSION, human_source);
        let dry = call(
            &mut driver,
            "driver.motion-canvas.project.island.create",
            json!({"project":fixture(),"dry_run":true}),
        )
        .await
        .unwrap();
        assert_eq!(dry["applied"], false);
        assert_eq!(dry["managed_root"], crate::store::ISLAND_DIR);
        assert!(!root.join(".semwright").exists());

        let created = call(
            &mut driver,
            "driver.motion-canvas.project.island.create",
            json!({"project":fixture(),"dry_run":false}),
        )
        .await
        .unwrap();
        assert_eq!(created["applied"], true);
        let island = root.join(crate::store::ISLAND_DIR);
        assert!(island.join(crate::store::SEMANTIC_FILE).is_file());
        let bridge_path = island.join(crate::store::ISLAND_BRIDGE);
        let bridge_before = std::fs::read_to_string(&bridge_path).unwrap();
        assert!(bridge_before.contains("export {default as scene0}"));
        assert!(bridge_before.contains("semwrightMotionFingerprint"));
        assert_eq!(
            std::fs::read(root.join("src/project.ts")).unwrap(),
            human_source
        );

        let detected = call(
            &mut driver,
            "driver.motion-canvas.project.detect",
            json!({}),
        )
        .await
        .unwrap();
        assert_eq!(detected["mode"], "managed_island");
        assert_eq!(detected["mutation_supported"], true);
        assert_eq!(detected["managed_root"], crate::store::ISLAND_DIR);

        let listed = call(&mut driver, "driver.motion-canvas.node.list", json!({}))
            .await
            .unwrap();
        let title = listed["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == "title")
            .unwrap()["reference"]
            .as_str()
            .unwrap()
            .to_owned();
        let changed = call(
            &mut driver,
            "driver.motion-canvas.node.property.set",
            json!({
                "expected_fingerprint": listed["fingerprint"],
                "node_ref": title,
                "property": "opacity",
                "edit": {"mode":"set","value":0.5},
                "dry_run": false
            }),
        )
        .await
        .unwrap();
        assert_eq!(changed["applied"], true);
        let bridge_after = std::fs::read_to_string(&bridge_path).unwrap();
        assert_ne!(bridge_before, bridge_after);
        assert!(bridge_after.contains(changed["resulting_fingerprint"].as_str().unwrap()));
        assert_eq!(
            std::fs::read(root.join("src/project.ts")).unwrap(),
            human_source
        );

        let takeover = call(
            &mut driver,
            "driver.motion-canvas.project.create",
            json!({"project":fixture(),"dry_run":true}),
        )
        .await
        .unwrap_err();
        assert_eq!(takeover.code, ErrorCode::Conflict);

        write_external_project(&root, "3.18.0", human_source);
        let detected = call(
            &mut driver,
            "driver.motion-canvas.project.detect",
            json!({}),
        )
        .await
        .unwrap();
        assert_eq!(detected["mode"], "managed_island");
        assert_eq!(detected["mutation_supported"], false);

        let inspect = call(
            &mut driver,
            "driver.motion-canvas.project.inspect",
            json!({}),
        )
        .await
        .unwrap();
        let fingerprint = inspect["fingerprint"].as_str().unwrap().to_owned();
        let blocked = call(
            &mut driver,
            "driver.motion-canvas.project.apply",
            json!({"expected_fingerprint":fingerprint,"operations":[],"dry_run":true}),
        )
        .await
        .unwrap_err();
        assert_eq!(blocked.code, ErrorCode::Conflict);

        let blocked_render = call(
            &mut driver,
            "driver.motion-canvas.render.start",
            json!({
                "expected_fingerprint": inspect["fingerprint"],
                "profile": {
                    "first_frame": 0,
                    "end_frame_exclusive": 1,
                    "scale": "full",
                    "transparent": false,
                    "timeout_ms": 1000
                }
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(blocked_render.code, ErrorCode::Conflict);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn managed_island_rejects_symlinked_control_directory() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        write_external_project(
            &root,
            MOTION_CANVAS_VERSION,
            b"export default {human: true};\n",
        );
        symlink(outside.path(), root.join(".semwright")).unwrap();
        let mut driver = MotionDriver::for_project_root(&root).unwrap();
        let error = call(
            &mut driver,
            "driver.motion-canvas.project.island.create",
            json!({"project":fixture(),"dry_run":false}),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, ErrorCode::PermissionDenied);
        assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn schema_and_descriptor_digest_fail_closed() {
        let temp = tempfile::tempdir().unwrap();
        let mut driver =
            MotionDriver::for_project_root(&std::fs::canonicalize(temp.path()).unwrap()).unwrap();
        let cap = driver
            .capabilities()
            .await
            .unwrap()
            .into_iter()
            .find(|c| c.descriptor.name.ends_with(".doctor"))
            .unwrap();
        let err = driver
            .execute(&cap.descriptor.name, &"0".repeat(64), json!({}))
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::StaleReference);
        let digest = descriptor_digest(&cap.descriptor).unwrap();
        let err = driver
            .execute(&cap.descriptor.name, &digest, json!({"shell":"echo nope"}))
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidArgument);
    }
    #[tokio::test]
    async fn managed_font_import_checks_expected_digest_before_any_install() {
        let project_dir = tempfile::tempdir().unwrap();
        let media_dir = tempfile::tempdir().unwrap();
        let project_root = std::fs::canonicalize(project_dir.path()).unwrap();
        let media_root = std::fs::canonicalize(media_dir.path()).unwrap();
        let bytes = include_bytes!("../tests/fixtures/managed-font-source.ttf");
        std::fs::write(media_root.join("brand.ttf"), bytes).unwrap();
        let mut driver =
            MotionDriver::for_project_and_media_roots(&project_root, &media_root).unwrap();
        call(
            &mut driver,
            "driver.motion-canvas.project.create",
            json!({"project":fixture(),"dry_run":false}),
        )
        .await
        .unwrap();
        let before = call(
            &mut driver,
            "driver.motion-canvas.project.inspect",
            json!({}),
        )
        .await
        .unwrap();
        let fingerprint = before["fingerprint"].as_str().unwrap().to_owned();
        let wrong = call(
            &mut driver,
            "driver.motion-canvas.asset.import",
            json!({
                "expected_fingerprint":fingerprint,"id":"brand","kind":"font","source":"brand.ttf",
                "expected_sha256":"b".repeat(64),"dry_run":false,
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(wrong.code, ErrorCode::StaleReference);
        assert!(!project_root.join("assets/brand.ttf").exists());
        let after = call(
            &mut driver,
            "driver.motion-canvas.project.inspect",
            json!({}),
        )
        .await
        .unwrap();
        assert_eq!(after["fingerprint"], before["fingerprint"]);
        let dry = call(
            &mut driver,
            "driver.motion-canvas.asset.import",
            json!({
                "expected_fingerprint":fingerprint,"id":"brand","kind":"font","source":"brand.ttf",
                "expected_sha256":security::sha256(bytes),"license":"Apache-2.0","dry_run":true,
            }),
        )
        .await
        .unwrap();
        assert_eq!(dry["applied"], false);
        assert!(!project_root.join("assets/brand.ttf").exists());
        let applied = call(
            &mut driver,
            "driver.motion-canvas.asset.import",
            json!({
                "expected_fingerprint":fingerprint,"id":"brand","kind":"font","source":"brand.ttf",
                "expected_sha256":security::sha256(bytes),"license":"Apache-2.0","dry_run":false,
            }),
        )
        .await
        .unwrap();
        assert_eq!(applied["applied"], true);
        assert_eq!(
            std::fs::read(project_root.join("assets/brand.ttf")).unwrap(),
            bytes
        );
        let observed = call(&mut driver, "driver.motion-canvas.asset.list", json!({}))
            .await
            .unwrap();
        assert_eq!(observed["items"][0]["kind"], "font");
        assert_eq!(observed["items"][0]["sha256"], security::sha256(bytes));
    }

    #[test]
    fn managed_font_import_never_accepts_mislabeled_or_wrapped_bytes() {
        assert!(
            imported_asset(
                "bad",
                AssetKind::Font,
                "font.ttf",
                b"not-a-font",
                None,
                None
            )
            .is_err()
        );
        assert!(
            imported_asset(
                "bad",
                AssetKind::Font,
                "font.woff2",
                include_bytes!("../tests/fixtures/managed-font-source.ttf"),
                None,
                None
            )
            .is_err()
        );
        assert!(
            imported_asset(
                "bad",
                AssetKind::Image,
                "font.ttf",
                include_bytes!("../tests/fixtures/managed-font-source.ttf"),
                None,
                None
            )
            .is_err()
        );
    }
}
