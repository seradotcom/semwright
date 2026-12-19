//! Admit an already executed mux into the owner's durable Graph.
use super::*;

const MASTER: &str = "motionwright-saved-master";
const INPUT: &str = "motionwright-mux-input";

struct ObservedBytes<'a> {
    stable_id: &'a str,
    resolver: &'a str,
    label: &'a str,
    bytes: &'a Digest,
}

pub(super) struct BoundMux {
    resource: c::ResourceKey,
    generation: String,
    source_revision: u64,
    provider_session: String,
    origin: MasterOrigin,
    operation: g::OperationIdentity,
    video: Digest,
    audio: Digest,
    completed_unix_ms: u64,
}

impl BoundMux {
    pub(super) fn from_verified(
        request: Reconciliation,
        origin: MasterOrigin,
        proof: crate::audit::VerifiedNativeMux,
        provider_session: String,
    ) -> Result<Self> {
        let unavailable =
            || Error::unavailable("The original mux has no linked Host tools and media inputs");
        let inputs = proof.media_inputs.ok_or_else(unavailable)?;
        let digest = |value: String| Digest::parse(value).map_err(|_| unavailable());
        let runtime = digest(proof.sealed_tools_sha256.ok_or_else(unavailable)?)?;
        let descriptor = digest(proof.descriptor_sha256)?;
        let capability = crate::audit::NATIVE_MUX.to_owned();
        let plan = c::canonical_digest(&(&capability, &descriptor, &origin.mux_args_sha256))
            .map_err(|_| Error::invalid("Original mux operation identity"))?;
        let operation = g::OperationIdentity {
            capability,
            descriptor,
            runtime,
            plan,
            parameters: origin.mux_args_sha256.clone(),
            recipe: None,
        };
        let source_revision = origin
            .source_revision
            .parse()
            .map_err(|_| Error::invalid("Original mux source revision"))?;
        Ok(Self {
            resource: c::ResourceKey {
                provider: PROVIDER.into(),
                resource: request.resource,
            },
            generation: request.generation.to_string(),
            source_revision,
            provider_session,
            origin,
            operation,
            video: digest(inputs.video_sha256)?,
            audio: digest(inputs.audio_sha256)?,
            completed_unix_ms: proof.completed_unix_ms,
        })
    }

    pub(super) fn record(
        &self,
        graph: &mut g::ProjectGraph,
        access: &g::ProjectAccess,
        owner: &Owner,
    ) -> g::Result<g::AssetView> {
        match graph.native_provenance_asset(access, &self.resource, &self.origin.stable_id) {
            Ok(asset) => return self.existing(graph, access, &asset),
            Err(g::GraphError::Denied) => {}
            Err(error) => return Err(error),
        }

        let project = graph.project_id().clone();
        let base = c::BaseStateSet(vec![c::BaseState {
            key: self.resource.clone(),
            document_id: project.as_str().to_owned(),
            provider_session: self.provider_session.clone(),
            generation: self.generation.clone(),
            revision: c::Revision::Counter(self.source_revision),
            concurrency: c::Concurrency::BestEffortRevalidate,
        }]);
        let video = self.record_bytes(
            graph,
            access,
            owner,
            &base,
            ObservedBytes {
                stable_id: &format!("{}:video", self.origin.stable_id),
                resolver: INPUT,
                label: "Original mux video",
                bytes: &self.video,
            },
        )?;
        let audio = self.record_bytes(
            graph,
            access,
            owner,
            &base,
            ObservedBytes {
                stable_id: &format!("{}:audio", self.origin.stable_id),
                resolver: INPUT,
                label: "Original mux audio",
                bytes: &self.audio,
            },
        )?;
        let output = self.record_bytes(
            graph,
            access,
            owner,
            &base,
            ObservedBytes {
                stable_id: &self.origin.stable_id,
                resolver: MASTER,
                label: "Saved MP4 master",
                bytes: &self.origin.artifact_sha256,
            },
        )?;
        let asset = output.pin.asset.clone();
        let historical = vec![
            video.pin.asset.clone(),
            audio.pin.asset.clone(),
            asset.clone(),
        ];
        let quality_rule = "native-mux-output-quality";
        let receipt = g::ExecutionReceipt {
            version: g::SCHEMA_VERSION,
            id: g::ReceiptId::new(),
            derivation: g::DerivationId::new(),
            project,
            owner: owner.clone(),
            request_id: self.origin.mux_request_id.clone(),
            operation: self.operation.clone(),
            source_base: base.clone(),
            inputs: vec![video.pin, audio.pin],
            outputs: vec![output.pin],
            determinants: vec![
                g::Determinant {
                    class: g::DependencyClass::External,
                    key: "motionwright-authored-projection".into(),
                    digest: self.origin.source_projection_sha256.clone(),
                },
                g::Determinant {
                    class: g::DependencyClass::Contract,
                    key: "native-mux-result".into(),
                    digest: self.origin.mux_result_sha256.clone(),
                },
            ],
            coverage: g::Coverage::unknown(),
            verification: c::VerificationReport {
                execution_status: c::ExecutionStatus::Completed,
                support_level: c::SupportLevel::Native,
                effects_observed: output.observation.scope,
                effects_unobservable: vec![],
                validation: c::ValidationReport {
                    plan_digest: self.operation.plan.clone(),
                    base,
                    required_rules: [quality_rule.into()].into(),
                    checks: vec![],
                },
            },
            completed_unix_ms: self.completed_unix_ms,
        };
        let adapter = g::ReceiptAdapter::registered(
            self.operation.capability.clone(),
            self.operation.descriptor.clone(),
            self.operation.runtime.clone(),
        )?;
        graph.accept_receipt(
            access,
            adapter.admit(owner, &self.origin.mux_request_id, receipt)?,
        )?;
        // The retained completion proves past use and production. It does not
        // recheck the availability of those bytes on the current filesystem.
        graph.invalidate_scope(access, historical)?;
        graph.inspect(access, &asset)
    }

