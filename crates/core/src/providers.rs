//! The registry and provider leases commit together. No catalog lock crosses an await.
use super::*;
use crate::provider_mounts::MountBindings;
use semwright_backend_api::{NativeProvider, Provider, ProviderSignal};
use semwright_registry::{CapabilitySnapshot, Metadata};
use std::ops::{Deref, DerefMut};

#[derive(Clone)]
pub(super) struct ProviderCatalog {
    pub registry: Registry,
    pub providers: BTreeMap<String, Arc<ProviderLease>>,
}
impl Deref for ProviderCatalog {
    type Target = Registry;
    fn deref(&self) -> &Registry {
        &self.registry
    }
}
impl DerefMut for ProviderCatalog {
    fn deref_mut(&mut self) -> &mut Registry {
        &mut self.registry
    }
}
pub(super) struct ProviderLease {
    pub provider: Arc<dyn Provider>,
    pub host_driver: Option<Arc<semwright_driver_host::DriverProvider>>,
    pub identity: ProviderIdentity,
    pub generation: u64,
    pub connection: String,
    pub lifetime: CancellationToken,
    pub epoch: CancellationToken,
    pub binding_epoch: CancellationToken,
    pub operation_gate: Arc<crate::operation_permits::OperationGate>,
    pub native_read_scope_required: bool,
    pub workspace_mounts: Result<MountBindings>,
    pub profile_observation: Option<Arc<semwright_driver_host::HostProfileObservation>>,
    /// Set once removal starts. Removal waits for shutdown and drain with the entry still
    /// registered; recovery must not relaunch a driver the owner is removing.
    pub removing: std::sync::atomic::AtomicBool,
}
impl Deref for ProviderLease {
    type Target = dyn Provider;
    fn deref(&self) -> &Self::Target {
        self.provider.as_ref()
    }
}
impl ProviderLease {
    pub fn removing(&self) -> bool {
        self.removing.load(std::sync::atomic::Ordering::SeqCst)
    }
    pub fn active(&self) -> bool {
        !self.lifetime.is_cancelled()
            && !self.epoch.is_cancelled()
            && self
                .provider
                .closed()
                .is_none_or(|closed| !closed.is_cancelled())
            && self.provider.identity() == &self.identity
    }
    /// Why `active` or `supports` refuses a command, in fixed words. It names no process, path or
    /// session, and what an earlier command did stays unknown.
    pub fn inactive_error(&self) -> Error {
        let reason = if self
            .provider
            .closed()
            .is_some_and(|closed| closed.is_cancelled())
        {
            "the connection to it ended"
        } else if self.lifetime.is_cancelled() {
            "it was disconnected, removed or replaced"
        } else if self.epoch.is_cancelled() {
            "its capabilities were refreshed or withdrawn"
        } else if self.provider.identity() != &self.identity {
            "its identity changed"
        } else {
            "it no longer offers this command"
        };
        Error::unavailable(format!(
            "Provider capability generation is inactive: {reason}"
        ))
    }
}
pub(super) struct Invocation {
    pub capability: CapabilitySnapshot,
    pub dynamic_provider: Option<Arc<ProviderLease>>,
}
impl ProviderCatalog {
    pub fn bootstrap(
        registry: Registry,
        backends: BTreeMap<String, Arc<dyn Backend>>,
        stop: &CancellationToken,
    ) -> Self {
        let mut providers = BTreeMap::new();
        for (name, backend) in backends {
            // These are explicit trusted composition-root identities, not command-prefix inference.
            let (id, app) = match name.as_str() {
                "blender" => (
                    "blender-native".to_owned(),
                    Some("org.blender.Blender".to_owned()),
                ),
                "chromium" => (
                    "browser-cdp".to_owned(),
                    Some("org.semwright.Chromium".to_owned()),
                ),
                "fake" => ("fixture-desktop".to_owned(), None),
                other => (format!("linux-{other}"), None),
            };
            let identity = ProviderIdentity {
                id,
                kind: SourceKind::Builtin,
                version: env!("CARGO_PKG_VERSION").into(),
                namespace: String::new(),
                application: app,
                origin: "semwright-compiled-provider".into(),
            };
            let capabilities = registry
                .all()
                .filter(|d| {
                    backend.supports(&d.name) && (d.backends.contains(&name) || name == "fake")
                })
                .cloned()
                .map(Into::into)
                .collect();
            let provider: Arc<dyn Provider> =
                Arc::new(NativeProvider::new(backend, identity.clone(), capabilities));
            let lifetime = stop.child_token();
            let epoch = lifetime.child_token();
            providers.insert(
                name,
                Arc::new(ProviderLease {
                    provider,
                    host_driver: None,
                    identity,
                    generation: 0,
                    connection: unique_id(),
                    lifetime,
                    binding_epoch: epoch.child_token(),
                    operation_gate: Arc::new(crate::operation_permits::OperationGate::default()),
                    native_read_scope_required: false,
                    epoch,
                    profile_observation: None,
                    removing: Default::default(),
                    workspace_mounts: Err(Error::new(
                        ErrorCode::Unsupported,
                        "This provider was not registered by DriverHost",
                    )),
                }),
            );
        }
        Self {
            registry,
            providers,
        }
    }
}
impl Broker {
    pub fn catalog_revision(&self) -> Result<u64> {
        Ok(self
            .registry
            .read()
            .map_err(|_| Error::new(ErrorCode::Internal, "Catalog lock poisoned"))?
            .revision())
    }
    pub(super) fn invocation(&self, name: &str) -> Result<Invocation> {
        let catalog = self
            .registry
            .read()
            .map_err(|_| Error::new(ErrorCode::Internal, "Catalog lock poisoned"))?;
        let capability = catalog.snapshot(name)?;
        let dynamic_provider = if !matches!(
            capability.metadata.source,
            SourceKind::Builtin | SourceKind::Recipe
        ) && capability.descriptor.backends != ["plugin"]
        {
            Some(
                catalog
                    .providers
                    .get(&capability.metadata.provider)
                    .cloned()
                    .ok_or_else(|| Error::unavailable("Capability provider is not installed"))?,
            )
        } else {
            None
        };
        Ok(Invocation {
            capability,
            dynamic_provider,
        })
    }
    pub(super) fn provider(&self, route: &str) -> Option<Arc<ProviderLease>> {
        self.registry.read().ok()?.providers.get(route).cloned()
    }
    pub(super) fn providers(&self) -> Vec<Arc<ProviderLease>> {
        self.registry
            .read()
            .map(|c| c.providers.values().cloned().collect())
            .unwrap_or_default()
    }
    pub fn provider_status(&self) -> Result<Value> {
        let catalog = self
            .registry
            .read()
            .map_err(|_| Error::new(ErrorCode::Internal, "Catalog lock poisoned"))?;
        let rows: Vec<_> = catalog.providers.iter().map(|(route, lease)| {
            let features = lease.interfaces();
            json!({"identity":lease.identity,"route":route,"generation":lease.generation,"connected":lease.active(),
                "interfaces":{"dynamic_capabilities":features.dynamic_capabilities,"cancellation":features.cooperative_cancellation,
                    "events":features.events,"progress":features.progress,"artifacts":features.artifacts,"health":features.health}})
        }).collect();
        Ok(
            json!({"providers":rows,"revision":catalog.revision(),"registration":"owner configuration only"}),
        )
    }
    async fn provider_catalog(
        provider: &Arc<dyn Provider>,
        identity: &ProviderIdentity,
    ) -> Result<Vec<(CommandDescriptor, Metadata)>> {
        let capabilities = tokio::time::timeout(Duration::from_secs(10), provider.capabilities())
            .await
            .map_err(|_| {
                Error::new(
                    ErrorCode::Timeout,
                    "Provider capability enumeration timed out",
                )
            })??;
        if provider.identity() != identity || provider.name() != identity.id {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Provider identity changed during enumeration",
            ));
        }
        if capabilities.len() > 2048 {
            return Err(Error::new(
                ErrorCode::ResourceExhausted,
                "Provider catalog exceeds its capability limit",
            ));
        }
        let mut rows = Vec::with_capacity(capabilities.len());
        for capability in capabilities {
            if !provider.supports(&capability.descriptor.name) {
                return Err(Error::invalid(
                    "Provider enumerated an unsupported operation",
                ));
            }
            let mut metadata = Metadata::for_provider(identity);
            metadata.aliases = capability.aliases;
            metadata.tags = capability.tags;
            metadata.object_types = capability.object_types;
            rows.push((capability.descriptor, metadata));
        }
        Ok(rows)
    }
    /// Owner-loaded bootstrap only. This is not an unauthenticated wire registration API.
    pub async fn mount_provider(self: &Arc<Self>, provider: Arc<dyn Provider>) -> Result<u64> {
        self.mount_provider_with_workspace(
            provider,
            Err(Error::new(
                ErrorCode::Unsupported,
                "This provider was not registered by DriverHost",
            )),
        )
        .await
    }
    /// Owner bootstrap only. The concrete DriverProvider cannot be deserialized or supplied
    /// by an external provider; its captured bindings belong to this same Arc instance.
    pub async fn mount_driver_provider(
        self: &Arc<Self>,
        provider: Arc<semwright_driver_host::DriverProvider>,
    ) -> Result<u64> {
        let bindings = provider.workspace_mount_bindings();
        let profile = provider.profile_observation();
        self.mount_provider_with_workspace_and_profile(
            provider.clone(),
            bindings,
            profile,
            Some(provider),
        )
        .await
    }
    pub(super) async fn mount_provider_with_workspace(
        self: &Arc<Self>,
        provider: Arc<dyn Provider>,
        workspace_mounts: Result<MountBindings>,
    ) -> Result<u64> {
        self.mount_provider_with_workspace_and_profile(provider, workspace_mounts, None, None)
            .await
    }
    async fn mount_provider_with_workspace_and_profile(
        self: &Arc<Self>,
        provider: Arc<dyn Provider>,
        workspace_mounts: Result<MountBindings>,
        profile_observation: Option<Arc<semwright_driver_host::HostProfileObservation>>,
        host_driver: Option<Arc<semwright_driver_host::DriverProvider>>,
    ) -> Result<u64> {
        let workspace_mounts = workspace_mounts.and_then(|bindings| {
            self.validate_owner_workspace_bindings(&bindings)
                .map(|()| bindings)
        });
        if self.fake {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Fake mode cannot connect dynamic application providers",
            ));
        }
        if self.runtime_stop.is_cancelled() {
            return Err(Error::unavailable("Broker is shutting down"));
        }
        let identity = provider.identity().clone();
        identity.validate_external()?;
        if provider.name() != identity.id {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Dynamic route must match its provider ID",
            ));
        }
        let signals = provider.events();
        let closed = provider.closed();
        let rows = Self::provider_catalog(&provider, &identity).await?;
        let native_read_scope_required =
            crate::native_reads::validate_provider_contract(&self.policy, &identity, &rows, false)?;
        let mut candidate = self
            .registry
            .read()
            .map_err(|_| Error::new(ErrorCode::Internal, "Catalog lock poisoned"))?
            .clone();
        if candidate.providers.contains_key(&identity.id) {
            return Err(Error::new(
                ErrorCode::Conflict,
                "Provider ID is already connected",
            ));
        }
        if candidate.providers.len() >= 64 {
            return Err(Error::new(
                ErrorCode::ResourceExhausted,
                "Provider connection limit reached",
            ));
        }
        let expected = candidate.revision();
        let compile_identity = identity.clone();
        let mut candidate = tokio::task::spawn_blocking(move || -> Result<ProviderCatalog> {
            candidate.replace_provider_catalog(&compile_identity, rows, expected, false)?;
            Ok(candidate)
        })
        .await
        .map_err(|_| {
            Error::new(
                ErrorCode::Internal,
                "Provider catalog validation task failed",
            )
        })??;
        let lifetime = self.runtime_stop.child_token();
        let epoch = lifetime.child_token();
        let lease = Arc::new(ProviderLease {
            provider,
            host_driver,
            identity: identity.clone(),
            generation: candidate.revision(),
            connection: unique_id(),
            binding_epoch: epoch.child_token(),
            operation_gate: Arc::new(crate::operation_permits::OperationGate::default()),
            native_read_scope_required,
            epoch,
            lifetime,
            workspace_mounts,
            profile_observation,
            removing: Default::default(),
        });
        if !lease.active() {
            return Err(Error::unavailable(
                "Provider disconnected before registration",
            ));
        }
        candidate
            .providers
            .insert(identity.id.clone(), lease.clone());
        let revision = candidate.revision();
        {
            let mut catalog = self
                .registry
                .write()
                .map_err(|_| Error::new(ErrorCode::Internal, "Catalog lock poisoned"))?;
            if catalog.revision() != expected {
                return Err(Error::new(
                    ErrorCode::Conflict,
                    "Catalog changed during provider registration",
                ));
            }
            *catalog = candidate;
        }
        self.provider_lifecycle("provider.connected", &lease, revision);
        self.watch_provider(identity.id.clone(), lease, signals, closed);
        Ok(revision)
    }

    /// Check the current broker slot before spending resources to restart a
    /// driver. Publication checks ownership again to close the race with removal.
    pub fn provider_recovery_eligible(&self, previous: &Arc<dyn Provider>) -> bool {
        !self.fake
            && !self.runtime_stop.is_cancelled()
            && previous.identity().kind == SourceKind::Driver
            && previous
                .closed()
                .is_some_and(|closed| closed.is_cancelled())
            && self.registry.read().ok().is_some_and(|catalog| {
                catalog
                    .providers
                    .get(&previous.identity().id)
                    .is_some_and(|lease| {
                        Arc::ptr_eq(&lease.provider, previous)
                            && !lease.active()
                            && !lease.removing()
                    })
            })
    }

    /// Atomically replace a *closed* externally configured driver with the same
    /// attested identity. An ordinary mount cannot overwrite this slot; removing
    /// the provider while recovery is in progress also prevents re-registration.
    /// No pending operation, native reference or prior authorization is replayed.
    pub async fn replace_disconnected_provider(
        self: &Arc<Self>,
        previous: &Arc<dyn Provider>,
        replacement: Arc<dyn Provider>,
    ) -> Result<u64> {
        self.replace_disconnected_provider_with(
            previous,
            replacement,
            Err(Error::new(
                ErrorCode::Unsupported,
                "This provider was not registered by DriverHost",
            )),
            None,
            None,
        )
        .await
    }
    /// Driver-host recovery keeps the replacement's own captured workspace bindings and
    /// profile observation; nothing is carried over from the closed generation.
    pub async fn replace_disconnected_driver_provider(
        self: &Arc<Self>,
        previous: &Arc<dyn Provider>,
        replacement: Arc<semwright_driver_host::DriverProvider>,
    ) -> Result<u64> {
        let bindings = replacement.workspace_mount_bindings();
        let profile = replacement.profile_observation();
        self.replace_disconnected_provider_with(
            previous,
            replacement.clone(),
            bindings,
            profile,
            Some(replacement),
        )
        .await
    }
    async fn replace_disconnected_provider_with(
        self: &Arc<Self>,
        previous: &Arc<dyn Provider>,
        replacement: Arc<dyn Provider>,
        workspace_mounts: Result<MountBindings>,
        profile_observation: Option<Arc<semwright_driver_host::HostProfileObservation>>,
        host_driver: Option<Arc<semwright_driver_host::DriverProvider>>,
    ) -> Result<u64> {
        let workspace_mounts = workspace_mounts.and_then(|bindings| {
            self.validate_owner_workspace_bindings(&bindings)
                .map(|()| bindings)
        });
        if self.fake || self.runtime_stop.is_cancelled() {
            return Err(Error::unavailable("Provider recovery is unavailable"));
        }
        let identity = previous.identity().clone();
        identity.validate_external()?;
        if identity.kind != SourceKind::Driver || replacement.identity() != &identity {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Recovery requires the same owner-pinned driver identity",
            ));
        }
        if !previous
            .closed()
            .is_some_and(|closed| closed.is_cancelled())
        {
            return Err(Error::new(
                ErrorCode::Conflict,
                "Cannot replace a driver whose process is still live",
            ));
        }
        let signals = replacement.events();
        let closed = replacement.closed();
        if closed.as_ref().is_some_and(CancellationToken::is_cancelled) {
            return Err(Error::unavailable("Replacement driver already exited"));
        }
        let rows = Self::provider_catalog(&replacement, &identity).await?;
        let native_read_scope_required =
            crate::native_reads::validate_provider_contract(&self.policy, &identity, &rows, false)?;
        let mut candidate = self
            .registry
            .read()
            .map_err(|_| Error::new(ErrorCode::Internal, "Catalog lock poisoned"))?
            .clone();
        let old = candidate
            .providers
            .get(&identity.id)
            .cloned()
            .filter(|lease| {
                Arc::ptr_eq(&lease.provider, previous) && !lease.active() && !lease.removing()
            })
            .ok_or_else(|| Error::new(ErrorCode::Conflict, "Recovery ownership changed"))?;
        let expected = candidate.revision();
        candidate.replace_provider_catalog(&identity, rows, expected, true)?;
        let lifetime = self.runtime_stop.child_token();
        let epoch = lifetime.child_token();
        // A recovered generation starts with a fresh operation gate and binding epoch:
        // permits and bindings of the closed process are never inherited.
        let lease = Arc::new(ProviderLease {
            provider: replacement,
            host_driver,
            identity: identity.clone(),
            generation: candidate.revision(),
            connection: unique_id(),
            binding_epoch: epoch.child_token(),
            operation_gate: Arc::new(crate::operation_permits::OperationGate::default()),
            native_read_scope_required,
            epoch,
            lifetime,
            workspace_mounts,
            profile_observation,
            removing: Default::default(),
        });
        if !lease.active() {
            return Err(Error::unavailable(
                "Replacement driver disconnected during validation",
            ));
        }
        candidate
            .providers
            .insert(identity.id.clone(), lease.clone());
        let revision = candidate.revision();
        {
            // Block reference lookups while installing the recovered generation.
            let mut references = self
                .references
                .lock()
                .map_err(|_| Error::new(ErrorCode::Internal, "Reference store lock poisoned"))?;
            let mut catalog = self
                .registry
                .write()
                .map_err(|_| Error::new(ErrorCode::Internal, "Catalog lock poisoned"))?;
            if self.runtime_stop.is_cancelled()
                || catalog.revision() != expected
                || !catalog.providers.get(&identity.id).is_some_and(|existing| {
                    Arc::ptr_eq(existing, &old) && !existing.active() && !existing.removing()
                })
                || !lease.active()
            {
                return Err(Error::new(
                    ErrorCode::Conflict,
                    "Provider was changed or removed during recovery",
                ));
            }
            references.invalidate_backend(&identity.id);
            *catalog = candidate;
        }
        old.epoch.cancel();
        old.lifetime.cancel();
        self.provider_lifecycle("provider.reconnected", &lease, revision);
        self.watch_provider(identity.id.clone(), lease, signals, closed);
        Ok(revision)
    }

    fn provider_lifecycle(&self, kind: &str, lease: &ProviderLease, revision: u64) {
        self.event(
            EventEnvelope::new(kind, "semwright-core", event_time()).with_provider(
                lease.identity.id.clone(),
                Some(lease.generation),
                Some(revision),
            ),
        );
    }
    pub fn invalidate_provider(&self, id: &str) -> Result<u64> {
        let lease = self
            .provider(id)
            .ok_or_else(|| Error::new(ErrorCode::NotFound, "Provider not found"))?;
        self.invalidate_connection(id, &lease.connection)
    }
    fn terminate_connection(&self, id: &str, connection: &str) -> Result<u64> {
        let lease = self
            .provider(id)
            .filter(|provider| provider.connection == connection)
            .ok_or_else(|| {
                Error::new(ErrorCode::Conflict, "Provider connection has been replaced")
            })?;
        // Terminal transport/provider closure is distinct from an epoch invalidation:
        // once lifetime is cancelled, refresh cannot manufacture a new live epoch.
        lease.lifetime.cancel();
        self.invalidate_connection(id, connection)
    }

    fn invalidate_connection(&self, id: &str, connection: &str) -> Result<u64> {
        let mut catalog = self
            .registry
            .write()
            .map_err(|_| Error::new(ErrorCode::Internal, "Catalog lock poisoned"))?;
        let lease = catalog
            .providers
            .get(id)
            .cloned()
            .filter(|p| p.connection == connection)
            .ok_or_else(|| {
                Error::new(ErrorCode::Conflict, "Provider connection has been replaced")
            })?;
        if lease.identity.kind == SourceKind::Builtin {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Native provider lifecycle is owned by the broker",
            ));
        }
        lease.operation_gate.close()?;
        let previous = catalog.revision();
        let revision = catalog.touch(previous)?;
        lease.epoch.cancel();
        drop(catalog);
        lease.provider.invalidated();
        self.provider_lifecycle("provider.disconnected", &lease, revision);
        Ok(revision)
    }
    pub async fn refresh_provider(self: &Arc<Self>, id: &str) -> Result<u64> {
        let lease = self
            .provider(id)
            .ok_or_else(|| Error::new(ErrorCode::NotFound, "Provider not found"))?;
        self.refresh_connection(id, &lease.connection, false).await
    }
    async fn refresh_connection(
        self: &Arc<Self>,
        id: &str,
        connection: &str,
        invalidate_previous_epoch: bool,
    ) -> Result<u64> {
        // A catalog change is not a transport cancellation. Existing calls keep their pinned
        // descriptor/lease; a successful refresh atomically publishes a new generation for future
        // calls. Invalid replacement metadata still revokes the current generation fail-closed.
        let lease = self
            .provider(id)
            .filter(|p| p.connection == connection && p.active())
            .ok_or_else(|| Error::new(ErrorCode::Conflict, "Provider connection changed"))?;
        let rows = match Self::provider_catalog(&lease.provider, &lease.identity).await {
            Ok(rows) => rows,
            Err(error) => {
                let _ = self.invalidate_connection(id, connection);
                return Err(error);
            }
        };
        let mut candidate = self
            .registry
            .read()
            .map_err(|_| Error::new(ErrorCode::Internal, "Catalog lock poisoned"))?
            .clone();
        if !candidate
            .providers
            .get(id)
            .is_some_and(|p| Arc::ptr_eq(p, &lease))
        {
            return Err(Error::new(
                ErrorCode::Conflict,
                "Provider lease changed during refresh",
            ));
        }
        let native_read_scope_required = match crate::native_reads::validate_provider_contract(
            &self.policy,
            &lease.identity,
            &rows,
            lease.native_read_scope_required,
        ) {
            Ok(required) => required,
            Err(error) => {
                let _ = self.invalidate_connection(id, connection);
                return Err(error);
            }
        };
        let expected = candidate.revision();
        let identity = lease.identity.clone();
        let validated = tokio::task::spawn_blocking(move || -> Result<ProviderCatalog> {
            candidate.replace_provider_catalog(&identity, rows, expected, true)?;
            Ok(candidate)
        })
        .await
        .map_err(|_| {
            Error::new(
                ErrorCode::Internal,
                "Provider catalog validation task failed",
            )
        })?;
        let mut candidate = match validated {
            Ok(candidate) => candidate,
            Err(error) => {
                let _ = self.invalidate_connection(id, connection);
                return Err(error);
            }
        };
        {
            let catalog = self
                .registry
                .write()
                .map_err(|_| Error::new(ErrorCode::Internal, "Catalog lock poisoned"))?;
            if catalog.revision() != expected
                || !catalog
                    .providers
                    .get(id)
                    .is_some_and(|p| Arc::ptr_eq(p, &lease))
                || !lease.active()
            {
                return Err(Error::new(
                    ErrorCode::Conflict,
                    "Provider lease changed before owner-operation drain",
                ));
            }
            lease.operation_gate.close()?;
        }
        // Never await while holding locks; only admitted owner commits are drained.
        tokio::time::timeout(Duration::from_secs(5), lease.operation_gate.wait_drained())
            .await
            .map_err(|_| {
                Error::new(
                    ErrorCode::Timeout,
                    "Provider refresh is blocked by an undrained owner operation",
                )
                .uncertain()
            })??;
        let epoch = lease.lifetime.child_token();
        let updated = Arc::new(ProviderLease {
            provider: lease.provider.clone(),
            host_driver: lease.host_driver.clone(),
            identity: lease.identity.clone(),
            generation: candidate.revision(),
            connection: lease.connection.clone(),
            lifetime: lease.lifetime.clone(),
            binding_epoch: epoch.child_token(),
            operation_gate: Arc::new(crate::operation_permits::OperationGate::default()),
            native_read_scope_required,
            epoch,
            workspace_mounts: lease.workspace_mounts.clone(),
            profile_observation: lease.profile_observation.clone(),
            removing: std::sync::atomic::AtomicBool::new(lease.removing()),
        });
        if !updated.active() {
            return Err(Error::unavailable("Provider is no longer connected"));
        }
        candidate.providers.insert(id.into(), updated.clone());
        let revision = candidate.revision();
        #[cfg(test)]
        lease.operation_gate.refresh_publish_checkpoint().await;
        {
            let mut catalog = self
                .registry
                .write()
                .map_err(|_| Error::new(ErrorCode::Internal, "Catalog lock poisoned"))?;
            if catalog.revision() != expected
                || !catalog
                    .providers
                    .get(id)
                    .is_some_and(|p| Arc::ptr_eq(p, &lease))
                || !lease.active()
                || !updated.active()
            {
                return Err(Error::new(
                    ErrorCode::Conflict,
                    "Catalog changed during provider refresh",
                ));
            }
            *catalog = candidate;
            // Bound operations cannot retain an old admission after ANY generation change.
            // Preserve the existing optional invalidation semantics for unbound operations.
            lease.binding_epoch.cancel();
        }
        if invalidate_previous_epoch {
            lease.epoch.cancel();
        }
        self.provider_lifecycle("provider.capabilities.changed", &updated, revision);
        Ok(revision)
    }
    pub async fn remove_provider(&self, id: &str) -> Result<u64> {
        self.remove_provider_with_expected_lease(id, None, false)
            .await
    }

    /// The bound-release path must never remove a different generation that
    /// replaced the original authenticated lease between lookup and shutdown.
    pub(super) async fn remove_provider_with_expected_lease(
        &self,
        id: &str,
        expected: Option<&Arc<ProviderLease>>,
        drain_first: bool,
    ) -> Result<u64> {
        let lease = {
            let catalog = self
                .registry
                .write()
                .map_err(|_| Error::new(ErrorCode::Internal, "Catalog lock poisoned"))?;
            let lease = catalog
                .providers
                .get(id)
                .cloned()
                .ok_or_else(|| Error::new(ErrorCode::NotFound, "Provider not found"))?;
            if expected.is_some_and(|original| !Arc::ptr_eq(original, &lease)) {
                return Err(Error::new(
                    ErrorCode::StaleReference,
                    "Provider release refers to a replaced generation",
                ));
            }
            // Marked under the catalog write lock that recovery also takes to install a
            // replacement, so no recovery can commit after this point.
            lease
                .removing
                .store(true, std::sync::atomic::Ordering::SeqCst);
            lease.operation_gate.close()?;
            if !drain_first {
                lease.lifetime.cancel();
            }
            lease
        };
        if drain_first {
            // No new bound owner operations may enter. Wait for the original
            // callbacks before sending even a cooperative shutdown request.
            // On timeout remain fail-closed: the provider stays registered,
            // its operation gate is sealed, and no false close is reported.
            tokio::time::timeout(Duration::from_secs(5), lease.operation_gate.wait_drained())
                .await
                .map_err(|_| {
                    Error::new(
                        ErrorCode::Timeout,
                        "Provider bound release still has admitted owner operations",
                    )
                    .uncertain()
                })??;
            lease.lifetime.cancel();
            // Protocol v9 shutdown may spend three seconds on the original
            // acknowledgement and four more observing actual child exit.
            // The outer owner deadline must outlive both nested physical
            // observations; timing out at five seconds would cancel a valid
            // cooperative close and report UNKNOWN unnecessarily.
            tokio::time::timeout(Duration::from_secs(8), lease.shutdown())
                .await
                .map_err(|_| {
                    Error::new(
                        ErrorCode::Timeout,
                        "Provider bound release has no confirmed driver shutdown",
                    )
                    .uncertain()
                })??;
        } else {
            tokio::time::timeout(Duration::from_secs(5), async {
                tokio::try_join!(lease.shutdown(), lease.operation_gate.wait_drained())?;
                Ok::<(), Error>(())
            })
            .await
            .map_err(|_| {
                Error::new(
                    ErrorCode::Timeout,
                    "Provider removal is pending unconfirmed owner-operation closure",
                )
                .uncertain()
            })??;
        }
        let revision = {
            let mut catalog = self
                .registry
                .write()
                .map_err(|_| Error::new(ErrorCode::Internal, "Catalog lock poisoned"))?;
            if !catalog
                .providers
                .get(id)
                .is_some_and(|p| Arc::ptr_eq(p, &lease))
            {
                return Err(Error::new(
                    ErrorCode::Conflict,
                    "Provider lease changed during removal",
                ));
            }
            if !lease.operation_gate.drained()? {
                return Err(Error::new(
                    ErrorCode::Conflict,
                    "Provider still has an admitted owner operation",
                ));
            }
            let previous = catalog.revision();
            let revision = catalog.remove_provider_catalog(&lease.identity, previous)?;
            catalog.providers.remove(id);
            revision
        };
        self.provider_lifecycle("provider.removed", &lease, revision);
        Ok(revision)
    }
    pub(super) fn start_builtin_provider_watchers(self: &Arc<Self>) -> Result<()> {
        if !self.policy.capabilities().contains("ui.observe") {
            return Ok(());
        }
        let watchers = {
            let catalog = self
                .registry
                .read()
                .map_err(|_| Error::new(ErrorCode::Internal, "Catalog lock poisoned"))?;
            catalog
                .providers
                .iter()
                .filter(|(_, lease)| lease.identity.kind == SourceKind::Builtin)
                .filter_map(|(route, lease)| {
                    let signals = lease.events();
                    let closed = lease.closed();
                    (signals.is_some() || closed.is_some())
                        .then(|| (route.clone(), lease.clone(), signals, closed))
                })
                .collect::<Vec<_>>()
        };
        if watchers.is_empty() {
            return Ok(());
        }
        tokio::runtime::Handle::try_current().map_err(|_| {
            Error::unavailable(
                "Event-capable native backends with ui.observe require an active Tokio runtime",
            )
        })?;
        for (route, lease, signals, closed) in watchers {
            self.watch_provider(route, lease, signals, closed);
        }
        Ok(())
    }

    fn touch_connection_generation(
        &self,
        route: &str,
        connection: &str,
        lifecycle: &str,
    ) -> Result<u64> {
        let (previous, updated, revision) = {
            let mut catalog = self
                .registry
                .write()
                .map_err(|_| Error::new(ErrorCode::Internal, "Catalog lock poisoned"))?;
            let previous = catalog
                .providers
                .get(route)
                .cloned()
                .filter(|provider| provider.connection == connection && provider.active())
                .ok_or_else(|| Error::new(ErrorCode::Conflict, "Provider connection changed"))?;
            previous.operation_gate.close()?;
            if !previous.operation_gate.drained()? {
                return Err(Error::new(
                    ErrorCode::Conflict,
                    "Provider generation still has an admitted owner operation",
                ));
            }
            let mut candidate = catalog.clone();
            let expected = candidate.revision();
            let revision = candidate.touch(expected)?;
            let epoch = previous.lifetime.child_token();
            let updated = Arc::new(ProviderLease {
                provider: previous.provider.clone(),
                host_driver: previous.host_driver.clone(),
                identity: previous.identity.clone(),
                generation: revision,
                connection: previous.connection.clone(),
                lifetime: previous.lifetime.clone(),
                binding_epoch: epoch.child_token(),
                operation_gate: Arc::new(crate::operation_permits::OperationGate::default()),
                native_read_scope_required: previous.native_read_scope_required,
                epoch,
                workspace_mounts: previous.workspace_mounts.clone(),
                profile_observation: previous.profile_observation.clone(),
                removing: std::sync::atomic::AtomicBool::new(previous.removing()),
            });
            if !updated.active() {
                return Err(Error::unavailable("Provider is no longer connected"));
            }
            candidate
                .providers
                .insert(route.to_owned(), updated.clone());
            *catalog = candidate;
            previous.binding_epoch.cancel();
            (previous, updated, revision)
        };
        previous.epoch.cancel();
        self.provider_lifecycle(lifecycle, &updated, revision);
        Ok(revision)
    }

    async fn recover_signal_loss(self: &Arc<Self>, route: &str, connection: &str) -> Result<u64> {
        let kind = self
            .provider(route)
            .filter(|provider| provider.connection == connection && provider.active())
            .ok_or_else(|| Error::new(ErrorCode::Conflict, "Provider connection changed"))?
            .identity
            .kind;
        if kind == SourceKind::Builtin {
            self.touch_connection_generation(route, connection, "provider.generation.invalidated")
        } else {
            self.refresh_connection(route, connection, true).await
        }
    }

    fn watch_provider(
        self: &Arc<Self>,
        route: String,
        lease: Arc<ProviderLease>,
        mut signals: Option<broadcast::Receiver<ProviderSignal>>,
        closed: Option<CancellationToken>,
    ) {
        if signals.is_none() && closed.is_none() {
            return;
        }
        let broker = Arc::downgrade(self);
        self.provider_tasks.spawn(async move {
            let never = CancellationToken::new();
            let closed = closed.unwrap_or(never);
            let builtin = lease.identity.kind == SourceKind::Builtin;
            let connection = lease.connection.clone();
            loop {
                let signal = tokio::select! {
                    biased;
                    _ = lease.lifetime.cancelled() => break,
                    _ = closed.cancelled() => {
                        if let Some(broker) = broker.upgrade() {
                            if builtin {
                                let _ = broker.touch_connection_generation(
                                    &route,
                                    &connection,
                                    "provider.generation.invalidated",
                                );
                            } else {
                                let _ = broker.terminate_connection(&route, &connection);
                            }
                        }
                        break;
                    },
                    signal = async {
                        match signals.as_mut() { Some(rx) => rx.recv().await, None => std::future::pending().await }
                    } => signal,
                };
                let Some(broker) = broker.upgrade() else { break; };
                match signal {
                    Ok(ProviderSignal::Disconnected) | Err(broadcast::error::RecvError::Closed) => {
                        if builtin {
                            let _ = broker.touch_connection_generation(
                                &route,
                                &connection,
                                "provider.generation.invalidated",
                            );
                        } else {
                            let _ = broker.terminate_connection(&route, &connection);
                        }
                        break;
                    }
                    Ok(ProviderSignal::CapabilitiesChanged) => {
                        let result = if builtin {
                            broker.touch_connection_generation(
                                &route,
                                &connection,
                                "provider.capabilities.changed",
                            )
                        } else {
                            tokio::select! {
                                _ = lease.lifetime.cancelled() => break,
                                result = broker.refresh_connection(&route, &connection, false) => result,
                            }
                        };
                        if result.is_err() && !builtin {
                            let _ = broker.invalidate_connection(&route, &connection);
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(dropped)) => {
                        let result = tokio::select! {
                            _ = lease.lifetime.cancelled() => break,
                            result = broker.recover_signal_loss(&route, &connection) => result,
                        };
                        if result.is_ok() {
                            let _ = broker.ingest_provider_event(
                                &route,
                                &connection,
                                semwright_types::semantic_ui_event::BACKEND_INVALIDATED,
                                json!({"reason":"provider_signal_lag","dropped":dropped}),
                            );
                        }
                    }
                    Ok(ProviderSignal::Event { kind, payload }) => {
                        if kind == semwright_types::semantic_ui_event::BACKEND_INVALIDATED {
                            let result = tokio::select! {
                                _ = lease.lifetime.cancelled() => break,
                                result = broker.recover_signal_loss(&route, &connection) => result,
                            };
                            if result.is_err() {
                                continue;
                            }
                        }
                        if kind == semwright_types::provider_event::CONTEXT_CHANGED {
                            broker.end_provider_grants(&route, "provider context changed");
                        }
                        let _ = broker.ingest_provider_event(
                            &route,
                            &connection,
                            &kind,
                            payload,
                        );
                    }
                    Ok(ProviderSignal::PairingRequested(prompt)) => {
                        broker.ask_pairing(&route, &lease, prompt);
                    }
                    Ok(ProviderSignal::PairingForgotten(token)) => {
                        broker.forget_device(&route, &token);
                    }
                    Ok(ProviderSignal::Progress {
                        request_id,
                        progress,
                        artifacts,
                    }) => {
                        let _ = broker.ingest_provider_progress(
                            &route,
                            &connection,
                            &request_id,
                            progress,
                            artifacts,
                        );
                    }
                }
            }
        });
    }
    fn ingest_provider_progress(
        &self,
        id: &str,
        connection: &str,
        request_id: &str,
        progress: JobProgress,
        artifacts: Vec<JobArtifact>,
    ) -> Result<()> {
        if request_id.is_empty()
            || request_id.len() > 128
            || request_id.chars().any(char::is_control)
        {
            return Err(Error::invalid("Provider progress request ID is invalid"));
        }
        let current = self
            .provider(id)
            .filter(|provider| provider.connection == connection && provider.active())
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::Conflict,
                    "Progress belongs to an inactive provider",
                )
            })?;
        if !current.interfaces().progress {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Provider did not negotiate progress reporting",
            ));
        }

        let (owner, command) = self
            .jobs
            .lock()
            .map_err(|_| Error::new(ErrorCode::Internal, "Job store lock poisoned"))?
            .correlation(request_id)
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::NotFound,
                    "Progress does not target an active job",
                )
            })?;

        let invocation = self.invocation(&command)?;
        if invocation
            .dynamic_provider
            .as_ref()
            .is_none_or(|provider| provider.identity.id != id || provider.connection != connection)
        {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Provider cannot report progress for another provider job",
            ));
        }

        let (event_owner, snapshot) = self
            .jobs
            .lock()
            .map_err(|_| Error::new(ErrorCode::Internal, "Job store lock poisoned"))?
            .update_progress(request_id, progress, artifacts)?;
        if event_owner != owner {
            return Err(Error::new(
                ErrorCode::Internal,
                "Job ownership changed during progress update",
            ));
        }
        self.job_event(&owner, "job.progress", &snapshot);
        Ok(())
    }

    /// Answer a plugin's request to connect, then give the provider only the answer. A plugin
    /// the person approved before is recognised by its device token; any other request is put
    /// to the person at the desktop, never to an agent or a client form, and holds the execution
    /// gate like every approval so no desktop automation can press the button.
    fn ask_pairing(
        self: &Arc<Self>,
        route: &str,
        lease: &Arc<ProviderLease>,
        prompt: PairingPrompt,
    ) {
        let lease = Arc::clone(lease);
        if prompt.validate().is_err() || !lease.active() {
            return;
        }
        let permit = Arc::clone(&self.pairing_questions).try_acquire_owned().ok();
        let broker = Arc::downgrade(self);
        let route = route.to_owned();
        self.provider_tasks.spawn(async move {
            let answer = match (permit, broker.upgrade()) {
                (Some(_permit), Some(broker)) => {
                    let cancellation = lease.lifetime.child_token();
                    let answer = broker.pairing_answer(&route, &prompt, &cancellation).await;
                    if cancellation.is_cancelled() {
                        PairingAnswer::declined()
                    } else {
                        answer
                    }
                }
                // Too many questions already wait for the person, or the broker is stopping.
                _ => PairingAnswer::declined(),
            };
            if lease.active() {
                let _ = lease.provider.pairing_decision(&prompt.id, answer).await;
            }
        });
    }

    /// The plugin holding `token` disconnected on purpose; it must be approved again next time.
    fn forget_device(&self, route: &str, token: &DeviceToken) {
        if let Ok(mut remembered) = self.remembered_devices.lock()
            && let Some(remembered) = remembered.as_mut()
        {
            let _ = remembered.forget(route, token);
        }
    }

    fn recognised(&self, route: &str, prompt: &PairingPrompt) -> bool {
        let Some(token) = &prompt.remembered else {
            return false;
        };
        self.remembered_devices
            .lock()
            .ok()
            .and_then(|mut remembered| {
                remembered
                    .as_mut()
                    .map(|remembered| remembered.recognise(route, token))
            })
            .unwrap_or(false)
    }

    /// Remember a newly approved plugin. Without a store, or if saving fails, the plugin still
    /// connects now but will be asked again next time.
    fn remember_device(&self, route: &str, prompt: &PairingPrompt) -> Option<DeviceToken> {
        let token = super::remembered_devices::new_token().ok()?;
        let mut remembered = self.remembered_devices.lock().ok()?;
        remembered
            .as_mut()?
            .remember(route, &prompt.client, &prompt.detail, &token)
            .ok()?;
        Some(token)
    }

    async fn pairing_answer(
        &self,
        route: &str,
        prompt: &PairingPrompt,
        cancellation: &CancellationToken,
    ) -> PairingAnswer {
        // Fail closed: a pairing that cannot be audited does not happen.
        let Ok(mut audit) = self.audit.begin(PAIRING_COMMAND, &prompt.id, "pairing") else {
            return PairingAnswer::declined();
        };
        audit.backend(route);
        audit.executed_provider(route, None);
        if self.recognised(route, prompt) {
            audit.decision("allow_remembered");
            let result = Ok(json!({"approved": true, "remembered": true}));
            if audit.finish(&result).is_err() {
                return PairingAnswer::declined();
            }
            return PairingAnswer {
                approved: true,
                device_token: prompt.remembered.clone(),
            };
        }
        let detail = if prompt.detail.is_empty() {
            String::new()
        } else {
            format!(" for \"{}\"", prompt.detail)
        };
        let summary = format!(
            "{} asks to connect to Semwright{detail}. Approve only if it shows the code {}.",
            prompt.client,
            prompt.spaced_code()
        );
        let gate = tokio::select! {
            biased;
            _ = cancellation.cancelled() => None,
            guard = self.execution_gate.write() => Some(guard),
        };
        let answer = match gate {
            Some(_gate) => {
                let shown = ApprovalShown::default();
                let answer = self
                    .approver
                    .approve(
                        Approval {
                            session: String::new(),
                            request_id: prompt.id.clone(),
                            command: PAIRING_COMMAND.into(),
                            summary,
                            backend: route.to_owned(),
                            risk: Risk::PrivilegeSensitive,
                            grant_offer: None,
                            escalation: None,
                            pairing: Some(prompt.clone()),
                            remember: None,
                            application: None,
                            subject: None,
                            shown: shown.clone(),
                        },
                        cancellation.clone(),
                    )
                    .await;
                audit.approval(shown.trace(&answer));
                answer
            }
            None => Err(Error::new(
                ErrorCode::Cancelled,
                "Pairing request ended before it was asked",
            )),
        };
        // Only the person's own approval connects a plugin: never a client answer or a grant.
        let approved = matches!(answer, Ok(ApprovalAnswer::Once));
        let result = if approved {
            audit.decision("allow_after_confirmation");
            Ok(json!({"approved": true, "remembered": false}))
        } else {
            audit.decision("deny");
            Err(answer
                .err()
                .unwrap_or_else(|| Error::new(ErrorCode::PolicyDenied, "Pairing was declined")))
        };
        // The audit record must exist before the plugin is told yes.
        if audit.finish(&result).is_err() || !approved {
            return PairingAnswer::declined();
        }
        PairingAnswer {
            approved: true,
            device_token: self.remember_device(route, prompt),
        }
    }

    fn ingest_provider_event(
        &self,
        id: &str,
        connection: &str,
        kind: &str,
        payload: Value,
    ) -> Result<()> {
        if kind.is_empty()
            || kind.len() > 128
            || kind.starts_with("provider.")
            || !kind.bytes().all(|b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
            })
        {
            return Err(Error::invalid("Provider event kind is invalid or reserved"));
        }
        semwright_registry::bounds::value_budget(&payload)?;
        if serde_json::to_vec(&payload)?.len() > 16384 {
            return Err(Error::new(
                ErrorCode::ResourceExhausted,
                "Provider event payload is too large",
            ));
        }
        let catalog = self
            .registry
            .read()
            .map_err(|_| Error::new(ErrorCode::Internal, "Catalog lock poisoned"))?;
        let current = catalog
            .providers
            .get(id)
            .filter(|p| p.connection == connection && p.active())
            .ok_or_else(|| {
                Error::new(ErrorCode::Conflict, "Event belongs to an inactive provider")
            })?;
        if current.identity.kind == SourceKind::Builtin {
            if !kind.starts_with("semantic.") {
                return Err(Error::new(
                    ErrorCode::PolicyDenied,
                    "Native providers may expose only normalized semantic events",
                ));
            }
            if !self.policy.capabilities().contains("ui.observe") {
                return Err(Error::new(
                    ErrorCode::PolicyDenied,
                    "Native semantic events require ui.observe",
                ));
            }
        } else if !self
            .policy
            .capabilities()
            .iter()
            .any(|scope| scope == &current.identity.id)
        {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Provider event scope is not granted",
            ));
        }
        self.event(
            EventEnvelope::new(kind, current.identity.id.clone(), event_time())
                .with_provider(
                    current.identity.id.clone(),
                    Some(current.generation),
                    Some(catalog.revision()),
                )
                .with_untrusted_payload(payload),
        );
        Ok(())
    }
}
