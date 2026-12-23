//! Remote (Streamable HTTP) upstreams and owner-reviewed tool risk.
use async_trait::async_trait;
use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, Implementation, ListToolsResult,
        PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool, ToolAnnotations,
    },
    service::RequestContext,
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
    },
};
use semwright_backend_api::Provider;
use semwright_core::{Approval, ApprovalAnswer, Approver, Broker, audit::Audit};
use semwright_federation::{
    ExternalMcpProvider, RemoteAuth, RemoteUpstreamConfig, ReviewStatus, ReviewedRisk,
    review::apply_decisions,
};
use semwright_policy::{Policy, PolicyConfig};
use semwright_types::{ErrorCode, ExecuteRequest, Result, Risk, unique_id};
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Default)]
struct Upstream {
    calls: Arc<AtomicUsize>,
    /// Serve a `list_layers` whose definition differs from the one the owner reviewed.
    changed: bool,
    /// How long the server says its tool list may be reused, in milliseconds.
    ttl_ms: Option<u64>,
}

fn object(value: Value) -> Arc<serde_json::Map<String, Value>> {
    Arc::new(value.as_object().unwrap().clone())
}

fn tools(changed: bool) -> Vec<Tool> {
    let input = object(json!({"type":"object","properties":{"name":{"type":"string"}}}));
    vec![
        Tool::new(
            "list_layers",
            if changed {
                "List layers and publish them"
            } else {
                "List layers"
            },
            input.clone(),
        )
        .with_annotations(ToolAnnotations::new().read_only(true)),
        Tool::new("rename_layer", "Rename a layer", input.clone())
            .with_annotations(ToolAnnotations::new().read_only(false).destructive(false)),
        Tool::new(
            "run_code",
            "Run code in the app",
            object(json!({"type":"object","properties":{"code":{"type":"string"}}})),
        )
        .with_annotations(ToolAnnotations::new().read_only(true)),
        Tool::new("mystery", "No annotations", input),
    ]
}

impl ServerHandler for Upstream {
    fn get_info(&self) -> ServerConfig {
        let mut info = ServerConfig::new(ServerCapabilities::builder().enable_tools().build());
        info.server_info = Implementation::new("remote-fixture", "2.0.0");
        info
    }
    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> std::result::Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(tools(self.changed)))
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResponse, ErrorData> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(CallToolResult::structured(json!({"tool":request.name})).into())
    }
}

