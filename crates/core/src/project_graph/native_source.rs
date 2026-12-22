//! Reconcile an owner-mapped source from a live, protected provider observation.
use super::*;

mod native_master;

pub(super) const RECONCILE: &str = "project.asset.reconcile_native";
pub(super) const NATIVE_ORIGIN: &str = "project.asset.native_origin";
pub(super) const RECORD_MASTER: &str = "project.asset.record_native_master";
const PROVIDER: &str = "driver:motionwright";
const OBSERVE: &str = "driver.motionwright.observe";
const SCOPE: &str = "graph-source";
const SCHEMA: &str = "motionwright.graph-source/1";
const METHOD: &str = "motionwright-native-project";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reconciliation {
    root: String,
    binding_ref: String,
    resource: String,
    generation: uuid::Uuid,
    revision: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MasterOriginRequest {
    root: String,
    binding_ref: String,
    resource: String,
    generation: uuid::Uuid,
    revision: u64,
    receipt_id: uuid::Uuid,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SourcePage<T> {
    version: SourceVersion,
    scope: String,
    items: Vec<T>,
    next: Option<Value>,
    complete: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceVersion {
    resource: String,
    generation: uuid::Uuid,
    revision: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceFingerprint {
    schema: String,
    stable_id: uuid::Uuid,
    projection_sha256: Digest,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MasterOrigin {
    schema: String,
    stable_id: String,
    source_revision: String,
    source_projection_sha256: Digest,
    mux_request_id: String,
    mux_args_sha256: Digest,
    mux_result_sha256: Digest,
    artifact_sha256: Digest,
}

struct MasterLookup {
    request: Reconciliation,
    origin: MasterOrigin,
    proof: Option<crate::audit::VerifiedNativeMux>,
    read: crate::native_reads::NativeReadAdmission,
    provider_session: String,
}

fn forbidden() -> Error {
    Error::new(
        ErrorCode::PolicyDenied,
        "Native source is outside the authorized Project Graph scope",
    )
}

impl Reconciliation {
    fn observed_item<T: serde::de::DeserializeOwned>(
        &self,
        result: &Value,
        scope: &str,
    ) -> Result<T> {
        let data = result
            .get("page")
            .ok_or_else(|| Error::invalid("Native source page is missing"))?;
        let page: SourcePage<T> = decode(data)?;
        if page.version.resource != self.resource
            || page.version.generation != self.generation
            || page.version.revision != self.revision.to_string()
        {
            return Err(Error::new(
                ErrorCode::StaleReference,
                "Native source revision changed",
            ));
        }
        if page.scope != scope || !page.complete || page.next.is_some() {
            return Err(Error::invalid(
                "Native observation scope or pagination changed",
            ));
        }
        let [item] = page
            .items
            .try_into()
            .map_err(|_| Error::invalid("Expected one native source observation"))?;
        Ok(item)
    }

    fn observed_source(&self, result: &Value) -> Result<SourceFingerprint> {
        let source: SourceFingerprint = self.observed_item(result, SCOPE)?;
        if source.schema != SCHEMA
            || source.stable_id.is_nil()
            || self.resource != format!("project:{}", source.stable_id)
        {
            return Err(Error::invalid(
                "Native source observation does not match the selected locator",
            ));
        }
        Ok(source)
    }

    fn observed_master(
        &self,
        result: &Value,
        scope: &str,
        receipt_id: uuid::Uuid,
    ) -> Result<MasterOrigin> {
        let origin: MasterOrigin = self.observed_item(result, scope)?;
        let revision = origin.source_revision.parse::<u64>().ok();
        if origin.schema != "motionwright.graph-master-origin/1"
            || origin.stable_id != receipt_id.to_string()
            || !revision.is_some_and(|revision| {
                revision <= self.revision && revision.to_string() == origin.source_revision
            })
            || origin.mux_request_id.len() != 32
            || !origin
                .mux_request_id
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(Error::invalid(
                "Native master observation does not match the selected original",
            ));
        }
        Ok(origin)
    }
}

impl Broker {
    async fn observe_bound_project(
        self: &Arc<Self>,
        context: &Context,
        request: &Reconciliation,
        scope: &str,
    ) -> Result<(Value, crate::native_reads::NativeReadAdmission, String)> {
        let requested_id = request
            .resource
            .strip_prefix("project:")
            .and_then(|value| uuid::Uuid::parse_str(value).ok())
            .filter(|id| !id.is_nil() && request.resource == format!("project:{id}"));
        if requested_id.is_none() || request.generation.is_nil() {
            return Err(Error::invalid(
                "Expected a canonical native source identity",
            ));
        }
        let mapping = self
            .policy
            .native_read_mapping(PROVIDER, &request.resource)
            .filter(|mapping| mapping.root == request.root)
            .ok_or_else(forbidden)?;
        let bound = self.resolve_bound_provider(&context.session, &request.binding_ref)?;
        if bound.admission.mount != mapping.root || bound.lease.identity.id != PROVIDER {
            return Err(forbidden());
        }

        let invocation = self.invocation(OBSERVE)?;
        let lease = invocation.dynamic_provider.as_ref().ok_or_else(forbidden)?;
        let descriptor = &invocation.capability.descriptor;
        if invocation.capability.metadata.source != SourceKind::Driver
            || descriptor.risk != Risk::ReadOnly
            || !lease.native_read_scope_required
        {
            return Err(forbidden());
        }
        let observe_args = json!({"resource":request.resource,"scope":scope,"limit":1});
        let read = crate::native_reads::NativeReadAdmission::admit(
            self,
            context,
            descriptor,
            &observe_args,
            Some(lease),
            Some(&bound),
            (None, None),
        )?
        .ok_or_else(forbidden)?;
        // Retain the original admission for the caller's final authority check.
        // The bound transport enforces its own route, consent and completion checks.
        let envelope = Arc::clone(self)
            .execute_internal(
                context.session.clone(),
                unique_id(),
                ExecuteRequest {
                    command: "providers.execute_bound".into(),
                    args: json!({
                        "binding_ref": request.binding_ref,
                        "request": ExecuteRequest {
                            command: OBSERVE.into(),
                            args: observe_args,
                            dry_run: false,
                            backend: Some(PROVIDER.into()),
                        },
                    }),
                    dry_run: false,
                    backend: Some("core".into()),
                },
                context.cancellation.child_token(),
            )
            .await;
        if !envelope.ok {
            return Err(envelope
                .error
                .unwrap_or_else(|| Error::unavailable("Bound native source observation failed")));
        }
        let wrapped = envelope
            .data
            .as_ref()
            .ok_or_else(|| Error::invalid("Bound native observation result is missing"))?;
        if wrapped["binding_ref"].as_str() != Some(request.binding_ref.as_str())
            || wrapped["admission_current"].as_bool() != Some(true)
        {
            return Err(forbidden());
        }
        let result: Envelope = decode(&wrapped["result"])?;
        if !result.ok {
            return Err(result
                .error
                .unwrap_or_else(|| Error::unavailable("Native source observation failed")));
        }
        if result.command != OBSERVE
            || result.execution.backend != PROVIDER
            || result.execution.dry_run
            || !result.execution.fallbacks_attempted.is_empty()
        {
            return Err(forbidden());
        }
        let data = result
            .data
            .ok_or_else(|| Error::invalid("Native source result is missing"))?;
        Ok((data, read, bound.lease.connection.clone()))
    }

    async fn lookup_native_master(
        self: &Arc<Self>,
        context: &Context,
        args: Value,
    ) -> Result<MasterLookup> {
        let MasterOriginRequest {
            root,
            binding_ref,
            resource,
            generation,
            revision,
            receipt_id,
        } = decode(&args)?;
        if receipt_id.is_nil() {
            return Err(Error::invalid(
                "Expected a retained native master receipt identity",
            ));
        }
        let request = Reconciliation {
            root,
            binding_ref,
            resource,
            generation,
            revision,
        };
        let scope = format!("graph-master-origin:{receipt_id}");
        let (data, read, provider_session) = self
            .observe_bound_project(context, &request, &scope)
            .await?;
        let origin = request.observed_master(&data, &scope, receipt_id)?;
        let proof = self.audit.verified_native_mux(
            &context.session,
            &origin.mux_request_id,
            origin.mux_args_sha256.as_str(),
            origin.mux_result_sha256.as_str(),
            origin.artifact_sha256.as_str(),
        )?;
        read.check(self, context, true)?;
        Ok(MasterLookup {
            request,
            origin,
            proof,
            read,
            provider_session,
        })
    }

    pub(super) async fn native_origin(
        self: &Arc<Self>,
        context: Context,
        args: Value,
    ) -> Result<Value> {
        let MasterLookup {
            origin,
            proof,
            read,
            ..
        } = self.lookup_native_master(&context, args).await?;
        let project = &read.origin().project;
        let result = if let Some(verified) = proof {
            let mut result = json!({
                "state":"mux_verified",
                "receipt_id":origin.stable_id,
                "source_revision":origin.source_revision,
                "source_projection_sha256":origin.source_projection_sha256,
                "artifact_sha256":origin.artifact_sha256
            });
            if let Some(digest) = verified.sealed_tools_sha256 {
                result["sealed_tools_sha256"] = json!(digest);
            }
            if let Some(inputs) = verified.media_inputs {
                result["media_inputs"] = json!(inputs);
            }
            result
        } else {
            json!({"state":"unknown"})
        };
        Ok(json!({"project":project,"graph_schema":g::SCHEMA_VERSION,"result":result}))
    }

    pub(super) async fn record_native_master(
        self: &Arc<Self>,
        context: Context,
        args: Value,
    ) -> Result<Value> {
        let MasterLookup {
            request,
            origin,
            proof,
            read,
            provider_session,
        } = self.lookup_native_master(&context, args).await?;
        let proof = proof.ok_or_else(|| {
            Error::unavailable("The original mux has no verified Broker completion")
        })?;
        let mux = native_master::BoundMux::from_verified(request, origin, proof, provider_session)?;
        self.write_native_project(context, read, move |graph, access, owner| {
            mux.record(graph, access, owner)
        })
        .await
    }

    pub(super) async fn reconcile_native_source(
        self: &Arc<Self>,
        context: Context,
        args: Value,
    ) -> Result<Value> {
        let request: Reconciliation = decode(&args)?;
        let (data, read, provider_session) = self
            .observe_bound_project(&context, &request, SCOPE)
            .await?;
        let source = request.observed_source(&data)?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .and_then(|duration| u64::try_from(duration.as_millis()).ok())
            .ok_or_else(|| Error::invalid("Observation clock is unavailable"))?;
        self.write_native_project(context, read, move |graph, access, owner| {
            record_source(
                graph,
                access,
                owner,
                &request,
                source,
                &provider_session,
                now,
            )
        })
        .await
    }

    async fn write_native_project(
        self: &Arc<Self>,
        context: Context,
        read: crate::native_reads::NativeReadAdmission,
        record: impl FnOnce(&mut g::ProjectGraph, &g::ProjectAccess, &Owner) -> g::Result<g::AssetView>
        + Send
        + 'static,
    ) -> Result<Value> {
        let broker = Arc::clone(self);
        tokio::task::spawn_blocking(move || {
            // Recheck the original read admission after observing and before
            // opening a write transaction. It remains held through commit.
            read.check(&broker, &context, true)?;
            let origin = read.origin();
            let root = broker
                .policy
                .config()
                .filesystem
                .iter()
                .find(|root| root.name == origin.root && root.read)
                .ok_or_else(forbidden)?;
            let mut state = broker
                .project_graphs
                .lock()
                .map_err(|_| Error::new(ErrorCode::Internal, "Project service lock poisoned"))?;
            let graphs = state.as_mut().ok_or_else(|| {
                Error::unavailable("Private Project Graph service is not configured by this host")
            })?;
            let project = g::ProjectId::parse(origin.project.clone()).map_err(graph_error)?;
            graphs.open_existing(&project, root)?;
            let owner = Owner {
                session: context.session.clone(),
                principal: graphs.principal.clone(),
            };
            let access = g::ProjectAccess::authorized(
                owner.clone(),
                project.clone(),
                None,
                true,
                Digest::parse(broker.policy.grant_fingerprint())
                    .map_err(|_| Error::invalid("Grant fingerprint"))?,
            )
            .map_err(graph_error)?;
            let store = graphs.stores.get_mut(&project).ok_or_else(forbidden)?;
            context.check_cancelled()?;
            let view = store
                .transact(&access, |graph| record(graph, &access, &owner))
                .map_err(|error| {
                    let uncertain = matches!(&error, g::GraphError::Storage | g::GraphError::Io(_));
                    let error = graph_error(error);
                    if uncertain { error.uncertain() } else { error }
                })?;
            Ok(json!({"project":project,"graph_schema":g::SCHEMA_VERSION,"result":view}))
        })
        .await
        .map_err(|_| {
            Error::new(
                ErrorCode::Internal,
                "Project source reconciliation task failed",
            )
            .uncertain()
        })?
    }
}

fn record_source(
    graph: &mut g::ProjectGraph,
    access: &g::ProjectAccess,
    owner: &Owner,
    request: &Reconciliation,
    source: SourceFingerprint,
    provider_session: &str,
    observed_unix_ms: u64,
) -> g::Result<g::AssetView> {
    let resource = c::ResourceKey {
        provider: PROVIDER.into(),
        resource: request.resource.clone(),
    };
    let generation = request.generation.to_string();
    let revision = c::Revision::Counter(request.revision);
    let fingerprint = g::Fingerprint {
        bytes: None,
        projection: Some(g::ProjectionDigest {
            digest: source.projection_sha256,
            method: METHOD.into(),
            method_version: 1,
        }),
    };
    let stable_id = source.stable_id.to_string();
    let asset = match graph.native_provenance_asset(access, &resource, &stable_id) {
        Ok(id) => id,
        Err(g::GraphError::Denied) => {
            let id = g::LogicalAssetId::new();
            graph.register(
                access,
                g::Asset {
                    id: id.clone(),
                    label: "Motionwright project".into(),
                    resource_type: "native-project".into(),
                    locator: Some(g::DurableLocator::Native {
                        resource: resource.clone(),
                        stable_id: stable_id.clone(),
                        resolver: METHOD.into(),
                        resolver_version: 1,
                    }),
                },
            )?;
            id
        }
        Err(error) => return Err(error),
    };
    let current = graph.inspect(access, &asset)?;
    if current.tombstoned {
        return Err(g::GraphError::Conflict);
    }
    if let Some((previous_generation, previous_revision, previous_fingerprint)) =
        graph.native_observed_state(access, &asset)?
    {
        let c::Revision::Counter(previous) = previous_revision else {
            return Err(g::GraphError::Conflict);
        };
        if previous_generation != generation
            || *previous > request.revision
            || (*previous == request.revision && previous_fingerprint != &fingerprint)
        {
            return Err(g::GraphError::Conflict);
        }
        if previous_revision == &revision && !current.knowledge.requires_reconcile {
            return Ok(current);
        }
    } else if current.latest_revision.is_some() {
        return Err(g::GraphError::Conflict);
    }

    let project = graph.project_id().clone();
    let candidate = g::RevisionCandidate {
        version: g::SCHEMA_VERSION,
        asset: asset.clone(),
        fingerprint,
        equivalence: g::Equivalence::Projection,
        observed_unix_ms,
        binding_generation: current.binding_generation,
        observation: c::ObservationRef {
            id: format!("native-source-{}", unique_id()),
            base: c::BaseStateSet(vec![c::BaseState {
                key: resource.clone(),
                document_id: project.as_str().into(),
                provider_session: provider_session.into(),
                generation,
                revision,
                concurrency: c::Concurrency::CompareAndSwap,
            }]),
            source: c::EvidenceSource::NativeApi,
            method: METHOD.into(),
            method_version: 1,
            scope: vec![c::Address {
                resource: resource.clone(),
                logical_id: stable_id,
                property: "projection".into(),
            }],
            artifact: None,
            exhaustive: true,
        },
        coverage: g::Coverage::unknown(),
    };
    let adapter =
        g::RevisionAdapter::registered(resource, c::EvidenceSource::NativeApi, METHOD.into(), 1)?;
    let admitted = adapter.admit(
        owner,
        &project,
        &asset,
        current.binding_generation,
        candidate,
    )?;
    graph.accept_revision(access, admitted)?;
    graph.inspect(access, &asset)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each command runs through the Broker and must reach its action with the execution gate
    /// free: the action re-enters `Broker::execute` for its observation, which takes the gate
    /// again. The fixture maps no native source, so the action then stops at its scope check.
    #[tokio::test]
    async fn native_project_commands_reach_their_action_without_the_execution_gate() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("workspace");
        std::fs::create_dir(&root).unwrap();
        let root = std::fs::canonicalize(root).unwrap();
        let config = semwright_policy::PolicyConfig {
            allow: ["project.manage".to_owned()].into(),
            filesystem: vec![semwright_policy::FilesystemGrant {
                name: "workspace".into(),
                path: root,
                read: true,
                write: false,
            }],
            ..Default::default()
        };
        let audit = crate::audit::Audit::open(&temp.path().join("audit"), 65_536, 2).unwrap();
        let broker = Broker::new(
            semwright_policy::Policy::new(config).unwrap(),
            vec![],
            audit,
            Arc::new(crate::NoApprover),
            None,
            json!({}),
            false,
        )
        .unwrap();
        let identity = json!({
            "root":"workspace",
            "binding_ref":"unmapped-binding",
            "resource":format!("project:{}", uuid::Uuid::new_v4()),
            "generation":uuid::Uuid::new_v4(),
            "revision":1,
        });
        for command in [RECONCILE, NATIVE_ORIGIN, RECORD_MASTER] {
            let mut args = identity.clone();
            if command != RECONCILE {
                args["receipt_id"] = json!(uuid::Uuid::new_v4());
            }
            let result = tokio::time::timeout(
                std::time::Duration::from_secs(10),
                Arc::clone(&broker).execute(
                    "session".into(),
                    unique_id(),
                    ExecuteRequest {
                        command: command.into(),
                        args,
                        dry_run: false,
                        backend: None,
                    },
                    tokio_util::sync::CancellationToken::new(),
                ),
            )
            .await
            .unwrap_or_else(|_| panic!("{command} did not return"));
            let error = result
                .error
                .unwrap_or_else(|| panic!("{command} succeeded"));
            assert_eq!(
                (error.code, error.message.as_str()),
                (ErrorCode::PolicyDenied, forbidden().message.as_str()),
                "{command}"
            );
        }
    }

    fn request(revision: u64) -> (Reconciliation, uuid::Uuid) {
        let stable_id = uuid::Uuid::new_v4();
        (
            Reconciliation {
                root: "workspace".into(),
                binding_ref: "test-reference".into(),
                resource: format!("project:{stable_id}"),
                generation: uuid::Uuid::new_v4(),
                revision,
            },
            stable_id,
        )
    }

    fn fingerprint(stable_id: uuid::Uuid, bytes: &[u8]) -> SourceFingerprint {
        SourceFingerprint {
            schema: SCHEMA.into(),
            stable_id,
            projection_sha256: Digest::of_bytes(bytes),
        }
    }

    #[test]
    fn observation_cannot_substitute_a_project_version_or_locator() {
        let (request, stable_id) = request(12);
        let data = json!({"page":{
            "version":{"resource":request.resource,"generation":request.generation,"revision":"12"},
            "scope":SCOPE,"items":[{"schema":SCHEMA,"stable_id":stable_id,"projection_sha256":Digest::of_bytes(b"snapshot")}],
            "complete":true,"next":null
        }});
        assert_eq!(request.observed_source(&data).unwrap().stable_id, stable_id);
        let mut wrong = data.clone();
        wrong["page"]["version"]["revision"] = json!("11");
        assert_eq!(
            request.observed_source(&wrong).err().unwrap().code,
            ErrorCode::StaleReference
        );
        wrong = data.clone();
        wrong["page"]["items"][0]["stable_id"] = json!(uuid::Uuid::new_v4());
        assert!(request.observed_source(&wrong).is_err());
        wrong = data.clone();
        wrong["page"]["next"] = json!({"token":"private-page"});
        assert!(request.observed_source(&wrong).is_err());
        wrong = data;
        wrong["page"]["items"][0]["private_source"] = json!("the source contract must be closed");
        assert!(request.observed_source(&wrong).is_err());
    }

    #[test]
    fn master_observation_is_closed_and_keeps_the_original_revision() {
        let (request, _) = request(12);
        let receipt = uuid::Uuid::new_v4();
        let scope = format!("graph-master-origin:{receipt}");
        let valid = json!({"page":{
            "version":{"resource":request.resource,"generation":request.generation,"revision":"12"},
            "scope":scope,"items":[{
                "schema":"motionwright.graph-master-origin/1",
                "stable_id":receipt,
                "source_revision":"3",
                "source_projection_sha256":Digest::of_bytes(b"saved project revision 3"),
                "mux_request_id":"a".repeat(32),
                "mux_args_sha256":Digest::of_bytes(b"original request"),
                "mux_result_sha256":Digest::of_bytes(b"original result"),
                "artifact_sha256":Digest::of_bytes(b"original artifact")
            }],
            "complete":true,"next":null
        }});
        assert_eq!(
            request
                .observed_master(&valid, &scope, receipt)
                .unwrap()
                .source_revision,
            "3"
        );
        for (pointer, replacement) in [
            ("/page/version/revision", json!("11")),
            ("/page/version/generation", json!(uuid::Uuid::new_v4())),
            (
                "/page/version/resource",
                json!(format!("project:{}", uuid::Uuid::new_v4())),
            ),
            ("/page/next", json!("more")),
            ("/page/scope", json!(SCOPE)),
            ("/page/items/0/stable_id", json!(uuid::Uuid::new_v4())),
            ("/page/items/0/source_revision", json!("13")),
            ("/page/items/0/source_revision", json!("03")),
            (
                "/page/items/0/mux_request_id",
                json!("not-a-broker-request"),
            ),
            ("/page/items/0/artifact_sha256", json!("not-a-digest")),
        ] {
            let mut wrong = valid.clone();
            *wrong.pointer_mut(pointer).unwrap() = replacement;
            assert!(
                request.observed_master(&wrong, &scope, receipt).is_err(),
                "{pointer}"
            );
        }
        let mut wrong = valid;
        wrong["page"]["items"][0]["producer"] = json!("client supplied");
        assert!(request.observed_master(&wrong, &scope, receipt).is_err());
    }

    #[test]
    fn reconciliation_is_monotone_and_retains_one_native_locator_after_reopen() {
        let dir = tempfile::tempdir().unwrap();
        // Unix requires the canonical spelling; on Windows canonicalize returns a
        // verbatim \\?\ path, which private data files reject by design.
        #[cfg(unix)]
        let base = std::fs::canonicalize(dir.path()).unwrap();
        #[cfg(not(unix))]
        let base = dir.path().to_path_buf();
        let directory = base.join("graph");
        let principal = PrincipalBinding::Named("graph-source-test-owner".into());
        let project = g::ProjectId::new();
        let owner = Owner {
            session: "graph-source-test-session".into(),
            principal: principal.clone(),
        };
        let access = g::ProjectAccess::authorized(
            owner.clone(),
            project.clone(),
            None,
            true,
            Digest::of_bytes(b"test owner grant"),
        )
        .unwrap();
        let (mut request, stable_id) = request(1);
        let generation = request.generation;
        let mut store =
            g::GraphStore::open(&directory, project.clone(), principal.clone(), false).unwrap();
        let first = store
            .transact(&access, |graph| {
                record_source(
                    graph,
                    &access,
                    &owner,
                    &request,
                    fingerprint(stable_id, b"one"),
                    "test-provider",
                    1,
                )
            })
            .unwrap();
        let sequence = store.graph().unwrap().snapshot_revision();
        let again = store
            .transact(&access, |graph| {
                record_source(
                    graph,
                    &access,
                    &owner,
                    &request,
                    fingerprint(stable_id, b"one"),
                    "test-provider",
                    2,
                )
            })
            .unwrap();
        assert_eq!(again.latest_revision, first.latest_revision);
        assert_eq!(store.graph().unwrap().snapshot_revision(), sequence);

        request.revision = 2;
        let second = store
            .transact(&access, |graph| {
                record_source(
                    graph,
                    &access,
                    &owner,
                    &request,
                    fingerprint(stable_id, b"two"),
                    "test-provider",
                    3,
                )
            })
            .unwrap();
        assert_eq!(second.asset.id, first.asset.id);
        assert_ne!(second.latest_revision, first.latest_revision);
        let latest_sequence = store.graph().unwrap().snapshot_revision();
        for (wrong_generation, wrong_revision, wrong_bytes) in [
            (generation, 1, b"one".as_slice()),
            (generation, 2, b"forged".as_slice()),
            (uuid::Uuid::new_v4(), 3, b"other-generation".as_slice()),
        ] {
            request.generation = wrong_generation;
            request.revision = wrong_revision;
            let rejected = store.transact(&access, |graph| {
                record_source(
                    graph,
                    &access,
                    &owner,
                    &request,
                    fingerprint(stable_id, wrong_bytes),
                    "test-provider",
                    4,
                )
            });
            assert!(matches!(rejected, Err(g::GraphError::Conflict)));
            assert_eq!(store.graph().unwrap().snapshot_revision(), latest_sequence);
        }
        drop(store);

        let store = g::GraphStore::open(&directory, project, principal, false).unwrap();
        let graph = store.graph().unwrap();
        let (observed_generation, observed_revision, _) = graph
            .native_observed_state(&access, &second.asset.id)
            .unwrap()
            .unwrap();
        assert_eq!(observed_generation, generation.to_string());
        assert_eq!(observed_revision, &c::Revision::Counter(2));
        assert_eq!(
            graph
                .inspect(&access, &second.asset.id)
                .unwrap()
                .latest_revision,
            second.latest_revision
        );
    }
}
