pub mod adoption;
mod adoption_classes;
pub mod authoring;
pub mod bridge;
pub mod catalog;
pub mod config;
#[cfg(any(target_os = "linux", windows))]
pub mod host_export_runtime;
pub mod model;
mod paths;
pub mod runner;

use async_trait::async_trait;
#[cfg(target_os = "linux")]
use authoring::runtime::AuthoringRuntime;
use bridge::Bridge;
use catalog::{Catalog, Route};
pub use config::Config;
use runner::Runner;
use semwright_driver_sdk::{
    Capability, Driver, DriverChildEvent, DriverExecutionContext, DriverInterfaces,
};
#[cfg(target_os = "linux")]
use semwright_semantic_composition::{Owner, PrincipalBinding};
use semwright_types::{Error, ErrorCode, NativeTarget, Result, target_marker};
use serde_json::{Value, json};
use std::{path::PathBuf, time::Duration};
use tokio::sync::mpsc;

pub struct GodotDriver {
    catalog: Catalog,
    pub bridge: Bridge,
    /// Logical project name and resolved root of every paired project, for offline reads.
    project_roots: Vec<(String, PathBuf)>,
    runner: Option<Runner>,
    #[cfg(target_os = "linux")]
    authoring: Option<AuthoringRuntime>,
    events: Option<mpsc::UnboundedReceiver<DriverChildEvent>>,
}

impl GodotDriver {
    pub async fn new(config: Config) -> Result<Self> {
        config.validate()?;
        let catalog = Catalog::load()?;
        #[cfg(target_os = "linux")]
        let authoring = config
            .authoring
            .clone()
            .map(|authoring| AuthoringRuntime::new(authoring, catalog.authoring_profile()?))
            .transpose()?;
        #[cfg(not(target_os = "linux"))]
        if config.authoring.is_some() {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "Managed Godot authoring is not available on this host platform",
            ));
        }
        let runner = config
            .runner
            .clone()
            .map(|runner| Runner::new(runner, &config.projects, config.authoring.as_ref()))
            .transpose()?;
        let project_roots = config
            .projects
            .iter()
            .map(|project| (project.project.clone(), project.root.clone()))
            .collect();
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let bridge = Bridge::start(config.port, config.projects, event_tx).await?;
        Ok(Self {
            catalog,
            bridge,
            project_roots,
            runner,
            #[cfg(target_os = "linux")]
            authoring,
            events: Some(event_rx),
        })
    }

    fn authoring_enabled(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            self.authoring.is_some()
        }
        #[cfg(not(target_os = "linux"))]
        {
            false
        }
    }
}

impl Drop for GodotDriver {
    fn drop(&mut self) {
        self.bridge.shutdown();
    }
}

#[async_trait]
impl Driver for GodotDriver {
    fn id(&self) -> &str {
        "godot"
    }
    fn version(&self) -> &str {
        env!("CARGO_PKG_VERSION")
    }

    fn interfaces(&self) -> DriverInterfaces {
        DriverInterfaces {
            cooperative_cancellation: true,
            events: true,
            progress: true,
            artifacts: true,
            health: true,
            native_refs: true,
            host_tools: std::env::var_os("SEMWRIGHT_DRIVER_HOST_TOOLS").is_some(),
            ..DriverInterfaces::default()
        }
    }

    fn take_events(&mut self) -> Option<mpsc::UnboundedReceiver<DriverChildEvent>> {
        self.events.take()
    }

    async fn capabilities(&mut self) -> Result<Vec<Capability>> {
        Ok(self
            .catalog
            .capabilities_for_runtime(self.runner.is_some(), self.authoring_enabled()))
    }

    async fn health(&mut self) -> Result<Value> {
        let continuity = self.bridge.continuity().await;
        Ok(json!({
            "healthy": true,
            "bridge_protocol": 1,
            "connected_sessions": continuity.connected_sessions,
            "reconnecting_sessions": continuity.reconnecting_sessions,
            "reconnects": continuity.reconnects,
            "reconnect_grace_ms": continuity.reconnect_grace_ms,
            "semantic_authoring": self.authoring_enabled()
        }))
    }

    async fn validate_native_ref(&mut self, target: &NativeTarget) -> Result<()> {
        let reference = native_target_to_godot_ref(target)?;
        let session = reference
            .get("session")
            .and_then(Value::as_str)
            .ok_or_else(|| Error::invalid("Godot native reference session is missing"))?;
        self.bridge
            .call(
                session,
                "ref.resolve",
                json!({
                    "session": session,
                    "ref": reference,
                    "require_current": true
                }),
                Duration::from_secs(5),
            )
            .await?;
        Ok(())
    }

