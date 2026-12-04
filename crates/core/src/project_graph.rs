//! Project Graph routes reuse the Broker's authenticated context and policy decision.
//! There is no client receipt admission route and no alternate execution scheduler.
//! Durable owner identity is supplied once by the trusted host from the OS user principal;
//! request sessions remain ephemeral and are never persisted as ownership.
mod native_source;

use super::*;
use g::composition::{self as c, Digest, Owner, PrincipalBinding};
use semwright_platform_api::filesystem::ScopedFilesystem;
use semwright_project_graph as g;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};
const MAX_OPEN_PROJECTS: usize = 8;
const MAX_STORED_PROJECTS: usize = 32;
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectBoundary {
    version: u32,
    root: String,
    root_binding: Digest,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NativeProvenanceSelection {
    provider: String,
    resource: String,
    stable_id: String,
    #[serde(default)]
    dependency_causes: bool,
}

pub(super) struct ProjectGraphs {
    home: PathBuf,
    principal: PrincipalBinding,
    stores: BTreeMap<g::ProjectId, g::GraphStore>,
    cursors: g::QueryCursors,
}
fn graph_error(error: g::GraphError) -> Error {
    let (code, message) = match error {
        g::GraphError::Denied => (ErrorCode::PolicyDenied, "Project access denied"),
        g::GraphError::Conflict => (
            ErrorCode::Conflict,
            "Project snapshot or resource binding changed; reconcile explicitly",
        ),
        g::GraphError::Limit(_) => (
            ErrorCode::ResourceExhausted,
            "Project graph operation exceeded its declared budget",
        ),
        g::GraphError::Cancelled => (ErrorCode::Cancelled, "Project operation cancelled"),
        g::GraphError::Invalid(_) | g::GraphError::Contract(_) => (
            ErrorCode::InvalidArgument,
            "Project identity, query or evidence validation failed",
        ),
        _ => (
            ErrorCode::BackendFailed,
            "Private project storage failed; original evidence preserved",
        ),
    };
    Error::new(code, message)
}
fn decode<T: serde::de::DeserializeOwned>(value: &Value) -> Result<T> {
    c::strict_decode(
        &c::canonical_bytes(value).map_err(|_| Error::invalid("Project request budget"))?,
    )
    .map_err(|_| Error::invalid("Invalid project request"))
}
fn project_id(args: &Value) -> Result<g::ProjectId> {
    g::ProjectId::parse(arg_str(args, "project")?.into()).map_err(graph_error)
}
fn asset_id(args: &Value) -> Result<g::LogicalAssetId> {
    g::LogicalAssetId::parse(arg_str(args, "asset")?.into()).map_err(graph_error)
}
fn root_binding(root: &semwright_policy::FilesystemGrant) -> Result<Digest> {
    let resolved = std::fs::canonicalize(&root.path)
        .map_err(|_| Error::unavailable("Configured project root cannot be resolved"))?;
    let metadata = std::fs::symlink_metadata(&resolved)?;
    if !metadata.is_dir() {
        return Err(Error::invalid(
            "Configured project root must resolve to a directory",
        ));
    }
    c::canonical_digest(&(&root.name, &resolved))
        .map_err(|_| Error::invalid("Configured project root cannot be fingerprinted"))
}
struct Cancel(CancellationToken);
impl g::CancellationCheck for Cancel {
    fn cancelled(&self) -> bool {
        self.0.is_cancelled()
    }
}

/// Immutable host-side view of trusted production -> preparation relationships.
/// It is data-only and grants no execution authority.
#[derive(Clone, Default)]
pub struct RebuildCatalogSnapshot {
    bindings: BTreeMap<String, g::RebuildBinding>,
}
impl g::RebuildCatalog for RebuildCatalogSnapshot {
    fn lookup(&self, production: &g::OperationIdentity) -> g::Result<Option<g::RebuildBinding>> {
        Ok(self.bindings.get(&production.capability).cloned())
    }
}
fn rebuild_binding(
    catalog: &ProviderCatalog,
    relation: &semwright_registry::PreparationRelation,
) -> Result<Option<g::RebuildBinding>> {
    catalog.preparation_relation(&relation.production)?;
    let production = catalog.metadata(&relation.production)?;
    if production.provider != relation.provider {
        return Err(Error::new(
            ErrorCode::Conflict,
            "Trusted rebuild provider relationship changed",
        ));
    }
    let Some(lease) = catalog.providers.values().find(|lease| {
        lease.identity.id == relation.provider
            && lease.identity.version == production.source_version
            && lease.active()
    }) else {
        return Ok(None);
    };
    let runtime = c::Digest::of_bytes(
        format!(
            "semwright-provider-runtime-v1\0{}\0{}\0{}\0{}",
            lease.identity.id, lease.identity.version, lease.generation, lease.connection
        )
        .as_bytes(),
    );
    Ok(Some(g::RebuildBinding {
        capability: relation.production.clone(),
        descriptor: c::Digest::parse(relation.production_descriptor_sha256.clone())
            .map_err(|_| Error::new(ErrorCode::Internal, "Invalid production descriptor digest"))?,
        runtime,
        prepare_capability: relation.preparation.clone(),
        prepare_descriptor: c::Digest::parse(relation.preparation_descriptor_sha256.clone())
            .map_err(|_| {
                Error::new(ErrorCode::Internal, "Invalid preparation descriptor digest")
            })?,
    }))
}
impl ProjectGraphs {
    fn new(home: &Path, principal: String) -> Result<Self> {
        if !home.is_absolute() || principal.is_empty() || principal.len() > 256 {
            return Err(Error::invalid(
                "Canonical private project state and authenticated principal required",
            ));
        }
        semwright_platform_services::private_data_directory(home)?;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if std::fs::canonicalize(home)? != home {
            return Err(Error::invalid(
                "Canonical private project state path required",
            ));
        }
        Ok(Self {
            home: home.into(),
            principal: PrincipalBinding::Named(principal),
            stores: BTreeMap::new(),
            cursors: g::QueryCursors::default(),
        })
    }
    pub(super) fn revoke_session(&mut self, session: &str) {
        self.cursors.revoke_session(session);
    }
    fn evict_one(&mut self) {
        if self.stores.len() >= MAX_OPEN_PROJECTS
            && let Some(id) = self.stores.keys().next().cloned()
        {
            self.stores.remove(&id);
        }
    }
    fn create(
        &mut self,
        root: &semwright_policy::FilesystemGrant,
        context: &Context,
    ) -> Result<g::ProjectId> {
        context.check_cancelled()?;
        let mut count = 0;
        for entry in std::fs::read_dir(&self.home)? {
            let entry = entry?;
            if g::ProjectId::parse(entry.file_name().to_string_lossy().into_owned()).is_ok() {
                count += 1;
            }
            if count >= MAX_STORED_PROJECTS {
                return Err(Error::new(
                    ErrorCode::ResourceExhausted,
                    "Private project count limit reached",
                ));
            }
        }
        let boundary = ProjectBoundary {
            version: 1,
            root: root.name.clone(),
            root_binding: root_binding(root)?,
        };
        let id = g::ProjectId::new();
        let directory = self.home.join(id.as_str());
        semwright_platform_services::private_data_directory(&directory)?;
        let private =
            semwright_platform_services::filesystem().open_root(&directory, true, true)?;
        private.write_atomic(
            Path::new("scope.json"),
            &c::canonical_bytes(&boundary).map_err(|_| Error::invalid("Project scope encoding"))?,
        )?;
        let store = g::GraphStore::open(&directory, id.clone(), self.principal.clone(), false)
            .map_err(graph_error)?;
        self.evict_one();
        self.stores.insert(id.clone(), store);
        Ok(id)
    }
    fn open_existing(
        &mut self,
        id: &g::ProjectId,
        root: &semwright_policy::FilesystemGrant,
    ) -> Result<()> {
        let directory = self.home.join(id.as_str());
        let private = semwright_platform_services::filesystem()
            .open_root(&directory, true, false)
            .map_err(|_| Error::new(ErrorCode::PolicyDenied, "Project access denied"))?;
        let bytes = private
            .read(Path::new("scope.json"), 4096)
            .map_err(|_| Error::new(ErrorCode::PolicyDenied, "Project access denied"))?;
        let boundary: ProjectBoundary = c::strict_decode(&bytes)
            .map_err(|_| Error::new(ErrorCode::PolicyDenied, "Project access denied"))?;
        if boundary.version != 1
            || boundary.root != root.name
            || boundary.root_binding != root_binding(root)?
        {
            return Err(Error::new(ErrorCode::PolicyDenied, "Project access denied"));
        }
        if !self.stores.contains_key(id) {
            if !directory.join("project.sqlite3").try_exists()? {
                return Err(Error::new(
                    ErrorCode::Conflict,
                    "Incomplete private project creation; evidence preserved",
                ));
            }
            let store = g::GraphStore::open(&directory, id.clone(), self.principal.clone(), false)
                .map_err(graph_error)?;
            self.evict_one();
            self.stores.insert(id.clone(), store);
        }
        Ok(())
    }
    /// Reuse the same private Graph owner/root boundary for an explicit native
    /// resource association supplied by trusted PolicyConfig. The native ID is
    /// never parsed as a Graph ID and file_scope does not infer native membership.
    pub(super) fn authorize_native_read(
        &mut self,
        policy: &Policy,
        context: &Context,
        mapping: &semwright_policy::NativeResourceReadPolicy,
    ) -> Result<()> {
        context.check_cancelled()?;
        let root = policy
            .config()
            .filesystem
            .iter()
            .find(|root| root.name == mapping.root && root.read)
            .ok_or_else(|| Error::new(ErrorCode::PolicyDenied, "Native resource access denied"))?;
        let id = g::ProjectId::parse(mapping.project.clone()).map_err(graph_error)?;
        self.open_existing(&id, root)?;
        let access = g::ProjectAccess::authorized(
            Owner {
                session: context.session.clone(),
                principal: self.principal.clone(),
            },
            id.clone(),
            None,
            false,
            Digest::parse(policy.grant_fingerprint())
                .map_err(|_| Error::invalid("Grant fingerprint"))?,
        )
        .map_err(graph_error)?;
        self.stores
            .get(&id)
            .ok_or_else(|| Error::new(ErrorCode::PolicyDenied, "Native resource access denied"))?
            .graph()
            .map_err(graph_error)?
            .file_scope(&access, &root.name)
            .map_err(graph_error)?;
        context.check_cancelled()
    }

    fn execute(
        &mut self,
        policy: &Policy,
        context: &Context,
        command: &str,
        args: &Value,
    ) -> Result<Value> {
        context.check_cancelled()?;
        let root_name = arg_str(args, "root")?;
        let root = policy
            .config()
            .filesystem
            .iter()
            .find(|r| r.name == root_name && r.read)
            .ok_or_else(|| Error::new(ErrorCode::PolicyDenied, "Project root is not granted"))?;
        if command == "project.create" {
            let id = self.create(root, context)?;
            return Ok(
                json!({"project":id,"graph_schema":1,"result":{"created":true,"snapshot":0}}),
            );
        }
        let native_selection = if command == "project.asset.provenance" {
            args.get("native")
                .map(decode::<NativeProvenanceSelection>)
                .transpose()?
        } else {
            None
        };
        let id = if let Some(selection) = &native_selection {
            if args.get("project").is_some() || args.get("asset").is_some() {
                return Err(Error::invalid(
                    "Choose one Project Graph provenance selector",
                ));
            }
            let mapping = policy
                .native_read_mapping(&selection.provider, &selection.resource)
                .filter(|mapping| {
                    mapping.root == root_name
                        && !policy
                            .config()
                            .deny
                            .contains(semwright_types::NATIVE_RESOURCE_READ_REQUIREMENT)
                })
                .ok_or_else(|| Error::new(ErrorCode::PolicyDenied, "Project access denied"))?;
            g::ProjectId::parse(mapping.project.clone()).map_err(graph_error)?
        } else {
            project_id(args)?
        };
        self.open_existing(&id, root)?;
        let owner = Owner {
            session: context.session.clone(),
            principal: self.principal.clone(),
        };
        let write = !matches!(
            command,
            "project.query"
                | "project.asset.inspect"
                | "project.asset.provenance"
                | "project.gc.preview"
                | "project.revisions"
                | "project.impact"
                | "project.manifest.export"
        );
        let full = g::ProjectAccess::authorized(
            owner.clone(),
            id.clone(),
            None,
            write,
            Digest::parse(policy.grant_fingerprint())
                .map_err(|_| Error::invalid("Grant fingerprint"))?,
        )
        .map_err(graph_error)?;
        let store = self
            .stores
            .get_mut(&id)
            .ok_or_else(|| Error::new(ErrorCode::Internal, "Project store unavailable"))?;
        let graph = store.graph().map_err(graph_error)?;
        let scoped = if command == "project.asset.provenance" {
            // Read-only owner mappings are explicit; a native locator never
            // inherits visibility from a file path or an identically named ID.
            let config = policy.config();
            let native_resources = config
                .native_resource_reads
                .iter()
                .filter(|_| {
                    !config
                        .deny
                        .contains(semwright_types::NATIVE_RESOURCE_READ_REQUIREMENT)
                })
                .flat_map(|provider| {
                    provider.resources.iter().filter_map(|mapping| {
                        (mapping.root == root_name && mapping.project == id.as_str()).then(|| {
                            c::ResourceKey {
                                provider: provider.provider.clone(),
                                resource: mapping.resource.clone(),
                            }
                        })
                    })
                })
                .collect();
            graph.provenance_scope(&full, root_name, &native_resources)
        } else {
            graph.file_scope(&full, root_name)
        }
        .map_err(graph_error)?;
        let result = match command {
            "project.asset.register" => {
                let asset = g::Asset {
                    id: g::LogicalAssetId::new(),
                    label: arg_str(args, "label")?.into(),
                    resource_type: arg_str(args, "resource_type")?.into(),
                    locator: Some(g::DurableLocator::ScopedFile {
                        root: root_name.into(),
                        relative_path: arg_str(args, "path")?.into(),
                    }),
                };
                let view = store
                    .transact(&full, |graph| {
                        graph.register(&full, asset.clone())?;
                        reconcile(
                            graph,
                            &full,
                            context,
                            &owner,
                            root,
                            &asset.id,
                            byte_limit(args),
                            true,
                        )?;
                        graph.inspect(&full, &asset.id)
                    })
                    .map_err(graph_error)?;
                serde_json::to_value(view)?
            }
            "project.asset.inspect" => serde_json::to_value(
                store
                    .graph()
                    .map_err(graph_error)?
                    .inspect(&scoped, &asset_id(args)?)
                    .map_err(graph_error)?,
            )?,
            "project.asset.provenance" => {
                let graph = store.graph().map_err(graph_error)?;
                let native = native_selection.is_some();
                let with_causes = native_selection
                    .as_ref()
                    .is_some_and(|selection| selection.dependency_causes);
                let asset = match native_selection {
                    Some(selection) => graph
                        .native_provenance_asset(
                            &scoped,
                            &c::ResourceKey {
                                provider: selection.provider,
                                resource: selection.resource,
                            },
                            &selection.stable_id,
                        )
                        .map_err(graph_error)?,
                    None => asset_id(args)?,
                };
                let provenance = graph
                    .provenance(
                        &scoped,
                        &asset,
                        args["limit"].as_u64().unwrap_or(64) as usize,
                    )
                    .map_err(graph_error)?;
                if native {
                    let inputs = provenance
                        .producer
                        .iter()
                        .flat_map(|producer| &producer.inputs)
                        .map(|pin| {
                            let source = graph.inspect(&scoped, &pin.asset).map_err(graph_error)?;
                            Ok(json!({
                                "asset": pin.asset,
                                "label": source.asset.label,
                                "used_revision": pin.revision,
                                "observed_revision": source.latest_revision,
                                "requires_reconcile": source.knowledge.requires_reconcile
                            }))
                        })
                        .collect::<Result<Vec<_>>>()?;
                    let observed = graph
                        .native_observed_state(&scoped, &asset)
                        .map_err(graph_error)?;
                    let revision = observed.and_then(|(_, revision, _)| match revision {
                        c::Revision::Counter(revision) => Some(revision.to_string()),
                        _ => None,
                    });
                    // The mount maps the source into the owner's Graph. Only
                    // a produced master with an observed byte fingerprint can
                    // identify the output independently of the selected UUID.
                    let master_digest = if provenance.producer.is_some()
                        && matches!(
                            &provenance.asset.asset.locator,
                            Some(g::DurableLocator::Native { resolver, resolver_version: 1, .. })
                                if resolver == "motionwright-saved-master"
                        ) {
                        observed.and_then(|(_, _, fingerprint)| fingerprint.bytes.as_ref())
                    } else {
                        None
                    };
                    let mut response = json!({
                        "schema": "semwright.native-graph-provenance/1",
                        "subject_generation": observed.map(|(generation, _, _)| generation),
                        "subject_revision": revision,
                        "view": provenance,
                        "inputs": inputs
                    });
                    if let Some(digest) = master_digest {
                        response["subject_sha256"] = json!(digest);
                    }
                    if with_causes
                        && provenance
                            .reasons
                            .iter()
                            .any(|reason| matches!(reason, g::ProvenanceReason::InputStale { .. }))
                    {
                        response["dependency_causes"] = serde_json::to_value(
                            graph
                                .stale_dependency_causes(&scoped, &asset)
                                .map_err(graph_error)?,
                        )?;
                    }
                    response
                } else {
                    serde_json::to_value(provenance)?
                }
            }
            "project.asset.rename" => {
                let asset = asset_id(args)?;
                let label = arg_str(args, "label")?.to_owned();
                store
                    .transact(&scoped, |graph| {
                        graph.rename(&scoped, &asset, label)?;
                        graph.inspect(&scoped, &asset)
                    })
                    .map_err(graph_error)
                    .and_then(|view| Ok(serde_json::to_value(view)?))?
            }
            "project.asset.reconcile" => {
                let asset = asset_id(args)?;
                let view = store
                    .transact(&scoped, |graph| {
                        reconcile(
                            graph,
                            &scoped,
                            context,
                            &owner,
                            root,
                            &asset,
                            byte_limit(args),
                            false,
                        )?;
                        graph.inspect(&scoped, &asset)
                    })
                    .map_err(graph_error)?;
                serde_json::to_value(view)?
            }
            "project.asset.rebind" => {
                let asset = asset_id(args)?;
                let generation = args["expected_generation"]
                    .as_u64()
                    .ok_or_else(|| Error::invalid("Binding generation required"))?;
                let locator = g::DurableLocator::ScopedFile {
                    root: root_name.into(),
                    relative_path: arg_str(args, "path")?.into(),
                };
                let reason = arg_str(args, "reason")?.into();
                let view = store
                    .transact(&scoped, |graph| {
                        graph.rebind(&scoped, &asset, generation, locator, reason)?;
                        reconcile(
                            graph,
                            &scoped,
                            context,
                            &owner,
                            root,
                            &asset,
                            byte_limit(args),
                            true,
                        )?;
                        graph.inspect(&scoped, &asset)
                    })
                    .map_err(graph_error)?;
                serde_json::to_value(view)?
            }
            "project.asset.tombstone" => {
                let asset = asset_id(args)?;
                store
                    .transact(&scoped, |graph| graph.tombstone(&scoped, &asset))
                    .map_err(graph_error)?;
                json!({"tombstoned":true,"user_files_deleted":false,"snapshot":store.graph().map_err(graph_error)?.snapshot_revision()})
            }
            "project.gc.preview" => serde_json::to_value(
                store
                    .graph()
                    .map_err(graph_error)?
                    .garbage_preview(&full, args["limit"].as_u64().unwrap_or(64) as usize)
                    .map_err(graph_error)?,
            )?,
            "project.gc.collect" => {
                let ids: Vec<g::LogicalAssetId> = decode(&args["assets"])?;
                let collected = ids.clone();
                store
                    .transact(&full, |graph| graph.collect_garbage(&full, ids))
                    .map_err(graph_error)?;
                json!({
                    "collected": collected,
                    "user_files_deleted": false,
                    "snapshot": store.graph().map_err(graph_error)?.snapshot_revision()
                })
            }
            "project.query" => {
                let query: g::AssetQuery = decode(args.get("query").unwrap_or(&json!({})))?;
                let limit = args["limit"].as_u64().unwrap_or(50) as usize;
                serde_json::to_value(
                    self.cursors
                        .page(
                            store.graph().map_err(graph_error)?,
                            &scoped,
                            &query,
                            args["cursor"].as_str(),
                            limit,
                        )
                        .map_err(graph_error)?,
                )?
            }
            "project.impact" => {
                let budget: g::TraversalBudget = decode(
                    args.get("budget")
                        .unwrap_or(&json!({"nodes":1000,"edges":5000,"depth":32,"results":256})),
                )?;
                serde_json::to_value(
                    store
                        .graph()
                        .map_err(graph_error)?
                        .impact(
                            &scoped,
                            &asset_id(args)?,
                            budget,
                            &Cancel(context.cancellation.clone()),
                        )
                        .map_err(graph_error)?,
                )?
            }
            "project.revisions" => {
                let asset = asset_id(args)?;
                let graph = store.graph().map_err(graph_error)?;
                graph.inspect(&scoped, &asset).map_err(graph_error)?;
                let after = args["after"]
                    .as_str()
                    .map(|s| g::AssetRevision::parse(s.into()))
                    .transpose()
                    .map_err(graph_error)?;
                let revisions = graph
                    .revisions(
                        &full,
                        &asset,
                        after.as_ref(),
                        args["limit"].as_u64().unwrap_or(50) as usize,
                    )
                    .map_err(graph_error)?;
                let summaries: Vec<_> = revisions.into_iter().map(|r| json!({"pin":r.pin,"observed_unix_ms":r.observed_unix_ms,"binding_generation":r.binding_generation,"method":r.observation.method,"method_version":r.observation.method_version,"coverage":r.coverage})).collect();
                json!({"revisions":summaries,"snapshot":graph.snapshot_revision()})
            }
            "project.edge.declare" => {
                let from: g::LogicalAssetId = decode(&args["from"])?;
                let to: g::LogicalAssetId = decode(&args["to"])?;
                let relation: g::Relation = decode(&args["relation"])?;
                let edge = g::Edge {
                    from: g::Vertex::Asset(from),
                    to: g::Vertex::Asset(to),
                    relation,
                    evidence: g::EdgeEvidence::Declared {
                        declaration: g::ReceiptId::new(),
                    },
                };
                store
                    .transact(&scoped, |graph| graph.declare(&scoped, edge))
                    .map_err(graph_error)?;
                json!({"declared":true,"execution_certified":false,"snapshot":store.graph().map_err(graph_error)?.snapshot_revision()})
            }
            "project.manifest.export" => {
                let ids: Vec<g::LogicalAssetId> = decode(&args["assets"])?;
                serde_json::to_value(
                    store
                        .graph()
                        .map_err(graph_error)?
                        .export_manifest(&scoped, &ids)
                        .map_err(graph_error)?,
                )?
            }
            "project.manifest.import" => {
                let manifest: g::PortableManifest = decode(&args["manifest"])?;
                let mapping = store
                    .transact(&full, |graph| graph.import_manifest(&full, &manifest))
                    .map_err(graph_error)?;
                let mapping: Vec<_> = mapping
                    .into_iter()
                    .map(|(source, local)| json!({"source":source,"local":local}))
                    .collect();
                json!({"mapping":mapping,"imported_trust":"declarations_only","snapshot":store.graph().map_err(graph_error)?.snapshot_revision()})
            }
            _ => {
                return Err(Error::new(
                    ErrorCode::Unsupported,
                    "Unknown Project Graph route",
                ));
            }
        };
        Ok(json!({"project":id,"graph_schema":1,"result":result}))
    }
}
fn byte_limit(args: &Value) -> usize {
    args["max_bytes"].as_u64().unwrap_or(4 * 1024 * 1024) as usize
}
fn reconcile(
    graph: &mut g::ProjectGraph,
    access: &g::ProjectAccess,
    context: &Context,
    owner: &Owner,
    grant: &semwright_policy::FilesystemGrant,
    id: &g::LogicalAssetId,
    limit: usize,
    explicit_binding: bool,
) -> g::Result<()> {
    if context.cancellation.is_cancelled() {
        return Err(g::GraphError::Cancelled);
    }
    let view = graph.inspect(access, id)?;
    let Some(g::DurableLocator::ScopedFile {
        root,
        relative_path,
    }) = &view.asset.locator
    else {
        return Err(g::GraphError::Invalid("Native resolver not registered"));
    };
    if root != &grant.name || !grant.read {
        return Err(g::GraphError::Denied);
    }
    let observed = (|| -> Result<semwright_platform_api::filesystem::ScopedFileObservation> {
        let native = semwright_platform_services::filesystem()
            .open_root(&grant.path, true, false)
            .map_err(|_| Error::unavailable("Project root unavailable"))?;
        native.observe_file(Path::new(relative_path), limit)
    })();
    if context.cancellation.is_cancelled() {
        return Err(g::GraphError::Cancelled);
    }
    let observation = match observed {
        Ok(value) => value,
        Err(error) => {
            let outcome = match error.code {
                ErrorCode::NotFound => g::ProbeOutcome::ConclusiveNotFound,
                ErrorCode::PolicyDenied
                | ErrorCode::PermissionDenied
                | ErrorCode::SandboxDenied => g::ProbeOutcome::Denied,
                ErrorCode::Unavailable | ErrorCode::Timeout => g::ProbeOutcome::Offline,
                ErrorCode::Conflict | ErrorCode::Unsupported => g::ProbeOutcome::Ambiguous,
                _ => g::ProbeOutcome::Failed,
            };
            return graph.record_probe(access, id, outcome);
        }
    };
    let instance = Digest::of_bytes(observation.instance_identity.as_bytes());
    match graph.bound_instance(access, id)? {
        Some(bound) if bound != instance => {
            return graph.record_probe(access, id, g::ProbeOutcome::Ambiguous);
        }
        None if explicit_binding => {
            graph.bind_instance(access, id, view.binding_generation, instance)?
        }
        None => return graph.record_probe(access, id, g::ProbeOutcome::Ambiguous),
        _ => (),
    }
    let digest = Digest::of_bytes(&observation.bytes);
    let resource = c::ResourceKey {
        provider: "core".into(),
        resource: id.as_str().into(),
    };
    let base = c::BaseStateSet(vec![c::BaseState {
        key: resource.clone(),
        document_id: graph.project_id().as_str().into(),
        provider_session: graph.observation_epoch().into(),
        generation: view.binding_generation.to_string(),
        revision: c::Revision::Fingerprint(digest.clone()),
        concurrency: c::Concurrency::BestEffortRevalidate,
    }]);
    let now = u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| g::GraphError::Invalid("Observation clock"))?
            .as_millis(),
    )
    .map_err(|_| g::GraphError::Invalid("Observation clock range"))?;
    let method = observation.method.to_owned();
    let adapter = g::RevisionAdapter::registered(
        resource.clone(),
        c::EvidenceSource::FileRead,
        method.clone(),
        observation.method_version,
    )?;
    let candidate = g::RevisionCandidate {
        version: g::SCHEMA_VERSION,
        asset: id.clone(),
        fingerprint: g::Fingerprint {
            bytes: Some(digest.clone()),
            projection: None,
        },
        equivalence: g::Equivalence::ExactBytes,
        observed_unix_ms: now,
        binding_generation: view.binding_generation,
        observation: c::ObservationRef {
            id: format!("file-observation-{}", uuid::Uuid::new_v4()),
            base,
            source: c::EvidenceSource::FileRead,
            method,
            method_version: observation.method_version,
            scope: vec![c::Address {
                resource,
                logical_id: id.as_str().into(),
                property: "bytes".into(),
            }],
            artifact: Some(digest),
            exhaustive: true,
        },
        // Full bytes are observed; native dependency extraction is NOT provided by a generic read.
        coverage: g::Coverage::unknown(),
    };
    let admitted = adapter.admit(
        owner,
        graph.project_id(),
        id,
        view.binding_generation,
        candidate,
    )?;
    graph.accept_revision(access, admitted)
}
fn prospective_canonical_directory(directory: &Path) -> Result<PathBuf> {
    if !directory.is_absolute() {
        return Err(Error::invalid("Project state directory must be absolute"));
    }
    match std::fs::canonicalize(directory) {
        Ok(resolved) => {
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            if resolved != directory {
                return Err(Error::invalid(
                    "Project state path must use canonical spelling",
                ));
            }
            Ok(resolved)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let parent = directory
                .parent()
                .ok_or_else(|| Error::invalid("Project state directory needs a parent"))?;
            let parent_resolved = std::fs::canonicalize(parent)?;
            let name = directory
                .file_name()
                .ok_or_else(|| Error::invalid("Project state directory needs a final component"))?;
            let candidate = parent_resolved.join(name);
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            if candidate != directory {
                return Err(Error::invalid(
                    "Project state parent must use canonical spelling",
                ));
            }
            Ok(candidate)
        }
        Err(error) => Err(error.into()),
    }
}
impl Broker {
    /// Trusted host registration only. This creates no command route and grants no authority.
    pub fn register_rebuild_preparation_relation(
        &self,
        production: &str,
        preparation: &str,
    ) -> Result<u64> {
        let revision = {
            let mut catalog = self
                .registry
                .write()
                .map_err(|_| Error::new(ErrorCode::Internal, "Catalog lock poisoned"))?;
            catalog.register_preparation_relation(production, preparation)?
        };
        self.event(
            self.core_event("registry_changed")
                .with_attribute("reason", json!("rebuild_preparation_relation"))
                .with_attribute("production", json!(production))
                .with_attribute("preparation", json!(preparation)),
        );
        Ok(revision)
    }

