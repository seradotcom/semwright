//! Up-front route planning across execution levels.
//!
//! A plan answers "which route would run, at what level, and why the others would not" before
//! anything executes. It reuses `Broker::choose`, the same selection execution performs, so a
//! plan cannot describe a route that execution would not take. Planning never executes,
//! retries or escalates: moving to another level is a new, explicit request by the caller and
//! is only legitimate when the failed route provably produced no effect.
//!
//! Callers either propose the candidates themselves or name an intent; for an intent Semwright
//! proposes the equivalent routes it knows at every level (see `route_intents`), plans each one
//! the same way, and reports what a route still needs when it cannot be planned yet.
use super::*;

/// Upper bound on planned alternatives, caller-proposed plus Semwright-proposed; plans are
/// explanations, not searches.
const MAX_CANDIDATES: usize = 8;

/// Execution level, from the most precise route to the least.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RouteLevel {
    /// Implemented by the broker itself; not an application route.
    Broker,
    /// Typed native operation of an application or the operating system.
    Native,
    /// Structured protocol owned by the application (its API, an MCP server, CDP).
    AppApi,
    /// Accessibility elements addressed through a live reference.
    Accessibility,
    /// Coordinates, synthesized input and screen pixels.
    PixelInput,
}
impl RouteLevel {
    pub(super) fn rank(self) -> u8 {
        match self {
            Self::Broker => 0,
            Self::Native => 1,
            Self::AppApi => 2,
            Self::Accessibility => 3,
            Self::PixelInput => 4,
        }
    }
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Broker => "broker",
            Self::Native => "native",
            Self::AppApi => "app_api",
            Self::Accessibility => "accessibility",
            Self::PixelInput => "pixel_input",
        }
    }
    /// What the caller can rely on when the route reports success.
    pub(super) fn fidelity(self) -> RouteFidelity {
        match self {
            Self::Broker => RouteFidelity::Broker,
            Self::Native => RouteFidelity::Exact,
            Self::AppApi => RouteFidelity::Structured,
            Self::Accessibility => RouteFidelity::Semantic,
            Self::PixelInput => RouteFidelity::Visual,
        }
    }
    fn reason(self) -> &'static str {
        match self {
            Self::Broker => "Implemented by the broker; no application route is involved",
            Self::Native => "Typed native operation; results come from the application's own state",
            Self::AppApi => {
                "Application-owned structured protocol; fidelity is bounded by that provider's contract"
            }
            Self::Accessibility => {
                "Accessibility element bound to a live reference; the application's data model is not observed"
            }
            Self::PixelInput => {
                "Synthesized input or pixels; the target is confirmed only by focus and observation"
            }
        }
    }
}

/// Shadow-governed commands drive an application's own MCP against a copy; the broker hosts
/// the controller, but the route that produces the effect is the application's API. Only the
/// compiled-in controller qualifies: a dynamic provider cannot acquire this classification, or
/// the right to report a tranche, by choosing a `governed.` name.
fn shadow_governed(command: &str, route: &str, source: SourceKind) -> bool {
    source == SourceKind::Builtin && route == "core" && command.starts_with("governed.")
}

/// Classify from host-assigned facts only: the route the broker selected, the command family
/// and the provider kind recorded by the composition root, never an upstream self-description.
pub(super) fn route_level(command: &str, route: &str, source: SourceKind) -> RouteLevel {
    if shadow_governed(command, route, source) {
        return RouteLevel::AppApi;
    }
    if route == "core" {
        return RouteLevel::Broker;
    }
    match source {
        SourceKind::ExternalMcp | SourceKind::Plugin => return RouteLevel::AppApi,
        SourceKind::Driver => return RouteLevel::Native,
        SourceKind::Builtin | SourceKind::Recipe => {}
    }
    let family = command.split('.').next().unwrap_or_default();
    match family {
        "ui" => RouteLevel::Accessibility,
        "input" | "pointer" | "screen" | "portal" => RouteLevel::PixelInput,
        _ if route == "chromium" => RouteLevel::AppApi,
        _ => RouteLevel::Native,
    }
}