    async fn execute(
        &mut self,
        command: &str,
        descriptor_sha256: &str,
        args: Value,
    ) -> Result<Value> {
        self.execute_command(command, descriptor_sha256, args, None)
            .await
    }

    async fn execute_with_context(
        &mut self,
        command: &str,
        descriptor_sha256: &str,
        args: Value,
        context: DriverExecutionContext,
    ) -> Result<Value> {
        context.check_cancelled()?;
        self.execute_command(command, descriptor_sha256, args, Some(&context))
            .await
    }
}

fn godot_ref_native_target(reference: &Value) -> Result<NativeTarget> {
    let object = reference
        .as_object()
        .ok_or_else(|| Error::invalid("Godot reference must be an object"))?;
    if object.get("provider").and_then(Value::as_str) != Some("godot") {
        return Err(Error::invalid("Godot reference provider mismatch"));
    }
    let kind = object
        .get("kind")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::invalid("Godot reference kind is missing"))?;
    if !matches!(kind, "node" | "resource" | "scene") {
        return Err(Error::invalid("Godot reference kind is unsupported"));
    }
    let revision = object
        .get("revision")
        .and_then(Value::as_u64)
        .ok_or_else(|| Error::invalid("Godot reference revision is missing"))?;
    let fingerprint = object
        .get("fingerprint")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::invalid("Godot reference fingerprint is missing"))?;
    let identity = serde_json::to_string(reference)?;
    if identity.len() > 8192 || fingerprint.len() != 64 {
        return Err(Error::invalid("Godot native reference exceeds bounds"));
    }
    Ok(NativeTarget {
        kind: "native".into(),
        identity,
        revision,
        fingerprint: fingerprint.into(),
        app: "org.godotengine.Godot".into(),
    })
}

fn native_target_to_godot_ref(target: &NativeTarget) -> Result<Value> {
    if target.kind != "native" || target.app != "org.godotengine.Godot" {
        return Err(Error::new(
            ErrorCode::StaleReference,
            "Native reference does not belong to Godot",
        ));
    }
    let reference: Value = serde_json::from_str(&target.identity).map_err(|_| {
        Error::new(
            ErrorCode::StaleReference,
            "Godot native reference is malformed",
        )
    })?;
    let rebuilt = godot_ref_native_target(&reference)?;
    if rebuilt.revision != target.revision || rebuilt.fingerprint != target.fingerprint {
        return Err(Error::new(
            ErrorCode::StaleReference,
            "Godot native reference identity changed",
        ));
    }
    Ok(reference)
}

fn promote_godot_refs(value: &mut Value) -> Result<()> {
    match value {
        Value::Object(object)
            if object.get("provider").and_then(Value::as_str) == Some("godot")
                && object
                    .get("kind")
                    .and_then(Value::as_str)
                    .is_some_and(|kind| matches!(kind, "node" | "resource" | "scene")) =>
        {
            let target = godot_ref_native_target(&Value::Object(object.clone()))?;
            *value = target_marker(target);
        }
        Value::Object(object) => {
            for child in object.values_mut() {
                promote_godot_refs(child)?;
            }
        }
        Value::Array(values) => {
            for child in values {
                promote_godot_refs(child)?;
            }
        }
        _ => {}
    }
    Ok(())
}