    fn existing(
        &self,
        graph: &g::ProjectGraph,
        access: &g::ProjectAccess,
        asset: &g::LogicalAssetId,
    ) -> g::Result<g::AssetView> {
        let Some((generation, revision, fingerprint)) =
            graph.native_observed_state(access, asset)?
        else {
            return Err(g::GraphError::Conflict);
        };
        let provenance = graph.provenance(access, asset, 1)?;
        let producer = provenance
            .producer
            .as_ref()
            .ok_or(g::GraphError::Conflict)?;
        let receipt = graph.receipt(access, &producer.receipt)?;
        if provenance.asset.tombstoned
            || generation != self.generation
            || revision != &c::Revision::Counter(self.source_revision)
            || fingerprint.bytes.as_ref() != Some(&self.origin.artifact_sha256)
            || receipt.operation != self.operation
            || receipt.request_id != self.origin.mux_request_id
            || receipt.inputs.len() != 2
            || receipt.inputs[0].fingerprint.bytes.as_ref() != Some(&self.video)
            || receipt.inputs[1].fingerprint.bytes.as_ref() != Some(&self.audio)
            || !receipt.determinants.iter().any(|determinant| {
                determinant.key == "motionwright-authored-projection"
                    && determinant.digest == self.origin.source_projection_sha256
            })
            || !receipt.determinants.iter().any(|determinant| {
                determinant.key == "native-mux-result"
                    && determinant.digest == self.origin.mux_result_sha256
            })
        {
            return Err(g::GraphError::Conflict);
        }
        Ok(provenance.asset)
    }