    /// Snapshot only current, explicitly host-registered preparation relationships.
    pub fn rebuild_catalog_snapshot(&self) -> Result<RebuildCatalogSnapshot> {
        let catalog = self
            .registry
            .read()
            .map_err(|_| Error::new(ErrorCode::Internal, "Catalog lock poisoned"))?;
        let mut bindings = BTreeMap::new();
        for relation in catalog.preparation_relations() {
            if let Some(binding) = rebuild_binding(&catalog, relation)? {
                bindings.insert(relation.production.clone(), binding);
            }
        }
        Ok(RebuildCatalogSnapshot { bindings })
    }

    fn current_rebuild_binding(&self, production: &str) -> Result<Option<g::RebuildBinding>> {
        let catalog = self
            .registry
            .read()
            .map_err(|_| Error::new(ErrorCode::Internal, "Catalog lock poisoned"))?;
        let Some(relation) = catalog.preparation_relation(production)? else {
            return Ok(None);
        };
        rebuild_binding(&catalog, relation)
    }

    /// Revalidate the trusted relationship immediately before dispatch, then enter
    /// the ordinary Broker path. Schema, policy, audit, cancellation and provider
    /// generation handling are therefore identical to any other capability call.
    pub async fn execute_rebuild_preparation(
        self: &Arc<Self>,
        session: String,
        request_id: String,
        binding: &g::RebuildBinding,
        args: Value,
        cancellation: CancellationToken,
    ) -> Result<Envelope> {
        if self.current_rebuild_binding(&binding.capability)?.as_ref() != Some(binding) {
            return Err(Error::new(
                ErrorCode::Conflict,
                "Rebuild preparation binding changed; replan before dispatch",
            ));
        }
        Ok(self
            .clone()
            .execute(
                session,
                request_id,
                ExecuteRequest {
                    command: binding.prepare_capability.clone(),
                    args,
                    dry_run: false,
                    backend: None,
                },
                cancellation,
            )
            .await)
    }