impl GodotDriver {
    async fn execute_command(
        &mut self,
        command: &str,
        descriptor_sha256: &str,
        mut args: Value,
        context: Option<&DriverExecutionContext>,
    ) -> Result<Value> {
        if command == "driver.godot.ref.resolve"
            && args.get("ref").and_then(Value::as_str).is_some()
        {
            let target = context
                .and_then(DriverExecutionContext::native_target)
                .ok_or_else(|| {
                    Error::new(
                        ErrorCode::StaleReference,
                        "Broker-native Godot reference target is missing",
                    )
                })?;
            args["ref"] = native_target_to_godot_ref(target)?;
        }
        let (route, mutation, timeout_ms) = {
            let entry = self.catalog.get(command)?;
            if descriptor_sha256 != entry.digest {
                return Err(Error::new(
                    ErrorCode::ProtocolMismatch,
                    "Godot capability descriptor digest mismatch",
                ));
            }
            entry.validate_input(&args)?;
            (
                entry.route,
                entry.mutation,
                entry.capability.descriptor.timeout_ms,
            )
        };
        if let Some(context) = context {
            context.check_cancelled()?;
        }

        let result = match route {
            Route::Local => self.execute_local(command, &args).await,
            Route::Plugin => {
                if mutation {
                    adoption::protected_write_target(command, &args)?;
                }
                let session = args
                    .get("session")
                    .and_then(Value::as_str)
                    .ok_or_else(|| Error::invalid("Godot plugin capability requires session"))?;
                let call = self.bridge.call(
                    session,
                    command.strip_prefix("driver.godot.").unwrap_or(command),
                    args.clone(),
                    Duration::from_millis(timeout_ms),
                );
                if let Some(context) = context {
                    let cancellation = context.cancellation();
                    tokio::select! {
                        result = call => result,
                        _ = cancellation.cancelled() => {
                            let error = Error::new(
                                ErrorCode::Cancelled,
                                "Godot plugin request cancelled while in flight",
                            );
                            if mutation {
                                Err(error.uncertain())
                            } else {
                                Err(error)
                            }
                        }
                    }
                } else {
                    call.await
                }
            }
            Route::Runner => {
                let runner = self.runner.as_ref().ok_or_else(|| {
                    Error::new(ErrorCode::Unavailable, "Godot runner is not configured")
                })?;
                if let Some(context) = context {
                    runner.execute_with_context(command, &args, context).await
                } else {
                    runner.execute(command, &args).await
                }
            }
            Route::AuthoringRunner => {
                let context = context.ok_or_else(|| {
                    Error::new(
                        ErrorCode::PermissionDenied,
                        "Godot native authoring verification requires authenticated Driver Host context",
                    )
                })?;
                #[cfg(target_os = "linux")]
                {
                    let owner = Owner {
                        session: context.session().to_owned(),
                        principal: PrincipalBinding::HostSession,
                    };
                    match command {
                        "driver.godot.composition.native.verify" => {
                            let request: authoring::native_observation::NativeVerifyRequest =
                                serde_json::from_value(args.clone())?;
                            let binding = self
                                .authoring
                                .as_ref()
                                .ok_or_else(|| {
                                    Error::new(
                                        ErrorCode::Unavailable,
                                        "Godot semantic authoring grant is not configured",
                                    )
                                })?
                                .native_plan_context(&owner, &request.plan_id, &request.scene)?;
                            let plan_id = request.plan_id.clone();
                            let scene = request.scene.clone();
                            let result = self
                                .runner
                                .as_ref()
                                .ok_or_else(|| {
                                    Error::new(
                                        ErrorCode::Unavailable,
                                        "Godot runner is not configured",
                                    )
                                })?
                                .execute_native_verification(request, binding, context)
                                .await?;
                            let effects = self
                                .authoring
                                .as_mut()
                                .ok_or_else(|| {
                                    Error::new(
                                        ErrorCode::Unavailable,
                                        "Godot semantic authoring grant is not configured",
                                    )
                                })?
                                .evaluate_native(
                                    &owner,
                                    &plan_id,
                                    context.request_id(),
                                    &scene,
                                    &result,
                                )?;
                            serde_json::to_value(
                                authoring::native_observation::NativeVerifyResponse {
                                    result,
                                    effects,
                                },
                            )
                            .map_err(Into::into)
                        }
                        "driver.godot.composition.native.query" => {
                            use authoring::native_observation::{
                                NativeQueryRequest, NativeQueryResponse, NativeVerification,
                                NativeVerifyRequest, NativeVerifyResult, query_projection,
                            };
                            let query_request: NativeQueryRequest =
                                serde_json::from_value(args.clone())?;
                            let binding = self
                                .authoring
                                .as_ref()
                                .ok_or_else(|| {
                                    Error::new(
                                        ErrorCode::Unavailable,
                                        "Godot semantic authoring grant is not configured",
                                    )
                                })?
                                .native_plan_context(
                                    &owner,
                                    &query_request.plan_id,
                                    &query_request.scene,
                                )?;
                            let verify_request = NativeVerifyRequest {
                                plan_id: query_request.plan_id.clone(),
                                scene: query_request.scene.clone(),
                                verification: NativeVerification::Inspect,
                            };
                            let result = self
                                .runner
                                .as_ref()
                                .ok_or_else(|| {
                                    Error::new(
                                        ErrorCode::Unavailable,
                                        "Godot runner is not configured",
                                    )
                                })?
                                .execute_native_verification(verify_request, binding, context)
                                .await?;
                            let effects = self
                                .authoring
                                .as_mut()
                                .ok_or_else(|| {
                                    Error::new(
                                        ErrorCode::Unavailable,
                                        "Godot semantic authoring grant is not configured",
                                    )
                                })?
                                .evaluate_native(
                                    &owner,
                                    &query_request.plan_id,
                                    context.request_id(),
                                    &query_request.scene,
                                    &result,
                                )?;
                            let NativeVerifyResult::Inspect {
                                binding,
                                observation,
                            } = result
                            else {
                                return Err(Error::new(
                                    ErrorCode::Internal,
                                    "Native target query requires inspect evidence",
                                ));
                            };
                            let query = query_projection(
                                &observation,
                                &query_request.target,
                                &query_request.properties,
                            )?;
                            serde_json::to_value(NativeQueryResponse {
                                binding,
                                query,
                                effects,
                            })
                            .map_err(Into::into)
                        }
                        "driver.godot.composition.native.tracks.page" => {
                            use authoring::native_observation::{
                                NativeTrackPageRequest, NativeTrackPageResponse,
                                NativeVerification, NativeVerifyRequest, NativeVerifyResult,
                                track_page,
                            };
                            let page_request: NativeTrackPageRequest =
                                serde_json::from_value(args.clone())?;
                            let binding = self
                                .authoring
                                .as_ref()
                                .ok_or_else(|| {
                                    Error::new(
                                        ErrorCode::Unavailable,
                                        "Godot semantic authoring grant is not configured",
                                    )
                                })?
                                .native_plan_context(
                                    &owner,
                                    &page_request.plan_id,
                                    &page_request.scene,
                                )?;
                            let verify_request = NativeVerifyRequest {
                                plan_id: page_request.plan_id.clone(),
                                scene: page_request.scene.clone(),
                                verification: NativeVerification::Inspect,
                            };
                            let result = self
                                .runner
                                .as_ref()
                                .ok_or_else(|| {
                                    Error::new(
                                        ErrorCode::Unavailable,
                                        "Godot runner is not configured",
                                    )
                                })?
                                .execute_native_verification(verify_request, binding, context)
                                .await?;
                            let effects = self
                                .authoring
                                .as_mut()
                                .ok_or_else(|| {
                                    Error::new(
                                        ErrorCode::Unavailable,
                                        "Godot semantic authoring grant is not configured",
                                    )
                                })?
                                .evaluate_native(
                                    &owner,
                                    &page_request.plan_id,
                                    context.request_id(),
                                    &page_request.scene,
                                    &result,
                                )?;
                            let NativeVerifyResult::Inspect {
                                binding,
                                observation,
                            } = result
                            else {
                                return Err(Error::new(
                                    ErrorCode::Internal,
                                    "Native track page requires inspect evidence",
                                ));
                            };
                            let page = track_page(
                                &observation,
                                &binding.source_fingerprint,
                                page_request.cursor.as_deref(),
                                page_request.limit,
                            )?;
                            serde_json::to_value(NativeTrackPageResponse {
                                binding,
                                page,
                                effects,
                            })
                            .map_err(Into::into)
                        }
                        "driver.godot.composition.native.keys.page" => {
                            use authoring::native_observation::{
                                NativeKeyPageRequest, NativeKeyPageResponse, NativeVerification,
                                NativeVerifyRequest, NativeVerifyResult, key_page,
                            };
                            let page_request: NativeKeyPageRequest =
                                serde_json::from_value(args.clone())?;
                            let binding = self
                                .authoring
                                .as_ref()
                                .ok_or_else(|| {
                                    Error::new(
                                        ErrorCode::Unavailable,
                                        "Godot semantic authoring grant is not configured",
                                    )
                                })?
                                .native_plan_context(
                                    &owner,
                                    &page_request.plan_id,
                                    &page_request.scene,
                                )?;
                            let verify_request = NativeVerifyRequest {
                                plan_id: page_request.plan_id.clone(),
                                scene: page_request.scene.clone(),
                                verification: NativeVerification::Inspect,
                            };
                            let result = self
                                .runner
                                .as_ref()
                                .ok_or_else(|| {
                                    Error::new(
                                        ErrorCode::Unavailable,
                                        "Godot runner is not configured",
                                    )
                                })?
                                .execute_native_verification(verify_request, binding, context)
                                .await?;
                            let effects = self
                                .authoring
                                .as_mut()
                                .ok_or_else(|| {
                                    Error::new(
                                        ErrorCode::Unavailable,
                                        "Godot semantic authoring grant is not configured",
                                    )
                                })?
                                .evaluate_native(
                                    &owner,
                                    &page_request.plan_id,
                                    context.request_id(),
                                    &page_request.scene,
                                    &result,
                                )?;
                            let NativeVerifyResult::Inspect {
                                binding,
                                observation,
                            } = result
                            else {
                                return Err(Error::new(
                                    ErrorCode::Internal,
                                    "Native key page requires inspect evidence",
                                ));
                            };
                            let page = key_page(
                                &observation,
                                &binding.source_fingerprint,
                                &page_request.player,
                                &page_request.library,
                                &page_request.animation,
                                page_request.track_index,
                                page_request.cursor.as_deref(),
                                page_request.limit,
                            )?;
                            serde_json::to_value(NativeKeyPageResponse {
                                binding,
                                page,
                                effects,
                            })
                            .map_err(Into::into)
                        }
                        _ => Err(Error::new(
                            ErrorCode::Internal,
                            "Godot authoring-runner route invariant violated",
                        )),
                    }
                }
                #[cfg(not(target_os = "linux"))]
                {
                    let _ = context;
                    Err(Error::new(
                        ErrorCode::Unsupported,
                        "Managed Godot native verification is not available on this host platform",
                    ))
                }
            }
            Route::Authoring => {
                let context = context.ok_or_else(|| {
                    Error::new(
                        ErrorCode::PermissionDenied,
                        "Godot semantic authoring requires authenticated Driver Host context",
                    )
                })?;
                #[cfg(target_os = "linux")]
                {
                    let owner = Owner {
                        session: context.session().to_owned(),
                        principal: PrincipalBinding::HostSession,
                    };
                    let authoring = self.authoring.as_mut().ok_or_else(|| {
                        Error::new(
                            ErrorCode::Unavailable,
                            "Godot semantic authoring grant is not configured",
                        )
                    })?;
                    authoring.execute(command, &args, owner, context.request_id(), || {
                        context.check_cancelled()
                    })
                }
                #[cfg(not(target_os = "linux"))]
                {
                    let _ = context;
                    Err(Error::new(
                        ErrorCode::Unsupported,
                        "Managed Godot authoring is not available on this host platform",
                    ))
                }
            }
        };

        let value = match result {
            Err(error)
                if mutation
                    && matches!(
                        error.code,
                        ErrorCode::Timeout
                            | ErrorCode::Unavailable
                            | ErrorCode::BackendFailed
                            | ErrorCode::ProtocolMismatch
                    ) =>
            {
                return Err(error.uncertain());
            }
            other => other?,
        };
        self.catalog.get(command)?.validate_output(&value)?;
        let mut promoted = value;
        promote_godot_refs(&mut promoted)?;
        Ok(promoted)
    }