    fn record_bytes(
        &self,
        graph: &mut g::ProjectGraph,
        access: &g::ProjectAccess,
        owner: &Owner,
        base: &c::BaseStateSet,
        observed: ObservedBytes<'_>,
    ) -> g::Result<g::RevisionRecord> {
        let ObservedBytes {
            stable_id,
            resolver,
            label,
            bytes,
        } = observed;
        match graph.native_provenance_asset(access, &self.resource, stable_id) {
            Ok(_) => return Err(g::GraphError::Conflict),
            Err(g::GraphError::Denied) => {}
            Err(error) => return Err(error),
        }
        let asset = g::LogicalAssetId::new();
        graph.register(
            access,
            g::Asset {
                id: asset.clone(),
                resource_type: resolver.into(),
                label: label.into(),
                locator: Some(g::DurableLocator::Native {
                    resource: self.resource.clone(),
                    stable_id: stable_id.into(),
                    resolver: resolver.into(),
                    resolver_version: 1,
                }),
            },
        )?;
        let binding_generation = graph.inspect(access, &asset)?.binding_generation;
        let candidate = g::RevisionCandidate {
            version: g::SCHEMA_VERSION,
            asset: asset.clone(),
            fingerprint: g::Fingerprint {
                bytes: Some(bytes.clone()),
                projection: None,
            },
            equivalence: g::Equivalence::ExactBytes,
            observed_unix_ms: self.completed_unix_ms,
            binding_generation,
            observation: c::ObservationRef {
                id: format!("native-mux-{}", unique_id()),
                base: base.clone(),
                source: c::EvidenceSource::NativeApi,
                method: resolver.into(),
                method_version: 1,
                scope: vec![c::Address {
                    resource: self.resource.clone(),
                    logical_id: stable_id.into(),
                    property: "bytes".into(),
                }],
                artifact: Some(bytes.clone()),
                exhaustive: true,
            },
            coverage: g::Coverage::unknown(),
        };
        let adapter = g::RevisionAdapter::registered(
            self.resource.clone(),
            c::EvidenceSource::NativeApi,
            resolver.into(),
            1,
        )?;
        let admitted = adapter.admit(
            owner,
            graph.project_id(),
            &asset,
            binding_generation,
            candidate,
        )?;
        let record = admitted.record().clone();
        graph.accept_revision(access, admitted)?;
        Ok(record)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_the_two_consumed_media_revisions_once_and_reopens_the_master() {
        let dir = tempfile::tempdir().unwrap();
        // Unix requires the canonical spelling; on Windows canonicalize returns a
        // verbatim \\?\ path, which private data files reject by design.
        #[cfg(unix)]
        let base = std::fs::canonicalize(dir.path()).unwrap();
        #[cfg(not(unix))]
        let base = dir.path().to_path_buf();
        let graph_dir = base.join("graph");
        let project = g::ProjectId::new();
        let principal = PrincipalBinding::Named("mux-graph-test".into());
        let owner = Owner {
            session: "original-owner".into(),
            principal: principal.clone(),
        };
        let access = g::ProjectAccess::authorized(
            owner.clone(),
            project.clone(),
            None,
            true,
            Digest::of_bytes(b"grant"),
        )
        .unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let resource = format!("project:{}", uuid::Uuid::new_v4());
        let generation = uuid::Uuid::new_v4();
        let origin = MasterOrigin {
            schema: "motionwright.graph-master-origin/1".into(),
            stable_id: id,
            source_revision: "3".into(),
            source_projection_sha256: Digest::of_bytes(b"source revision 3"),
            mux_request_id: "a".repeat(32),
            mux_args_sha256: Digest::of_bytes(b"original arguments"),
            mux_result_sha256: Digest::of_bytes(b"original result"),
            artifact_sha256: Digest::of_bytes(b"master bytes"),
        };
        let mut mux = BoundMux::from_verified(
            Reconciliation {
                root: "workspace".into(),
                binding_ref: "mount".into(),
                resource,
                generation,
                revision: 9,
            },
            origin,
            crate::audit::VerifiedNativeMux {
                descriptor_sha256: "b".repeat(64),
                completed_unix_ms: 7,
                sealed_tools_sha256: Some("c".repeat(64)),
                media_inputs: Some(crate::audit::NativeMuxInputs {
                    video_sha256: "d".repeat(64),
                    audio_sha256: "e".repeat(64),
                }),
            },
            "original-provider".into(),
        )
        .unwrap();
        let mut store =
            g::GraphStore::open(&graph_dir, project.clone(), principal.clone(), false).unwrap();
        let output = store
            .transact(&access, |graph| mux.record(graph, &access, &owner))
            .unwrap();
        let snapshot = store.graph().unwrap().snapshot_revision();
        let again = store
            .transact(&access, |graph| mux.record(graph, &access, &owner))
            .unwrap();
        assert_eq!(again.latest_revision, output.latest_revision);
        assert_eq!(store.graph().unwrap().snapshot_revision(), snapshot);
        mux.origin.artifact_sha256 = Digest::of_bytes(b"another master");
        assert!(matches!(
            store.transact(&access, |graph| mux.record(graph, &access, &owner)),
            Err(g::GraphError::Conflict)
        ));
        assert_eq!(store.graph().unwrap().snapshot_revision(), snapshot);
        drop(store);
        let store =
            g::GraphStore::open(&graph_dir, project.clone(), principal.clone(), false).unwrap();
        let graph = store.graph().unwrap();
        let reopened = g::ProjectAccess::authorized(
            Owner {
                session: "new-owner-session".into(),
                principal,
            },
            project,
            None,
            false,
            Digest::of_bytes(b"grant"),
        )
        .unwrap();
        let visible = graph
            .provenance_scope(&reopened, "workspace", &[mux.resource.clone()].into())
            .unwrap();
        let without_mapping = graph
            .provenance_scope(&reopened, "workspace", &Default::default())
            .unwrap();
        assert!(matches!(
            graph.provenance(&without_mapping, &output.asset.id, 1),
            Err(g::GraphError::Denied)
        ));
        let state = graph
            .native_observed_state(&visible, &output.asset.id)
            .unwrap()
            .unwrap();
        assert_eq!(state.0, generation.to_string());
        assert_eq!(state.1, &c::Revision::Counter(3));
        assert_eq!(state.2.bytes, Some(Digest::of_bytes(b"master bytes")));
        let view = graph.provenance(&visible, &output.asset.id, 1).unwrap();
        assert!(view.asset.knowledge.requires_reconcile);
        assert!(
            view.reasons
                .contains(&g::ProvenanceReason::ObservationRequired)
        );
        let producer = view.producer.unwrap();
        assert_eq!(producer.inputs.len(), 2);
        assert_eq!(producer.inputs[0].fingerprint.bytes, Some(mux.video));
        assert_eq!(producer.inputs[1].fingerprint.bytes, Some(mux.audio));
        assert_eq!(producer.verification, c::Verdict::Unknown);
        assert!(!producer.coverage.complete);
    }

    #[cfg(unix)]
    #[test]
    fn master_store_refuses_a_non_private_directory_before_creating_a_database() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let graph_dir = dir.path().join("untrusted");
        std::fs::create_dir(&graph_dir).unwrap();
        std::fs::set_permissions(&graph_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(matches!(
            g::GraphStore::open(
                &graph_dir,
                g::ProjectId::new(),
                PrincipalBinding::Named("mux-graph-test".into()),
                false,
            ),
            Err(g::GraphError::Denied)
        ));
        assert!(!graph_dir.join("project.sqlite3").exists());
    }
}