/// Fidelity known before execution. A shadow-governed effect is only classified once its plan
/// exists, so until then the weakest governed tranche is the honest bound.
pub(super) fn planned_fidelity(
    command: &str,
    route: &str,
    source: SourceKind,
    level: RouteLevel,
) -> RouteFidelity {
    if shadow_governed(command, route, source) {
        RouteFidelity::OpaqueAdopt
    } else {
        level.fidelity()
    }
}

/// Fidelity of a route that completed successfully. The compiled-in governed controller is
/// broker-owned, so the tranche it reports for the applied plan is trusted; anything else keeps
/// the conservative bound, and every other route ignores payload claims.
pub(super) fn executed_fidelity(
    command: &str,
    route: &str,
    source: SourceKind,
    level: RouteLevel,
    data: Option<&Value>,
) -> RouteFidelity {
    if !shadow_governed(command, route, source) {
        return level.fidelity();
    }
    data.and_then(|data| data.get("route_fidelity"))
        .and_then(|value| serde_json::from_value::<RouteFidelity>(value.clone()).ok())
        .filter(|fidelity| {
            matches!(
                fidelity,
                RouteFidelity::TypedAfterShadow
                    | RouteFidelity::BulkAfterShadow
                    | RouteFidelity::OpaqueAdopt
            )
        })
        .unwrap_or(RouteFidelity::OpaqueAdopt)
}

pub(super) struct PlannedCandidate {
    pub(super) row: Value,
    level: Option<RouteLevel>,
    eligible: bool,
    proposer: Proposer,
}

/// Where a candidate came from: the caller asserts equivalence, Semwright declares it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Proposer {
    Caller,
    Semwright,
}