    async fn execute_local(&self, command: &str, args: &Value) -> Result<Value> {
        match command {
            "driver.godot.doctor" => {
                let continuity = self.bridge.continuity().await;
                Ok(json!({
                    "driver": env!("CARGO_PKG_VERSION"),
                    "bridge": 1,
                    "connected_sessions": continuity.connected_sessions,
                    "reconnecting_sessions": continuity.reconnecting_sessions,
                    "reconnects": continuity.reconnects,
                    "reconnect_grace_ms": continuity.reconnect_grace_ms,
                    "certification": "integration-under-test"
                }))
            }
            "driver.godot.session.list" => Ok(json!({"sessions": self.bridge.list().await})),
            "driver.godot.adoption.scan" => {
                let project = args
                    .get("project")
                    .and_then(Value::as_str)
                    .ok_or_else(|| Error::invalid("Adoption scan requires a project"))?;
                let root = self
                    .project_roots
                    .iter()
                    .find(|(name, _)| name == project)
                    .map(|(_, root)| root.clone())
                    .ok_or_else(|| {
                        Error::new(ErrorCode::NotFound, "No paired Godot project has that name")
                    })?;
                let count = |name: &str| args.get(name).and_then(Value::as_u64);
                let offset = count("offset").unwrap_or(0) as usize;
                let max_entries = count("max_entries")
                    .map_or(adoption::DEFAULT_MAX_ENTRIES, |value| value as usize);
                let project = project.to_owned();
                tokio::task::spawn_blocking(move || {
                    adoption::scan(&project, &root, offset, max_entries)
                })
                .await
                .map_err(|_| Error::new(ErrorCode::Internal, "Adoption scan task failed"))?
            }
            "driver.godot.snapshot.diff" => {
                Ok(model::semantic_diff(&args["before"], &args["after"]))
            }
            _ => Err(Error::new(
                ErrorCode::Internal,
                "Godot local route invariant violated",
            )),
        }
    }
}
