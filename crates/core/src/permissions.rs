//! `permissions.check / explain / list / revoke`: questions about the project policy that an
//! agent may ask, and the one change it may make, which only narrows.
//!
//! Check and explain resolve every step with [`Broker::decide`], the same decision `execute`
//! makes, and then report it through the pure functions in `semwright_policy::permissions`.
//! Nothing here executes, approves, records use or writes audit. Revoke goes through
//! [`Broker::revoke_project_rule`] / [`Broker::suspend_project_rule`], which also end the session
//! permissions issued under a rule; this module never writes the store itself.
use super::*;
use semwright_policy::TaskLimit;
use semwright_policy::permissions::{
    self as report, Narrowing, OperationFacts, PlannedStep, PolicyState, StepDecision,
};

/// Route statuses that mean the broker cannot say before execution what a step would touch.
fn unresolved_status(status: &str) -> bool {
    matches!(
        status,
        "needs_target"
            | "not_installed"
            | "unknown_command"
            | "unsupported"
            | "stale_reference"
            | "invalid_reference"
            | "unavailable"
    )
}

/// One step as the caller described it, before resolution.
struct Wanted {
    command: String,
    args: Value,
    optional: bool,
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

impl Broker {
    fn permission_state(
        &self,
        session: &str,
    ) -> (PolicyState, Option<project_policy::ActiveProject>) {
        match self
            .projects()
            .and_then(|projects| projects.active(session))
        {
            Some(active) => (
                PolicyState::Confirmed {
                    id: active.id.clone(),
                    digest: active.digest.clone(),
                    held: active.policy.held.clone(),
                },
                Some(active),
            ),
            None => (PolicyState::Missing, None),
        }
    }

    /// Resolve one step without executing it: its route level from route planning, and the
    /// decision from [`Broker::decide_as`] with the same application, program and provider
    /// `execute` uses.
    async fn plan_step(&self, session: &str, index: usize, wanted: &Wanted) -> PlannedStep {
        let planned = self
            .plan_candidate(session, index, &wanted.command, wanted.args.clone())
            .await;
        let status = planned.row["status"].as_str().unwrap_or("unavailable");
        let mut step = PlannedStep {
            index,
            command: wanted.command.clone(),
            optional: wanted.optional,
            facts: None,
            decision: None,
            unresolved: None,
            guarantee: None,
            route_level: planned.row["level"].as_str().map(str::to_string),
        };
        if unresolved_status(status) {
            step.unresolved = planned.row["reason"].as_str().map(str::to_string);
            return step;
        }
        let Invocation {
            capability,
            dynamic_provider,
        } = match self.invocation(&wanted.command) {
            Ok(invocation) => invocation,
            Err(error) => {
                step.unresolved = Some(error.message);
                return step;
            }
        };
        if let Err(error) = reject_reserved_arguments(&wanted.args)
            .and_then(|()| capability.validate_input(&wanted.args))
        {
            step.unresolved = Some(error.message);
            return step;
        }
        let native_ref_capable = capability.metadata.source == SourceKind::Builtin
            || dynamic_provider
                .as_ref()
                .is_some_and(|provider| provider.emits_native_refs());
        let reference = if native_ref_capable {
            match self.resolve_reference(session, &wanted.args) {
                Ok(reference) => reference,
                Err(error) => {
                    step.unresolved = Some(error.message);
                    return step;
                }
            }
        } else {
            None
        };
        let request = ExecuteRequest {
            command: wanted.command.clone(),
            args: wanted.args.clone(),
            dry_run: false,
            backend: None,
        };
        let program = self
            .project_application(session, &capability.metadata, &request, reference.as_ref())
            .await;
        let decision = self.decide_as(
            session,
            &capability.descriptor,
            &capability.metadata,
            &request.args,
            self.application(&request, reference.as_ref(), &capability.metadata),
            program.as_deref(),
            dynamic_provider
                .as_ref()
                .map(|provider| provider.identity.id.as_str()),
        );
        step.facts = decision
            .resolved
            .as_ref()
            .map(|resolved| OperationFacts::from_request(&resolved.request()));
        step.guarantee = decision
            .resolved
            .as_ref()
            .map(|resolved| resolved.guarantee);
        let combined = if decision.combined == Decision::Allow
            && self
                .would_ask_to_replace(session, &capability, &request)
                .await
        {
            Decision::RequireConfirmation
        } else {
            decision.combined
        };
        // What a change reaches in the document is only known when it runs.
        if combined == Decision::Allow
            && let Ok(Some(_)) = self
                .part_of(
                    session,
                    &capability.descriptor,
                    &request.args,
                    &capability.metadata,
                    reference.as_ref(),
                    dynamic_provider.as_deref(),
                )
                .await
        {
            step.unresolved = Some(
                "This task was given a part of the document; the owner is asked when the change reaches anything outside it"
                    .into(),
            );
            return step;
        }
        step.decision = Some(StepDecision {
            global: decision.global,
            project: decision.project,
            combined,
        });
        step
    }