    /// Trusted host initialization. `authenticated_principal` must come from OS/server
    /// authentication, never from a command argument, project manifest or stored session ref.
    pub fn configure_project_graphs(
        &self,
        directory: &Path,
        authenticated_principal: String,
    ) -> Result<()> {
        let resolved_state = prospective_canonical_directory(directory)?;
        // Reject both lexical and resolved overlap before creating private state.
        for grant in &self.policy.config().filesystem {
            if directory.starts_with(&grant.path) || grant.path.starts_with(directory) {
                return Err(Error::new(
                    ErrorCode::PolicyDenied,
                    "Project state overlaps an application filesystem grant",
                ));
            }
            if let Ok(resolved_grant) = std::fs::canonicalize(&grant.path)
                && (resolved_state.starts_with(&resolved_grant)
                    || resolved_grant.starts_with(&resolved_state))
            {
                return Err(Error::new(
                    ErrorCode::PolicyDenied,
                    "Project state resolves inside an application filesystem grant",
                ));
            }
        }
        let service = ProjectGraphs::new(directory, authenticated_principal)?;
        let mut state = self
            .project_graphs
            .lock()
            .map_err(|_| Error::new(ErrorCode::Internal, "Project service lock poisoned"))?;
        if state.is_some() {
            return Err(Error::new(
                ErrorCode::Conflict,
                "Project service already configured",
            ));
        }
        *state = Some(service);
        Ok(())
    }
    pub(super) async fn project_graph_command(
        self: &Arc<Self>,
        context: Context,
        command: String,
        args: Value,
    ) -> Result<Value> {
        match command.as_str() {
            native_source::RECONCILE => return self.reconcile_native_source(context, args).await,
            native_source::NATIVE_ORIGIN => return self.native_origin(context, args).await,
            native_source::RECORD_MASTER => return self.record_native_master(context, args).await,
            _ => {}
        }
        let broker = Arc::clone(self);
        tokio::task::spawn_blocking(move || {
            context.check_cancelled()?;
            let mut state = broker
                .project_graphs
                .lock()
                .map_err(|_| Error::new(ErrorCode::Internal, "Project service lock poisoned"))?;
            let manager = state.as_mut().ok_or_else(|| {
                Error::unavailable("Private Project Graph service is not configured by this host")
            })?;
            manager.execute(&broker.policy, &context, &command, &args)
        })
        .await
        .map_err(|_| Error::new(ErrorCode::Internal, "Project service task failed"))?
    }
}