impl Broker {
    pub(super) async fn route_plan(&self, session: &str, args: &Value) -> Result<Value> {
        let caller = match args.get("candidates") {
            None | Some(Value::Null) => &[][..],
            Some(value) => value
                .as_array()
                .ok_or_else(|| Error::invalid("candidates must be an array"))?
                .as_slice(),
        };
        let intent = match args.get("intent").and_then(Value::as_str) {
            Some(name) => Some(route_intents::intent(name).ok_or_else(|| {
                Error::invalid(format!(
                    "Unknown intent {name}; known intents: {}",
                    route_intents::intent_names().collect::<Vec<_>>().join(", ")
                ))
            })?),
            None if args.get("intent").is_some_and(|value| !value.is_null()) => {
                return Err(Error::invalid("intent must be a string"));
            }
            None => None,
        };
        if intent.is_none() && (caller.is_empty() || caller.len() > MAX_CANDIDATES) {
            return Err(Error::invalid(format!(
                "Provide an intent or between 1 and {MAX_CANDIDATES} candidate commands"
            )));
        }
        let target = route_intents::IntentTarget::from_value(args.get("target"));
        let value = args.get("value").cloned().unwrap_or(Value::Null);

        let mut planned = Vec::new();
        if let Some(intent) = intent {
            debug_assert!(intent.routes.len() <= route_intents::MAX_INTENT_ROUTES);
            for route in intent.routes {
                let index = planned.len();
                let proposal = (route.build)(&target, &value);
                let mut candidate = match proposal {
                    route_intents::Proposal::NotApplicable => continue,
                    route_intents::Proposal::Ready(route_args) => {
                        let mut candidate = self
                            .plan_candidate(session, index, route.command, route_args.clone())
                            .await;
                        if candidate.row["status"] == "unknown_command" {
                            candidate.row["status"] = json!("not_installed");
                            candidate.row["reason"] = json!(format!(
                                "No provider offers {}; connect it to use this {} route",
                                route.command,
                                route.level.name()
                            ));
                        }
                        candidate.row["args"] = route_args;
                        candidate
                    }
                    route_intents::Proposal::NeedsTarget {
                        missing,
                        resolve_with,
                    } => self.unresolved_candidate(index, route, missing, resolve_with),
                };
                candidate.row["proposed_by"] = json!("semwright");
                if let Some(note) = route.note {
                    candidate.row["note"] = json!(note);
                }
                candidate.proposer = Proposer::Semwright;
                planned.push(candidate);
            }
        }
        if planned.len() + caller.len() > MAX_CANDIDATES {
            return Err(Error::invalid(format!(
                "Semwright proposed {} routes for this intent; add at most {} candidate commands",
                planned.len(),
                MAX_CANDIDATES - planned.len()
            )));
        }
        for candidate in caller {
            let index = planned.len();
            let command = candidate["command"]
                .as_str()
                .ok_or_else(|| Error::invalid("Each candidate needs a command name"))?;
            let candidate_args = candidate.get("args").cloned().unwrap_or_else(empty_object);
            let mut candidate = self
                .plan_candidate(session, index, command, candidate_args)
                .await;
            if intent.is_some() {
                candidate.row["proposed_by"] = json!("caller");
            }
            planned.push(candidate);
        }
        // Lowest level wins; ties keep proposal order (Semwright's routes first, in the order the
        // intent declares them, then the caller's) so preference within a level is explicit.
        let mut ladder: Vec<usize> = planned
            .iter()
            .enumerate()
            .filter(|(_, candidate)| candidate.eligible)
            .map(|(index, _)| index)
            .collect();
        ladder.sort_by_key(|index| {
            (
                planned[*index].level.map_or(u8::MAX, RouteLevel::rank),
                *index,
            )
        });
        let winner = ladder.first().copied();
        let equivalence = match (
            planned.iter().any(|c| c.proposer == Proposer::Semwright),
            planned.iter().any(|c| c.proposer == Proposer::Caller),
        ) {
            (true, false) => "declared_by_semwright",
            (true, true) => "mixed",
            _ => "asserted_by_caller",
        };
        let mut rows = Vec::with_capacity(planned.len());
        for (index, candidate) in planned.into_iter().enumerate() {
            let mut row = candidate.row;
            if Some(index) == winner {
                row["status"] = json!("selected");
            }
            rows.push(row);
        }
        let selected = winner.map(|index| rows[index].clone());
        let mut plan = json!({
            "schema_version": 1,
            "selected": selected,
            "candidates": rows,
            "equivalence": equivalence,
            "escalation": {
                "automatic": false,
                "allowed_after": ["unavailable_before_dispatch", "unsupported_before_effect"],
                "forbidden_after": [
                    "policy_denied",
                    "permission_denied",
                    "stale_reference",
                    "conflict",
                    "cancelled",
                    "outcome_unknown"
                ],
                "how": "Plan again without the failed candidate, then execute the new selection explicitly"
            },
            "execution_rechecks": true
        });
        if let Some(intent) = intent {
            plan["intent"] = json!({"name": intent.name, "description": intent.description});
            // The order an explicit escalation would follow; nothing here runs on its own.
            plan["escalation"]["ladder"] = json!(ladder);
        }
        Ok(plan)
    }