    /// Whether running `request` now would ask because a file is already where it writes. A
    /// check that fails counts as a question, never as permission.
    async fn would_ask_to_replace(
        &self,
        session: &str,
        capability: &semwright_registry::CapabilitySnapshot,
        request: &ExecuteRequest,
    ) -> bool {
        let descriptor = &capability.descriptor;
        if !descriptor.risk.mutates() || capability.metadata.source != SourceKind::Builtin {
            return false;
        }
        let Some(provider) = descriptor
            .backends
            .iter()
            .find_map(|backend| self.provider(backend))
        else {
            return false;
        };
        let context = Context {
            session: session.into(),
            request_id: unique_id(),
            cancellation: CancellationToken::new(),
        };
        match self.existing_file(&provider, &context, request).await {
            Ok(existing) => existing.is_some_and(|file| !file.own),
            Err(_) => true,
        }
    }

    /// The steps a `permissions.check` names: either the caller's list, or a route plan whose
    /// selected route is required and whose other plannable routes are optional alternatives.
    async fn wanted_steps(
        &self,
        session: &str,
        args: &Value,
    ) -> Result<(Vec<Wanted>, Option<Value>)> {
        match (args.get("steps"), args.get("plan")) {
            (Some(steps), None) => {
                let steps = steps
                    .as_array()
                    .ok_or_else(|| Error::invalid("steps must be an array"))?;
                if steps.is_empty() || steps.len() > report::MAX_CHECK_STEPS {
                    return Err(Error::invalid(format!(
                        "A permissions check takes between 1 and {} steps",
                        report::MAX_CHECK_STEPS
                    )));
                }
                let wanted = steps
                    .iter()
                    .map(|step| {
                        let command = step["command"]
                            .as_str()
                            .ok_or_else(|| Error::invalid("Each step needs a command name"))?;
                        Ok(Wanted {
                            command: command.to_string(),
                            args: step.get("args").cloned().unwrap_or_else(empty_object),
                            optional: step["optional"].as_bool().unwrap_or(false),
                        })
                    })
                    .collect::<Result<Vec<_>>>()?;
                Ok((wanted, None))
            }
            (None, Some(plan_args)) => {
                let plan = self.route_plan(session, plan_args).await?;
                let caller: Vec<&Value> = plan_args
                    .get("candidates")
                    .and_then(Value::as_array)
                    .map(|list| list.iter().collect())
                    .unwrap_or_default();
                let mut next_caller = caller.iter();
                let mut wanted = Vec::new();
                for row in plan["candidates"].as_array().into_iter().flatten() {
                    // Semwright-proposed rows carry their arguments; caller rows follow in order.
                    let args = match row.get("args") {
                        Some(args) => args.clone(),
                        None => next_caller
                            .next()
                            .and_then(|candidate| candidate.get("args").cloned())
                            .unwrap_or_else(empty_object),
                    };
                    let Some(command) = row["command"].as_str() else {
                        continue;
                    };
                    wanted.push(Wanted {
                        command: command.to_string(),
                        args,
                        optional: row["status"] != "selected",
                    });
                }
                if wanted.is_empty() {
                    return Err(Error::invalid("The route plan has no candidate to check"));
                }
                Ok((wanted, Some(plan)))
            }
            _ => Err(Error::invalid("Pass either steps or plan")),
        }
    }

    pub(super) async fn permissions_check(&self, session: &str, args: &Value) -> Result<Value> {
        let (wanted, plan) = self.wanted_steps(session, args).await?;
        let mut steps = Vec::with_capacity(wanted.len());
        for (index, step) in wanted.iter().enumerate() {
            steps.push(self.plan_step(session, index, step).await);
        }
        let (state, _) = self.permission_state(session);
        let checked = report::check(state, &steps)?;
        let mut value = serde_json::to_value(checked)?;
        if let Some(plan) = plan {
            value["route_plan"] = plan;
        }
        Ok(value)
    }

