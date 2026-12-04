//! Session-scoped bindings to a real DriverHost mount and the exact Broker lease.
//! The returned path is evidence, never a safe local-write capability or project ACL.
use super::*;
use semwright_platform_api::launch::{MountClass, WorkspaceMountBinding};
use semwright_types::{ProviderMountPairRequirement, ProviderMountRequirements};

pub(super) type MountBindings = Vec<Arc<dyn WorkspaceMountBinding>>;
const VOICE_PROVIDER: &str = "driver:audio-analysis";
const VOICE_COMMAND: &str = "driver.audio-analysis.voice.align";
const VOICE_INPUT: &str = "analysis-input";
#[derive(Clone)]
pub(super) struct BoundProvider {
    pub(super) reference_id: String,
    pub(super) lease: Arc<ProviderLease>,
    pub(super) admission: ProviderMountReference,
    pub(super) parent_request_id: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BoundRequest {
    binding_ref: String,
    request: ExecuteRequest,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileObservationRequest {
    version: u32,
    name: String,
    #[serde(default)]
    require_execution: bool,
}
fn requested_voice_profile(args: &Value) -> Result<Option<ProfileObservationRequest>> {
    let Some(value) = args.get("profile") else {
        return Ok(None);
    };
    let profile: ProfileObservationRequest = serde_json::from_value(value.clone())?;
    if profile.version != 1 || profile.name != "voice-alignment" {
        return Err(Error::invalid("Unsupported provider observation profile"));
    }
    Ok(Some(profile))
}
pub(super) fn require_command_mount_profile(
    command: &str,
    bound: Option<&BoundProvider>,
) -> Result<()> {
    if command != VOICE_COMMAND {
        return Ok(());
    }
    // The caller may omit the observation profile when requesting an ordinary mount.
    // Voice alignment can use only the authenticated profile of its original input mount.
    if !bound.is_some_and(|bound| {
        bound.admission.backend == VOICE_PROVIDER
            && bound.admission.mount == VOICE_INPUT
            && bound
                .admission
                .profile_requirement
                .as_ref()
                .is_some_and(|profile| {
                    profile.contract_id() == "voice-alignment" && profile.version() == 1
                })
    }) {
        return Err(Error::new(
            ErrorCode::PolicyDenied,
            "Voice alignment requires an admitted profile on the analysis input mount",
        ));
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PairObservationRequest {
    version: u32,
    name: String,
}
fn requested_mount_pair(args: &Value) -> Result<bool> {
    let Some(value) = args.get("pair") else {
        return Ok(false);
    };
    let pair: PairObservationRequest = serde_json::from_value(value.clone())?;
    if pair.version != 1 || pair.name != "media-ro-output-rw" {
        return Err(Error::invalid("Unsupported provider workspace pair"));
    }
    Ok(true)
}
impl Broker {
    pub(super) fn validate_owner_workspace_bindings(&self, bindings: &MountBindings) -> Result<()> {
        let mut names = std::collections::BTreeSet::new();
        for binding in bindings {
            let mount = binding.mount();
            mount.validate()?;
            let grant = self
                .policy
                .config()
                .filesystem
                .iter()
                .find(|grant| grant.name == mount.logical_name)
                .ok_or_else(|| {
                    Error::new(
                        ErrorCode::PolicyDenied,
                        "Mounted workspace has no matching owner filesystem grant",
                    )
                })?;
            if mount.class != MountClass::Workspace
                || std::path::Path::new(&mount.logical_name)
                    .components()
                    .count()
                    != 1
                || !names.insert(&mount.logical_name)
                || grant.path != mount.source
                || !grant.read
                || (!mount.read_only && !grant.write)
            {
                return Err(Error::new(
                    ErrorCode::PolicyDenied,
                    "Mounted workspace does not match its owner filesystem grant",
                ));
            }
            binding.validate_current()?;
        }
        Ok(())
    }
    fn require_mount_read_policy(&self, root: &str) -> Result<()> {
        // Reuse the canonical capability/explicit-deny evaluation. A platform fact is not policy.
        let descriptor = self.describe("providers.mount.observe")?;
        self.policy
            .enforce(&descriptor, &json!({"root":root}), None)?;
        Ok(())
    }
    fn mount_binding(
        &self,
        lease: &Arc<ProviderLease>,
        root: &str,
    ) -> Result<Arc<dyn WorkspaceMountBinding>> {
        if !lease.active()
            || lease.binding_epoch.is_cancelled()
            || !self
                .provider(&lease.identity.id)
                .is_some_and(|current| Arc::ptr_eq(&current, lease))
        {
            return Err(Error::new(
                ErrorCode::StaleReference,
                "Provider mount binding belongs to an inactive or replaced generation",
            ));
        }
        self.require_mount_read_policy(root)?;
        let bindings = lease.workspace_mounts.as_ref().map_err(Clone::clone)?;
        let binding = bindings
            .iter()
            .find(|binding| binding.mount().logical_name == root)
            .cloned()
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::PermissionDenied,
                    "The selected provider has no authenticated mount for this logical root",
                )
            })?;
        binding.validate_current().map_err(|_| {
            Error::new(
                ErrorCode::StaleReference,
                "Mounted root instance cannot be revalidated",
            )
        })?;
        if !lease.active()
            || lease.binding_epoch.is_cancelled()
            || !self
                .provider(&lease.identity.id)
                .is_some_and(|current| Arc::ptr_eq(&current, lease))
        {
            return Err(Error::new(
                ErrorCode::StaleReference,
                "Provider generation changed while resolving its mount",
            ));
        }
        Ok(binding)
    }
    fn capture_mount_pair(
        &self,
        lease: &Arc<ProviderLease>,
        expected: Option<&ProviderMountPairRequirement>,
    ) -> Result<(ProviderMountPairRequirement, Value)> {
        // Both capsules come from this ONE immutable lease. A pair of JSON
        // provider names, paths or connection strings can never supply them.
        let media = self.mount_binding(lease, "media")?;
        let output = self.mount_binding(lease, "output")?;
        let source = media.mount();
        let destination = output.mount();
        if source.class != MountClass::Workspace
            || destination.class != MountClass::Workspace
            || !source.read_only
            || source.execute
            || destination.read_only
            || destination.execute
            || source.source.starts_with(&destination.source)
            || destination.source.starts_with(&source.source)
        {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Workspace pair requires distinct native directories and separate MediaRO/OutputRW declared paths",
            ));
        }
        let pair = ProviderMountPairRequirement::media_ro_output_rw_v1_from_core(
            media.root_instance_identity()?,
            output.root_instance_identity()?,
        )?;
        if expected.is_some_and(|expected| expected != &pair) {
            return Err(Error::new(
                ErrorCode::StaleReference,
                "Workspace pair directory instance changed",
            ));
        }
        // Bracket the two observations with the existing current-path, process
        // and exact catalog-lease checks. Retaining these Arcs is not a lock.
        let current_media = self.mount_binding(lease, "media")?;
        let current_output = self.mount_binding(lease, "output")?;
        if !Arc::ptr_eq(&media, &current_media)
            || !Arc::ptr_eq(&output, &current_output)
            || current_media.root_instance_identity()? != pair.media_instance_identity()
            || current_output.root_instance_identity()? != pair.output_instance_identity()
        {
            return Err(Error::new(
                ErrorCode::StaleReference,
                "Workspace pair changed during capture",
            ));
        }
        let view = json!({
            "version":pair.version(),"name":pair.contract_id(),
            "media":{"root":source.logical_name,"path":source.source,"read":true,
                "write":false,"execute":false,"instance_identity":pair.media_instance_identity()},
            "output":{"root":destination.logical_name,"path":destination.source,"read":true,
                "write":true,"execute":false,"instance_identity":pair.output_instance_identity()}
        });
        Ok((pair, view))
    }
    fn check_bound_pair(
        &self,
        lease: &Arc<ProviderLease>,
        reference: &ProviderMountReference,
        require_admission: bool,
    ) -> Result<Option<Value>> {
        let Some(expected) = &reference.pair_requirement else {
            return Ok(None);
        };
        if reference.mount != "media" {
            return Err(Error::new(
                ErrorCode::StaleReference,
                "Workspace pair lost its primary root",
            ));
        }
        if require_admission && !lease.operation_gate.accepting_admissions()? {
            return Err(Error::new(
                ErrorCode::StaleReference,
                "Workspace pair lease is closing",
            ));
        }
        let (_, view) = self.capture_mount_pair(lease, Some(expected))?;
        if require_admission && !lease.operation_gate.accepting_admissions()? {
            return Err(Error::new(
                ErrorCode::StaleReference,
                "Workspace pair lease closed during observation",
            ));
        }
        Ok(Some(view))
    }
    pub(super) fn observe_provider_mount(&self, session: &str, args: &Value) -> Result<Value> {
        let route = arg_str(args, "provider")?;
        let root = arg_str(args, "root")?;
        if let Some(reference_id) = args.get("binding_ref") {
            if args.get("profile").is_some() || args.get("pair").is_some() {
                return Err(Error::invalid(
                    "Original-reference revalidation cannot select new requirements",
                ));
            }
            let reference_id = reference_id
                .as_str()
                .ok_or_else(|| Error::invalid("Binding reference must be a string"))?;
            let bound = self.resolve_bound_provider(session, reference_id)?;
            if route != bound.admission.backend || root != bound.admission.mount {
                return Err(Error::new(
                    ErrorCode::PolicyDenied,
                    "Revalidation assertions differ from the original mount reference",
                ));
            }
            // No insertion, TTL renewal or requirement replacement occurs.
            return self.provider_mount_observation(session, &bound);
        }
        let requested_profile = requested_voice_profile(args)?;
        let require_execution = requested_profile
            .as_ref()
            .is_some_and(|profile| profile.require_execution);
        if require_execution && (route != VOICE_PROVIDER || root != VOICE_INPUT) {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Voice alignment execution requires the original analysis input mount",
            ));
        }
        let requested_pair = requested_mount_pair(args)?;
        if requested_pair && root != "media" {
            return Err(Error::invalid("Workspace pair primary root must be media"));
        }
        let lease = self.provider(route).ok_or_else(|| {
            Error::new(ErrorCode::NotFound, "Requested provider is not connected")
        })?;
        let mount = self.mount_binding(&lease, root)?;
        // Resolve facts before allocating the ordinary bounded reference slot.
        let profile_requirement = if requested_profile.is_some() {
            let capture = lease.profile_observation.as_ref().ok_or_else(|| {
                Error::new(
                    ErrorCode::Unsupported,
                    "This provider has no retained Host profile observation",
                )
            })?;
            capture.observe_voice_alignment(&lease.identity, root)?;
            if require_execution {
                let mount = mount.mount();
                if !mount.read_only || mount.execute {
                    return Err(Error::new(
                        ErrorCode::PolicyDenied,
                        "The alignment input mount must be read-only and non-executable",
                    ));
                }
                if !lease.operation_gate.accepting_admissions()? {
                    return Err(Error::new(
                        ErrorCode::StaleReference,
                        "The original alignment provider is closing",
                    ));
                }
                capture.require_execution_readiness()?;
            }
            Some(capture.requirement())
        } else {
            None
        };
        let voice_registration = if require_execution {
            Some(self.voice_execution_registration(&lease)?)
        } else {
            None
        };
        let pair_requirement = if requested_pair {
            if !lease.operation_gate.accepting_admissions()? {
                return Err(Error::new(
                    ErrorCode::StaleReference,
                    "Workspace pair lease is closing",
                ));
            }
            Some(self.capture_mount_pair(&lease, None)?.0)
        } else {
            None
        };
        let reference_id = self
            .references
            .lock()
            .map_err(|_| Error::new(ErrorCode::Internal, "Reference store lock poisoned"))?
            .insert_provider_mount_with_requirements(
                session,
                route,
                &lease.connection,
                lease.generation,
                root,
                ProviderMountRequirements {
                    profile: profile_requirement,
                    pair: pair_requirement,
                },
            )?;
        let bound = self.resolve_bound_provider(session, &reference_id)?;
        if require_execution {
            self.check_bound_provider(session, &bound, Some(&lease))?;
        } else {
            self.check_bound_provider_observation(session, &bound, Some(&lease))?;
        }
        let mut observed = self.provider_mount_observation(session, &bound)?;
        if let Some(registration) = voice_registration {
            if registration != self.voice_execution_registration(&lease)? {
                return Err(Error::new(
                    ErrorCode::StaleReference,
                    "The voice alignment registration changed before the binding was returned",
                ));
            }
            let result = observed
                .as_object_mut()
                .ok_or_else(|| Error::invalid("Voice mount observation is malformed"))?;
            result.remove("profile");
            result.insert("voice_execution".into(), registration);
        }
        Ok(observed)
    }

    fn voice_execution_registration(&self, lease: &Arc<ProviderLease>) -> Result<Value> {
        let invocation = self.invocation(VOICE_COMMAND)?;
        let capability = invocation.capability;
        let capture = lease.profile_observation.as_ref().ok_or_else(|| {
            Error::new(
                ErrorCode::StaleReference,
                "Voice alignment has no retained Host capture",
            )
        })?;
        if !lease.active()
            || !lease.supports(VOICE_COMMAND)
            || !invocation
                .dynamic_provider
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, lease))
            || capability.metadata.provider != VOICE_PROVIDER
            || capability.metadata.source != SourceKind::Driver
        {
            return Err(Error::new(
                ErrorCode::StaleReference,
                "Voice alignment registration changed",
            ));
        }
        Ok(json!({
            "command": VOICE_COMMAND,
            "capsule_sha256": hex::encode(capture.requirement().capsule_sha256()),
            "descriptor_sha256": capability.metadata.descriptor_sha256,
            "provider_version": capability.metadata.source_version,
            "capability_version": capability.descriptor.version,
            "catalog_revision": capability.revision,
        }))
    }

    /// The caller must hold a real session-scoped mount reference AND an
    /// explicit providers.release_bound policy grant. No provider name/path
    /// alone authorizes shutdown, and the exact lease identity survives the
    /// await boundary in remove_provider_with_expected_lease.
    pub(super) async fn release_bound_provider(
        &self,
        session: &str,
        args: &Value,
    ) -> Result<Value> {
        let route = arg_str(args, "provider")?;
        let root = arg_str(args, "root")?;
        let reference = arg_str(args, "binding_ref")?;
        let bound = self.resolve_bound_provider(session, reference)?;
        if bound.admission.backend != route || bound.admission.mount != root {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Provider release does not match the original session mount",
            ));
        }
        if bound.lease.identity.kind != SourceKind::Driver {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Bound provider release is restricted to external drivers",
            ));
        }
        self.check_bound_provider(session, &bound, Some(&bound.lease))?;
        self.require_mount_read_policy(root)?;
        let provider = bound.lease.identity.id.clone();
        let connection = bound.lease.connection.clone();
        let generation = bound.lease.generation;
        let binding_ref = bound.reference_id.clone();
        let catalog_revision = self
            .remove_provider_with_expected_lease(&provider, Some(&bound.lease), true)
            .await?;
        Ok(json!({
            "provider": provider,
            "connection": connection,
            "provider_generation": generation,
            "binding_ref": binding_ref,
            "catalog_revision": catalog_revision,
            "lease_shutdown_completed": true,
            "native_process_closure_inferred": false
        }))
    }

    fn provider_mount_observation(&self, session: &str, bound: &BoundProvider) -> Result<Value> {
        let lease = &bound.lease;
        // Factual observation may report unavailable execution. All dispatch callers
        // use check_bound_provider, which also enforces the stored requirement.
        self.check_bound_provider_observation(session, bound, Some(lease))?;
        let binding = self.mount_binding(lease, &bound.admission.mount)?;
        let pair_view = self.check_bound_pair(lease, &bound.admission, true)?;
        let profile_view = if bound.admission.profile_requirement.is_some() {
            let capture = lease.profile_observation.as_ref().ok_or_else(|| {
                Error::new(
                    ErrorCode::StaleReference,
                    "Bound provider lost its retained profile capture",
                )
            })?;
            Some(capture.observe_voice_alignment(&lease.identity, &bound.admission.mount)?)
        } else {
            None
        };
        let reference = self
            .references
            .lock()
            .map_err(|_| Error::new(ErrorCode::Internal, "Reference store lock poisoned"))?
            .get_provider_mount(&bound.reference_id, session)?;
        let mount = binding.mount();
        let mut result = json!({
            "binding_ref": bound.reference_id,
            "provider": lease.identity.id,
            "provider_generation": lease.generation,
            "connection": lease.connection,
            "mount": {"root":mount.logical_name,"path":mount.source,
                "read":true,"write":!mount.read_only,"execute":mount.execute},
            "admission_ttl_ms": reference.expires.saturating_duration_since(Instant::now())
                .as_millis().min(u64::MAX as u128) as u64,
        });
        if let Some(profile) = profile_view {
            result
                .as_object_mut()
                .expect("mount observation is an object")
                .insert("profile".into(), profile);
        }
        if let Some(pair) = pair_view {
            result["pair"] = pair;
        }
        self.check_bound_provider_observation(session, bound, Some(lease))?;
        Ok(result)
    }
    fn check_bound_profile(
        lease: &Arc<ProviderLease>,
        reference: &ProviderMountReference,
    ) -> Result<()> {
        if let Some(requirement) = &reference.profile_requirement {
            let capture = lease.profile_observation.as_ref().ok_or_else(|| {
                Error::new(
                    ErrorCode::StaleReference,
                    "Bound provider lost its retained profile capture",
                )
            })?;
            capture
                .check_profile_admission(&lease.identity, &reference.mount, requirement)
                .map_err(|_| {
                    Error::new(
                        ErrorCode::StaleReference,
                        "Bound profile capture no longer matches its admission",
                    )
                })?;
        }
        Ok(())
    }
    pub(super) fn resolve_bound_provider(
        &self,
        session: &str,
        reference_id: &str,
    ) -> Result<BoundProvider> {
        // Drop the store lock before consulting the catalog or validating native root identity.
        let reference = self
            .references
            .lock()
            .map_err(|_| Error::new(ErrorCode::Internal, "Reference store lock poisoned"))?
            .get_provider_mount(reference_id, session)?;
        let lease = self
            .provider(&reference.backend)
            .ok_or_else(|| Error::new(ErrorCode::StaleReference, "Bound provider disappeared"))?;
        if lease.connection != reference.connection || lease.generation != reference.generation {
            return Err(Error::new(
                ErrorCode::StaleReference,
                "Provider connection or generation no longer matches the binding",
            ));
        }
        self.mount_binding(&lease, &reference.mount)?;
        Self::check_bound_profile(&lease, &reference)?;
        self.check_bound_pair(&lease, &reference, true)?;
        Ok(BoundProvider {
            reference_id: reference_id.into(),
            lease,
            admission: reference,
            parent_request_id: None,
        })
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn resolve_bound_provider_for_owner_operation_test(
        &self,
        session: &str,
        reference_id: &str,
    ) -> Result<BoundProvider> {
        self.resolve_bound_provider(session, reference_id)
    }

    pub(super) fn check_bound_provider(
        &self,
        session: &str,
        expected: &BoundProvider,
        selected: Option<&Arc<ProviderLease>>,
    ) -> Result<()> {
        self.check_bound_provider_observation(session, expected, selected)?;
        if expected.admission.profile_requirement.is_some() {
            // The immutable lease already retains the exact capsule Arc. The caller
            // cannot omit or downgrade the requirement in providers.execute_bound.
            expected
                .lease
                .profile_observation
                .as_ref()
                .ok_or_else(|| {
                    Error::new(
                        ErrorCode::StaleReference,
                        "Bound provider lost its retained profile capture",
                    )
                })?
                .require_execution_readiness()?;
        }
        Ok(())
    }
    fn check_bound_provider_observation(
        &self,
        session: &str,
        expected: &BoundProvider,
        selected: Option<&Arc<ProviderLease>>,
    ) -> Result<()> {
        // Re-read the typed reference on every fence: revoke_session, TTL and invalidation
        // remain effective even if a provider itself did not disconnect.
        let current = self.resolve_bound_provider(session, &expected.reference_id)?;
        if !current.admission.same_admission(&expected.admission)
            || expected.admission.is_revoked()
            || !Arc::ptr_eq(&current.lease, &expected.lease)
            || selected.is_none_or(|selected| !Arc::ptr_eq(selected, &current.lease))
        {
            return Err(Error::new(
                ErrorCode::StaleReference,
                "Bound operation selected another provider lease",
            ));
        }
        Ok(())
    }
    /// Successful completion may outlive admission TTL; all other authority fences remain.
    pub(super) fn check_bound_completion(
        &self,
        session: &str,
        expected: &BoundProvider,
        selected: Option<&Arc<ProviderLease>>,
    ) -> Result<bool> {
        let record = self
            .references
            .lock()
            .map_err(|_| Error::new(ErrorCode::Internal, "Reference store lock poisoned"))?
            .get_provider_mount_for_completion(&expected.reference_id, session)?;
        if expected.admission.is_revoked() || !record.same_admission(&expected.admission) {
            return Err(Error::new(
                ErrorCode::StaleReference,
                "Bound admission was revoked or replaced",
            ));
        }
        let current = self
            .provider(&record.backend)
            .ok_or_else(|| Error::new(ErrorCode::StaleReference, "Bound provider disappeared"))?;
        if current.connection != record.connection
            || current.generation != record.generation
            || !Arc::ptr_eq(&current, &expected.lease)
            || selected.is_none_or(|selected| !Arc::ptr_eq(selected, &current))
        {
            return Err(Error::new(
                ErrorCode::StaleReference,
                "Bound completion selected another lease",
            ));
        }
        self.mount_binding(&current, &record.mount)?;
        // Arc::ptr_eq above retains the same immutable lease and therefore the
        // same Host capsule Arc; independently revalidate its typed requirement.
        Self::check_bound_profile(&current, &record)?;
        self.check_bound_pair(&current, &record, false)?;
        if expected.admission.is_revoked() {
            return Err(Error::new(
                ErrorCode::StaleReference,
                "Bound admission was revoked during completion",
            ));
        }
        Ok(record.expires > Instant::now()
            && (record.pair_requirement.is_none()
                || current.operation_gate.accepting_admissions()?))
    }
    pub(super) async fn execute_provider_bound(
        self: &Arc<Self>,
        session: &str,
        outer_request_id: &str,
        outer: &ExecuteRequest,
        cancellation: CancellationToken,
        audit: &mut audit::Scope,
    ) -> Result<Value> {
        // Audit's canonical request identity is 32 hexadecimal characters. Require this
        // for the new wrapper so every uncertain child outcome has an exact parent link.
        if outer_request_id.len() != 32 || !outer_request_id.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(Error::invalid(
                "Bound transport requires a canonical request identifier",
            ));
        }
        let args: BoundRequest = serde_json::from_value(outer.args.clone())?;
        if outer
            .backend
            .as_deref()
            .is_some_and(|value| value != "core")
            || outer.dry_run != args.request.dry_run
        {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Bound transport cannot change route or nested dry-run semantics",
            ));
        }
        let invocation = self.invocation(&args.request.command)?;
        let selected = invocation.dynamic_provider.as_ref().ok_or_else(|| {
            Error::new(
                ErrorCode::PolicyDenied,
                "A mount binding may execute only a direct command of its provider",
            )
        })?;
        if invocation.capability.metadata.source != SourceKind::Driver {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Only direct DriverHost commands can use a workspace binding",
            ));
        }
        invocation.capability.validate_input(&args.request.args)?;
        // Public classification stays conservative Mutating/NonIdempotent. At execution
        // time this trusted dispatch has resolved the actual command, so its actual risk
        // determines confirmation. Wrapper capability denial is still independently enforced.
        let mut transport = self.describe("providers.execute_bound")?;
        transport.risk = invocation.capability.descriptor.risk;
        transport.interactive_consent = invocation.capability.descriptor.interactive_consent;
        let app = invocation.capability.metadata.app.as_deref();
        let outer_confirmation = self.policy.enforce(&transport, &outer.args, app)?;
        let nested_confirmation =
            self.policy
                .enforce(&invocation.capability.descriptor, &args.request.args, app)?;
        if outer_confirmation && !nested_confirmation {
            return Err(Error::new(
                ErrorCode::ConsentRequired,
                "Bound transport confirmation is not covered by the actual command",
            ));
        }
        audit.decision(if outer_confirmation {
            "require_confirmation"
        } else {
            "allow"
        });
        let bound = self.resolve_bound_provider(session, &args.binding_ref)?;
        if args
            .request
            .backend
            .as_deref()
            .is_some_and(|route| route != bound.lease.identity.id)
        {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Bound command cannot select another execution route",
            ));
        }
        self.check_bound_provider(session, &bound, Some(selected))?;
        let protected_read =
            selected.native_read_scope_required && !invocation.capability.descriptor.risk.mutates();
        // Keep the actual descriptor/arguments only for the final read fence;
        // they cannot supply a grant and are never re-executed.
        let read_completion_input = protected_read.then(|| {
            (
                invocation.capability.descriptor.clone(),
                args.request.args.clone(),
                Context {
                    session: session.into(),
                    request_id: outer_request_id.into(),
                    cancellation: cancellation.child_token(),
                },
            )
        });
        let mut child_bound = bound.clone();
        child_bound.parent_request_id = Some(outer_request_id.into());
        let nested = Box::pin(self.clone().execute_inner(
            session.into(),
            unique_id(),
            args.request,
            cancellation,
            Some(child_bound),
        ))
        .await;
        if !nested.ok {
            // Original typed outcome is preserved; canonical child audit retains correlation.
            return Err(nested.error.unwrap_or_else(|| {
                Error::new(
                    ErrorCode::BackendFailed,
                    "Bound command returned failure without a typed outcome",
                )
                .uncertain()
            }));
        }
        #[cfg(all(test, target_os = "linux"))]
        if protected_read || bound.admission.pair_requirement.is_some() {
            self.native_bound_read_completion_checkpoint().await?;
        }
        // execute_inner includes audit persistence. Recheck protected disclosure
        // after that real await with the SAME original binding and current real
        // ProjectAccess, preserving the general historical mutation behavior.
        let read_completion = if let Some((descriptor, arguments, context)) = &read_completion_input
        {
            let reference = self.resolve_reference(session, arguments)?;
            let secondary = self.resolve_reference_field(session, arguments, "target_ref")?;
            let admission = crate::native_reads::NativeReadAdmission::admit(
                self,
                context,
                descriptor,
                arguments,
                Some(&bound.lease),
                Some(&bound),
                (reference.as_ref(), secondary.as_ref()),
            )?
            .ok_or_else(|| Error::new(ErrorCode::PolicyDenied, "Native resource access denied"))?;
            admission.check(self, context, true)?;
            Some(admission)
        } else {
            None
        };
        let completion_error = || {
            if protected_read {
                Error::new(ErrorCode::PolicyDenied, "Native resource access denied")
            } else {
                Error::new(
                    ErrorCode::StaleReference,
                    "Bound result is historical; admission changed during completion",
                )
                .uncertain()
            }
        };
        let mut admission_current = self
            .check_bound_completion(session, &bound, Some(&bound.lease))
            .map_err(|_| completion_error())?;
        if protected_read && !admission_current {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Native resource access denied",
            ));
        }
        if outer_confirmation && !nested.execution.dry_run {
            audit.decision("allow_after_confirmation");
        }
        // This view is regenerated from BOTH original native capsules and
        // compared to the immutable requirement; caller JSON is never echoed
        // as pair evidence. A completed result does not grant later local IO.
        let pair_view = self
            .check_bound_pair(&bound.lease, &bound.admission, false)
            .map_err(|_| completion_error())?;
        let admission_state = |current: bool| {
            if current {
                "current"
            } else if bound.admission.pair_requirement.is_some()
                && bound.admission.expires > Instant::now()
            {
                "closing"
            } else {
                "expired"
            }
        };
        let mut output = json!({"binding_ref":args.binding_ref,"result":nested,
            "admission_current":admission_current,
            "admission_state":admission_state(admission_current)});
        if let Some(pair) = pair_view {
            output["pair"] = pair;
        }
        let bytes = serde_json::to_vec(&output).map_err(|error| Error::from(error).uncertain())?;
        if bytes.len() > MAX_FRAME - 8192 {
            return Err(Error::new(
                ErrorCode::ResourceExhausted,
                "Bound result exceeds the broker frame budget",
            )
            .uncertain());
        }
        if let (Some(admission), Some((_, _, context))) = (&read_completion, &read_completion_input)
        {
            admission.check(self, context, true)?;
        }
        if bound.admission.pair_requirement.is_some() {
            let final_current = self
                .check_bound_completion(session, &bound, Some(&bound.lease))
                .map_err(|_| completion_error())?;
            admission_current = admission_current && final_current;
            if protected_read && !admission_current {
                return Err(completion_error());
            }
            output["admission_current"] = json!(admission_current);
            output["admission_state"] = json!(admission_state(admission_current));
        }
        Ok(output)
    }
}

#[cfg(test)]
#[path = "provider_mounts_tests.rs"]
mod tests;