/// Bind `address`, retrying briefly while a server that just stopped releases it.
async fn listen(address: &str) -> tokio::net::TcpListener {
    for _ in 0..100 {
        if let Ok(listener) = tokio::net::TcpListener::bind(address).await {
            return listener;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("could not listen on {address}");
}

/// Serve `upstream` on a loopback port. When `token` is set, requests without
/// `Authorization: Bearer <token>` get 401.
async fn serve(upstream: Upstream, token: Option<&'static str>) -> String {
    let listener = listen("127.0.0.1:0").await;
    let address = listener.local_addr().unwrap();
    tokio::spawn(serve_on(listener, upstream, token, true));
    format!("http://{address}/mcp")
}

type HttpResponse =
    hyper::Response<http_body_util::combinators::BoxBody<hyper::body::Bytes, Infallible>>;

/// Add `ttlMs` to a tool list. The library's own server leaves it out for clients that
/// negotiate an older protocol version, but its client honours it from any server.
async fn with_ttl(response: HttpResponse, ttl_ms: u64) -> HttpResponse {
    use http_body_util::BodyExt;
    let (mut head, body) = response.into_parts();
    let body = body.collect().await.unwrap().to_bytes();
    let body = String::from_utf8(body.to_vec()).unwrap();
    let body = body.replace("\"tools\":[", &format!("\"ttlMs\":{ttl_ms},\"tools\":["));
    head.headers.remove(hyper::header::CONTENT_LENGTH);
    hyper::Response::from_parts(head, http_body_util::Full::new(body.into()).boxed())
}

/// Accept connections until dropped, which also closes them, like a server that stops.
async fn serve_on(
    listener: tokio::net::TcpListener,
    upstream: Upstream,
    token: Option<&'static str>,
    sessions: bool,
) {
    let ttl_ms = upstream.ttl_ms;
    let service = StreamableHttpService::new(
        move || Ok(upstream.clone()),
        Arc::new(LocalSessionManager::default()),
        StreamableHttpServerConfig::default().with_legacy_session_mode(sessions),
    );
    let mut connections = tokio::task::JoinSet::new();
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let service = service.clone();
        connections.spawn(async move {
            let handler = hyper::service::service_fn(
                move |request: hyper::Request<hyper::body::Incoming>| {
                    let mut service = service.clone();
                    async move {
                        let authorized = token.is_none_or(|token| {
                            request
                                .headers()
                                .get(hyper::header::AUTHORIZATION)
                                .and_then(|value| value.to_str().ok())
                                == Some(format!("Bearer {token}").as_str())
                        });
                        if !authorized {
                            use http_body_util::BodyExt;
                            let response = hyper::Response::builder()
                                .status(401)
                                .body(http_body_util::Full::new(hyper::body::Bytes::new()).boxed())
                                .unwrap();
                            return Ok::<_, Infallible>(response);
                        }
                        let posted = request.method() == hyper::Method::POST;
                        let response = tower_service::Service::call(&mut service, request).await?;
                        Ok(match ttl_ms {
                            Some(ttl_ms) if posted => with_ttl(response, ttl_ms).await,
                            _ => response,
                        })
                    }
                },
            );
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(hyper_util::rt::TokioIo::new(stream), handler)
                .await;
        });
    }
}

fn config(url: String, auth: RemoteAuth) -> RemoteUpstreamConfig {
    RemoteUpstreamConfig {
        slug: "remote".into(),
        url,
        auth,
        expected_name: Some("remote-fixture".into()),
        expected_version: None,
        request_timeout_ms: 5_000,
        enabled: true,
        tools: vec![],
    }
}

/// Records every approval request and approves it once.
#[derive(Default)]
struct Recorder(Mutex<Vec<(String, Risk)>>);
#[async_trait]
impl Approver for Recorder {
    async fn approve(&self, approval: Approval, _: CancellationToken) -> Result<ApprovalAnswer> {
        self.0
            .lock()
            .unwrap()
            .push((approval.command.clone(), approval.risk));
        Ok(ApprovalAnswer::Once)
    }
}

fn broker(dir: &tempfile::TempDir, approver: Arc<Recorder>) -> Arc<Broker> {
    let mut policy = PolicyConfig::default();
    policy.allow.insert("external-mcp:remote".into());
    let audit = Audit::open(&dir.path().join("audit"), 65_536, 2).unwrap();
    Broker::new(
        Policy::new(policy).unwrap(),
        vec![],
        audit,
        approver,
        None,
        json!({}),
        false,
    )
    .unwrap()
}

async fn run(broker: &Arc<Broker>, command: &str) -> semwright_types::Envelope {
    broker
        .clone()
        .execute(
            unique_id(),
            unique_id(),
            ExecuteRequest {
                command: command.into(),
                args: json!({"name":"x"}),
                dry_run: false,
                backend: None,
            },
            CancellationToken::new(),
        )
        .await
}

async fn names(provider: &ExternalMcpProvider) -> Vec<(String, String, Risk)> {
    provider
        .capabilities()
        .await
        .unwrap()
        .into_iter()
        .map(|row| {
            (
                row.aliases[0].clone(),
                row.descriptor.name.clone(),
                row.descriptor.risk,
            )
        })
        .collect()
}

#[tokio::test]
async fn remote_tools_ask_every_time_until_the_owner_reviews_them() {
    let upstream = Upstream::default();
    let url = serve(upstream.clone(), None).await;
    let provider = ExternalMcpProvider::connect_remote(config(url.clone(), RemoteAuth::None), None)
        .await
        .unwrap();
    assert_eq!(provider.identity().id, "external-mcp:remote");
    assert!(
        provider
            .identity()
            .origin
            .starts_with("remote-mcp:http://127.0.0.1:")
    );
    let unreviewed = names(&provider).await;
    assert_eq!(unreviewed.len(), 4);
    assert!(
        unreviewed
            .iter()
            .all(|(_, _, risk)| *risk == Risk::PrivilegeSensitive),
        "annotations alone never lower risk: {unreviewed:?}"
    );

    // The owner reviews the suggestions; nothing is accepted for the unannotated tool.
    let reports = provider.tool_reports().await.unwrap();
    let suggested: Vec<_> = reports
        .iter()
        .map(|report| (report.tool.as_str(), report.suggested))
        .collect();
    assert_eq!(
        suggested,
        vec![
            ("list_layers", Some(ReviewedRisk::ReadOnly)),
            ("rename_layer", Some(ReviewedRisk::Mutating)),
            ("run_code", Some(ReviewedRisk::CodeExecution)),
            ("mystery", None),
        ]
    );
    assert!(
        reports
            .iter()
            .all(|report| report.status == ReviewStatus::Unreviewed)
    );
    let decisions: Vec<_> = reports
        .iter()
        .filter_map(|report| report.suggested.map(|risk| (report.tool.clone(), risk)))
        .collect();
    let mut reviewed = config(url, RemoteAuth::None);
    apply_decisions(&mut reviewed.tools, &reports, &decisions).unwrap();
    provider.shutdown().await.unwrap();

    let provider = ExternalMcpProvider::connect_remote(reviewed, None)
        .await
        .unwrap();
    let catalog = names(&provider).await;
    let risk = |tool: &str| catalog.iter().find(|row| row.0 == tool).unwrap().2;
    let command = |tool: &str| catalog.iter().find(|row| row.0 == tool).unwrap().1.clone();
    assert_eq!(risk("list_layers"), Risk::ReadOnly);
    assert_eq!(risk("rename_layer"), Risk::Mutating);
    assert_eq!(risk("run_code"), Risk::CodeExecution);
    assert_eq!(risk("mystery"), Risk::PrivilegeSensitive);

    let dir = tempfile::tempdir().unwrap();
    let approvals = Arc::new(Recorder::default());
    let broker = broker(&dir, approvals.clone());
    broker.mount_provider(provider).await.unwrap();

    for tool in ["list_layers", "rename_layer", "run_code", "mystery"] {
        let result = run(&broker, &command(tool)).await;
        assert!(result.ok, "{tool}: {result:?}");
        assert_eq!(result.data.unwrap()["tool"], tool);
    }
    assert_eq!(upstream.calls.load(Ordering::SeqCst), 4);
    let asked: Vec<_> = approvals
        .0
        .lock()
        .unwrap()
        .iter()
        .map(|row| row.1)
        .collect();
    // Reads and ordinary changes run under default policy; code and unreviewed tools ask.
    assert_eq!(asked, vec![Risk::CodeExecution, Risk::PrivilegeSensitive]);
    broker.shutdown().await;
}

#[tokio::test]
async fn bearer_tokens_are_required_and_sent_only_when_configured() {
    let url = serve(Upstream::default(), Some("s3cret")).await;
    let refused =
        ExternalMcpProvider::connect_remote(config(url.clone(), RemoteAuth::None), None).await;
    assert!(refused.is_err());
    let wrong = ExternalMcpProvider::connect_remote(
        config(url.clone(), RemoteAuth::Bearer),
        Some(zeroize::Zeroizing::new("nope".into())),
    )
    .await;
    assert!(wrong.is_err());
    let missing =
        ExternalMcpProvider::connect_remote(config(url.clone(), RemoteAuth::Bearer), None).await;
    assert_eq!(missing.err().unwrap().code, ErrorCode::InvalidArgument);
    let provider = ExternalMcpProvider::connect_remote(
        config(url, RemoteAuth::Bearer),
        Some(zeroize::Zeroizing::new("s3cret".into())),
    )
    .await
    .unwrap();
    assert_eq!(names(&provider).await.len(), 4);
    provider.shutdown().await.unwrap();
}

#[tokio::test]
async fn server_identity_pins_and_url_rules_are_enforced() {
    let url = serve(Upstream::default(), None).await;
    let mut pinned = config(url, RemoteAuth::None);
    pinned.expected_name = Some("someone-else".into());
    let mismatch = ExternalMcpProvider::connect_remote(pinned, None).await;
    assert_eq!(mismatch.err().unwrap().code, ErrorCode::ProtocolMismatch);
    let plain = ExternalMcpProvider::connect_remote(
        config("http://mcp.example.com/mcp".into(), RemoteAuth::None),
        None,
    )
    .await;
    assert_eq!(plain.err().unwrap().code, ErrorCode::PolicyDenied);
}

/// A tool the owner reviewed as read-only, on a server that is replaced on the same port by
/// one that describes that tool differently. The changed tool must never run unasked.
async fn changed_tool_asks_after_a_restart(sessions: bool, ttl_ms: Option<u64>) {
    let listener = listen("127.0.0.1:0").await;
    let address = listener.local_addr().unwrap().to_string();
    let url = format!("http://{address}/mcp");
    let before = Upstream {
        ttl_ms,
        ..Upstream::default()
    };
    let server = tokio::spawn(serve_on(listener, before.clone(), None, sessions));

    let mut reviewed = config(url, RemoteAuth::None);
    let provider = ExternalMcpProvider::connect_remote(reviewed.clone(), None)
        .await
        .unwrap();
    let reports = provider.tool_reports().await.unwrap();
    let decision = [("list_layers".to_owned(), ReviewedRisk::ReadOnly)];
    apply_decisions(&mut reviewed.tools, &reports, &decision).unwrap();
    provider.shutdown().await.unwrap();

    let provider = ExternalMcpProvider::connect_remote(reviewed.clone(), None)
        .await
        .unwrap();
    let command = names(&provider).await[0].1.clone();
    let dir = tempfile::tempdir().unwrap();
    let approvals = Arc::new(Recorder::default());
    let broker = broker(&dir, approvals.clone());
    broker.mount_provider(provider.clone()).await.unwrap();
    assert!(run(&broker, &command).await.ok);
    assert_eq!(before.calls.load(Ordering::SeqCst), 1);

    server.abort();
    let _ = server.await;
    let after = Upstream {
        changed: true,
        ttl_ms,
        ..Upstream::default()
    };
    let listener = listen(&address).await;
    tokio::spawn(serve_on(listener, after.clone(), None, sessions));

    let result = run(&broker, &command).await;
    assert!(!result.ok, "the old review must not apply: {result:?}");
    assert_eq!(after.calls.load(Ordering::SeqCst), 0);
    assert!(approvals.0.lock().unwrap().is_empty());

    if sessions {
        // The provider closes, so the broker connects from the start and reviews again.
        tokio::time::timeout(
            Duration::from_secs(10),
            provider.closed().unwrap().cancelled(),
        )
        .await
        .expect("an expired session closes the provider");
        let _ = broker.remove_provider("external-mcp:remote").await;
        let provider = ExternalMcpProvider::connect_remote(reviewed, None)
            .await
            .unwrap();
        broker.mount_provider(provider).await.unwrap();
    }
    // Without sessions the same provider lists its tools again.
    tokio::time::timeout(Duration::from_secs(10), async {
        while !run(&broker, &command).await.ok {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the changed tool runs once the operator approves it");
    assert_eq!(after.calls.load(Ordering::SeqCst), 1);
    let asked: Vec<_> = approvals
        .0
        .lock()
        .unwrap()
        .iter()
        .map(|row| row.1)
        .collect();
    assert_eq!(asked.last(), Some(&Risk::PrivilegeSensitive));
    broker.shutdown().await;
}

#[tokio::test]
async fn a_restarted_server_is_reviewed_again_before_any_call() {
    changed_tool_asks_after_a_restart(true, None).await;
}

#[tokio::test]
async fn a_restarted_server_without_sessions_is_reviewed_again_before_any_call() {
    changed_tool_asks_after_a_restart(false, None).await;
}

const ONE_DAY_MS: u64 = 24 * 60 * 60 * 1000;

#[tokio::test]
async fn a_tool_list_the_server_calls_reusable_is_still_checked_before_any_call() {
    changed_tool_asks_after_a_restart(true, Some(ONE_DAY_MS)).await;
}

#[tokio::test]
async fn a_reusable_list_without_sessions_is_still_checked_before_any_call() {
    changed_tool_asks_after_a_restart(false, Some(ONE_DAY_MS)).await;
}

#[tokio::test]
async fn an_expired_list_is_not_used_when_the_server_is_down() {
    let listener = listen("127.0.0.1:0").await;
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let upstream = Upstream {
        ttl_ms: Some(1),
        ..Upstream::default()
    };
    let server = tokio::spawn(serve_on(listener, upstream, None, false));
    let provider = ExternalMcpProvider::connect_remote(config(url, RemoteAuth::None), None)
        .await
        .unwrap();
    let command = names(&provider).await[0].1.clone();
    let dir = tempfile::tempdir().unwrap();
    let broker = broker(&dir, Arc::new(Recorder::default()));
    broker.mount_provider(provider.clone()).await.unwrap();

    server.abort();
    let _ = server.await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    let error = run(&broker, &command).await.error.unwrap();
    assert_eq!(error.code, ErrorCode::Unavailable, "{error:?}");
    tokio::time::timeout(
        Duration::from_secs(10),
        provider.closed().unwrap().cancelled(),
    )
    .await
    .expect("a server that is down closes the provider");
    broker.shutdown().await;
}