    pub(super) async fn permissions_explain(&self, session: &str, args: &Value) -> Result<Value> {
        let wanted = Wanted {
            command: arg_str(args, "command")?.to_string(),
            args: args.get("args").cloned().unwrap_or_else(empty_object),
            optional: false,
        };
        let step = self.plan_step(session, 0, &wanted).await;
        let Some(decision) = &step.decision else {
            return Err(Error::new(
                ErrorCode::Unsupported,
                step.unresolved.unwrap_or_else(|| {
                    "What this command would touch is only known when it runs".into()
                }),
            ));
        };
        let (state, _) = self.permission_state(session);
        let explanation = report::explain(
            state,
            &step.command,
            step.facts.as_ref(),
            decision,
            step.route_level.as_deref(),
            step.guarantee,
        );
        let mut value = serde_json::to_value(explanation)?;
        value["route_level"] = json!(step.route_level);
        Ok(value)
    }

    pub(super) fn permissions_list(&self, session: &str) -> Result<Value> {
        let (state, active) = self.permission_state(session);
        let mut value = serde_json::to_value(report::list(
            state,
            active.as_ref().map(|active| active.policy.as_ref()),
            unix_now(),
        ))?;
        // An edited working file that cannot be read is ignored; the owner should know.
        if let (Some(active), Some(projects)) = (&active, self.projects())
            && let Some(problem) = projects.store().working_problem(&active.id)
        {
            value["working_file_problem"] = json!(problem);
        }
        Ok(value)
    }

    /// Work in a project for the rest of this session. Binding only relaxes operations the broker
    /// itself places inside the project, and a task limit can only narrow. A session that works
    /// under a task limit cannot leave it by switching projects.
    pub(super) async fn permissions_project_use(
        &self,
        session: &str,
        args: &Value,
        cancellation: CancellationToken,
    ) -> Result<Value> {
        let project = arg_str(args, "project")?;
        let task_limit: Option<TaskLimit> = match args.get("task_limit") {
            None | Some(Value::Null) => None,
            Some(value) => Some(
                serde_json::from_value(value.clone())
                    .map_err(|_| Error::invalid("task_limit has apps, folders and read_only"))?,
            ),
        };
        let projects = self
            .projects()
            .ok_or_else(|| Error::unavailable("Project permissions are not configured"))?;
        if let Some(current) = projects.active(session)
            && current.task_limit.is_some()
            && current.id != project
        {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "This session works under a task limit in another project and cannot switch projects",
            ));
        }
        let name = args.get("name").and_then(Value::as_str);
        let root = args.get("root").and_then(Value::as_str);
        match self
            .use_project(session, project, name, root, task_limit, cancellation)
            .await?
        {
            project_policy::Bound::Active(active) => Ok(json!({
                "project": active.id,
                "needs_setup": false,
                "name": active.policy.name,
                "policy": PolicyState::Confirmed {
                    id: active.id.clone(),
                    digest: active.digest.clone(),
                    held: active.policy.held.clone(),
                },
                "task_limit": active.task_limit,
                "note": report::OWNER_ONLY,
            })),
            project_policy::Bound::NeedsSetup => Ok(json!({
                "project": project,
                "needs_setup": true,
                "policy": PolicyState::Missing,
                "note": "This project has no confirmed permission policy yet. Operations keep asking until the owner sets one up in Semwright.",
            })),
        }
    }

    /// Narrow only. A rule is never added, resumed or widened from here.
    pub(super) fn permissions_revoke(&self, session: &str, args: &Value) -> Result<Value> {
        let rules: Vec<String> =
            serde_json::from_value(args.get("rules").cloned().unwrap_or(Value::Null))
                .map_err(|_| Error::invalid("rules must be a list of rule identifiers"))?;
        let how: Narrowing = match args.get("action") {
            None | Some(Value::Null) => Narrowing::Revoke,
            Some(value) => serde_json::from_value(value.clone())
                .map_err(|_| Error::invalid("action is revoke or suspend"))?,
        };
        let (_, active) = self.permission_state(session);
        let active = active.ok_or_else(|| {
            Error::new(
                ErrorCode::PolicyDenied,
                "This session has no project permission policy to narrow",
            )
        })?;
        let targets: Vec<(String, String)> =
            report::narrowing_targets(&active.policy, &rules, how)?
                .into_iter()
                .map(|rule| (rule.id.clone(), rule.describe()))
                .collect();
        let mut done = Vec::with_capacity(targets.len());
        for (rule, scope) in targets {
            match how {
                Narrowing::Revoke => self.revoke_project_rule(&active.id, &rule)?,
                Narrowing::Suspend => {
                    self.suspend_project_rule(&active.id, &rule, "Suspended on request")?
                }
            }
            done.push(json!({"id": rule, "scope": scope}));
        }
        let (state, _) = self.permission_state(session);
        Ok(json!({
            "project": active.id,
            "action": how,
            "rules": done,
            "policy": state,
        }))
    }
}