    /// A Semwright-proposed route that cannot be planned until the caller supplies its target.
    /// It is never selected: planning it without the target would describe a different call.
    fn unresolved_candidate(
        &self,
        index: usize,
        route: &route_intents::IntentRoute,
        missing: &str,
        resolve_with: Option<(&'static str, Value)>,
    ) -> PlannedCandidate {
        let installed = self.invocation(route.command).is_ok();
        let (status, reason) = if installed {
            let how = match &resolve_with {
                Some((command, _)) => format!("run {command} and plan again with the result"),
                None => "supply it and plan again".to_owned(),
            };
            (
                "needs_target",
                format!(
                    "This {} route needs target.{missing}; {how}",
                    route.level.name()
                ),
            )
        } else {
            (
                "not_installed",
                format!(
                    "No provider offers {}; connect it to use this {} route",
                    route.command,
                    route.level.name()
                ),
            )
        };
        PlannedCandidate {
            row: json!({
                "index": index,
                "command": route.command,
                "route": null,
                "provider_id": null,
                "route_level": route.level.rank(),
                "level": route.level.name(),
                "fidelity": route.level.fidelity(),
                "status": status,
                "reason": reason,
                "missing": missing,
                "resolve_with": resolve_with.filter(|_| installed).map(|(command, args)| {
                    json!({"command": command, "args": args})
                }),
            }),
            level: Some(route.level),
            eligible: false,
            proposer: Proposer::Semwright,
        }
    }

    pub(super) async fn plan_candidate(
        &self,
        session: &str,
        index: usize,
        command: &str,
        args: Value,
    ) -> PlannedCandidate {
        let rejected = |status: &str, reason: String| PlannedCandidate {
            row: json!({
                "index": index,
                "command": command,
                "route": null,
                "provider_id": null,
                "route_level": null,
                "level": null,
                "fidelity": null,
                "status": status,
                "reason": reason,
            }),
            level: None,
            eligible: false,
            proposer: Proposer::Caller,
        };
        let invocation = match self.invocation(command) {
            Ok(invocation) => invocation,
            Err(error) if error.code == ErrorCode::NotFound => {
                return rejected("unknown_command", error.message);
            }
            Err(error) => return rejected("unavailable", error.message),
        };
        let capability = &invocation.capability;
        if capability.metadata.source == SourceKind::Recipe {
            return rejected(
                "unsupported",
                "Promoted workflows span several routes; plan their steps individually".into(),
            );
        }
        let native_ref_capable = capability.metadata.source == SourceKind::Builtin
            || invocation
                .dynamic_provider
                .as_ref()
                .is_some_and(|provider| provider.emits_native_refs());
        let reference = if native_ref_capable {
            match self.resolve_reference(session, &args) {
                Ok(reference) => reference,
                Err(error) if error.code == ErrorCode::StaleReference => {
                    return rejected("stale_reference", error.message);
                }
                Err(error) => return rejected("invalid_reference", error.message),
            }
        } else {
            None
        };
        let request = ExecuteRequest {
            command: command.into(),
            args,
            dry_run: false,
            backend: None,
        };
        let route = match self
            .choose(
                &capability.descriptor,
                &request,
                reference.as_ref(),
                invocation.dynamic_provider.as_ref(),
            )
            .await
        {
            Ok(route) => route,
            Err(error) => {
                let status = match error.code {
                    ErrorCode::Unsupported => "unsupported",
                    ErrorCode::PolicyDenied | ErrorCode::PermissionDenied => "policy_denied",
                    ErrorCode::StaleReference => "stale_reference",
                    _ => "unavailable",
                };
                return rejected(status, error.message);
            }
        };
        let provider_id = match &invocation.dynamic_provider {
            Some(provider) => Some(provider.identity.id.clone()),
            None if route == "core" => Some("semwright-core".to_owned()),
            None => self.provider(&route).map(|lease| lease.identity.id.clone()),
        };
        let level = route_level(command, &route, capability.metadata.source);
        let fidelity = planned_fidelity(command, &route, capability.metadata.source, level);
        let policy_preview =
            self.catalog_policy_preview(&capability.descriptor, &capability.metadata);
        let denied = policy_preview["state"] == "deny";
        let (status, reason) = if denied {
            ("policy_denied", policy_preview["reason"].clone())
        } else {
            ("eligible", json!(level.reason()))
        };
        let mut row = json!({
            "index": index,
            "command": command,
            "route": route,
            "provider_id": provider_id,
            "route_level": level.rank(),
            "level": level.name(),
            "fidelity": fidelity,
            "status": status,
            "reason": reason,
            "risk": capability.descriptor.risk,
            "policy_preview": policy_preview,
        });
        if route == "fake" {
            row["fixture"] = json!(true);
        }
        PlannedCandidate {
            row,
            level: Some(level),
            eligible: !denied,
            proposer: Proposer::Caller,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_follow_the_route_ladder() {
        let builtin = SourceKind::Builtin;
        assert_eq!(
            route_level("route.plan", "core", builtin),
            RouteLevel::Broker
        );
        assert_eq!(
            route_level("blender.object.transform", "blender", builtin),
            RouteLevel::Native
        );
        assert_eq!(
            route_level(
                "external.blender.set_transform",
                "external-mcp:blender",
                SourceKind::ExternalMcp
            ),
            RouteLevel::AppApi
        );
        assert_eq!(
            route_level("browser.dom.query", "chromium", builtin),
            RouteLevel::AppApi
        );
        assert_eq!(
            route_level("ui.invoke", "windows", builtin),
            RouteLevel::Accessibility
        );
        assert_eq!(
            route_level("pointer.click", "windows", builtin),
            RouteLevel::PixelInput
        );
        assert_eq!(
            route_level("screen.capture", "portal", builtin),
            RouteLevel::PixelInput
        );
        // Recognized text is inferred from pixels: never ranked with accessibility.
        assert_eq!(
            route_level("screen.read_elements", "windows", builtin),
            RouteLevel::PixelInput
        );
        assert_eq!(
            route_level("window.move", "windows", builtin),
            RouteLevel::Native
        );
    }

    #[test]
    fn fidelity_degrades_with_level() {
        let ladder = [
            RouteLevel::Native,
            RouteLevel::AppApi,
            RouteLevel::Accessibility,
            RouteLevel::PixelInput,
        ];
        let fidelity: Vec<_> = ladder.iter().map(|level| level.fidelity()).collect();
        assert_eq!(
            fidelity,
            [
                RouteFidelity::Exact,
                RouteFidelity::Structured,
                RouteFidelity::Semantic,
                RouteFidelity::Visual
            ]
        );
        assert!(
            ladder
                .windows(2)
                .all(|pair| pair[0].rank() < pair[1].rank())
        );
    }

    #[test]
    fn shadow_governed_routes_are_app_api_bounded_by_their_weakest_tranche() {
        let builtin = SourceKind::Builtin;
        let level = route_level("governed.apply", "core", builtin);
        assert_eq!(level, RouteLevel::AppApi);
        assert_eq!(
            planned_fidelity("governed.apply", "core", builtin, level),
            RouteFidelity::OpaqueAdopt
        );
        let typed = json!({"route_fidelity":"typed_after_shadow"});
        assert_eq!(
            executed_fidelity("governed.apply", "core", builtin, level, Some(&typed)),
            RouteFidelity::TypedAfterShadow
        );
        // A governed controller cannot claim a ladder fidelity it did not earn.
        let forged = json!({"route_fidelity":"exact"});
        assert_eq!(
            executed_fidelity("governed.apply", "core", builtin, level, Some(&forged)),
            RouteFidelity::OpaqueAdopt
        );
        // Ordinary routes ignore payload claims entirely.
        let claim = json!({"route_fidelity":"exact"});
        assert_eq!(
            executed_fidelity(
                "ui.invoke",
                "windows",
                builtin,
                RouteLevel::Accessibility,
                Some(&claim)
            ),
            RouteFidelity::Semantic
        );
        assert_eq!(
            RouteFidelity::governed(0, 0),
            RouteFidelity::TypedAfterShadow
        );
        assert_eq!(
            RouteFidelity::governed(3, 0),
            RouteFidelity::BulkAfterShadow
        );
        assert_eq!(RouteFidelity::governed(3, 1), RouteFidelity::OpaqueAdopt);
    }

    #[test]
    fn non_builtin_governed_names_get_the_ordinary_ladder_and_no_tranche() {
        let tranche = json!({"route_fidelity":"typed_after_shadow"});
        for (route, source, expected) in [
            (
                "external-mcp:mimic",
                SourceKind::ExternalMcp,
                RouteLevel::AppApi,
            ),
            ("plugin", SourceKind::Plugin, RouteLevel::AppApi),
            ("driver:mimic", SourceKind::Driver, RouteLevel::Native),
        ] {
            let level = route_level("governed.apply", route, source);
            assert_eq!(level, expected, "{route}");
            assert_eq!(
                planned_fidelity("governed.apply", route, source, level),
                level.fidelity()
            );
            assert_eq!(
                executed_fidelity("governed.apply", route, source, level, Some(&tranche)),
                level.fidelity(),
                "{route} must not report a governed tranche"
            );
        }
        // A builtin command that merely shares the prefix but is not broker-hosted is not governed.
        let level = route_level("governed.apply", "blender", SourceKind::Builtin);
        assert_eq!(level, RouteLevel::Native);
        assert_eq!(
            executed_fidelity(
                "governed.apply",
                "blender",
                SourceKind::Builtin,
                level,
                Some(&tranche)
            ),
            RouteFidelity::Exact
        );
    }
}
