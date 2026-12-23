//! Keep owner-configured remote MCP upstreams connected.
//!
//! A remote server is often an application's own endpoint on this computer, so it comes
//! and goes with the application. The broker never waits for it at startup: each remote
//! upstream gets a task that connects when the server is reachable, mounts it, and after a
//! disconnect, or after the broker refuses a new tool list, removes the stale provider and tries again with capped backoff. Every
//! reconnection is a fresh MCP session whose tool catalog is reviewed against the owner's
//! pinned fingerprints again; no call is replayed.
use semwright_backend_api::Provider;
use semwright_core::Broker;
use semwright_federation::{ExternalMcpProvider, RemoteAuth, RemoteUpstreamConfig, remote};
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;

const FIRST_RETRY: Duration = Duration::from_secs(2);
const LAST_RETRY: Duration = Duration::from_secs(60);

pub(crate) async fn supervise(
    broker: Arc<Broker>,
    config: RemoteUpstreamConfig,
    registry: PathBuf,
    stop: CancellationToken,
) {
    let id = format!("external-mcp:{}", config.slug);
    let mut delay = FIRST_RETRY;
    let mut reported = false;
    loop {
        let token = match config.auth {
            RemoteAuth::None => Ok(None),
            RemoteAuth::Bearer => remote::load_token(&registry, &config.slug).map(Some),
        };
        let connected = match token {
            Ok(token) => tokio::select! {
                _ = stop.cancelled() => return,
                result = ExternalMcpProvider::connect_remote(config.clone(), token) => result,
            },
            Err(error) => Err(error),
        };
        match connected {
            Ok(provider) => {
                let closed = provider.closed().unwrap_or_default();
                match broker.mount_provider(provider.clone()).await {
                    Ok(_) => {
                        tracing::info!(provider = %id, "remote MCP upstream connected");
                        delay = FIRST_RETRY;
                        reported = false;
                        tokio::select! {
                            _ = stop.cancelled() => return,
                            _ = closed.cancelled() => {}
                        }
                        tracing::warn!(provider = %id, "remote MCP upstream disconnected");
                        let _ = broker.remove_provider(&id).await;
                    }
                    Err(error) => {
                        let _ = provider.shutdown().await;
                        if reported {
                            tracing::debug!(provider = %id, code = ?error.code, "remote MCP upstream still could not be mounted");
                        } else {
                            tracing::warn!(provider = %id, code = ?error.code, "remote MCP upstream could not be mounted; will retry");
                            reported = true;
                        }
                    }
                }
            }
            Err(error) => {
                // Log the first failure of a streak at warn level and the rest at debug, so an
                // application that is simply closed does not flood the broker log.
                if reported {
                    tracing::debug!(provider = %id, code = ?error.code, "remote MCP upstream still unavailable");
                } else {
                    tracing::warn!(provider = %id, code = ?error.code, message = %error.message, "remote MCP upstream unavailable; will retry");
                    reported = true;
                }
            }
        }
        tokio::select! {
            _ = stop.cancelled() => return,
            _ = tokio::time::sleep(delay) => {}
        }
        delay = (delay * 2).min(LAST_RETRY);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use semwright_backend_api::Provider;
    use semwright_core::{NoApprover, audit::Audit};
    use semwright_federation::{ReviewedRisk, review::apply_decisions};
    use semwright_policy::{Policy, PolicyConfig};
    use semwright_types::{Envelope, ExecuteRequest, unique_id};
    use serde_json::{Value, json};
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
    };

    fn answer(request: &Value, refused: bool) -> Option<Value> {
        let id = request.get("id")?;
        let result = match request["method"].as_str()? {
            "initialize" => json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "app", "version": "1.0.0"},
            }),
            "tools/list" => json!({"tools": [{
                "name": "list_layers",
                "description": "List layers",
                // The broker does not accept a schema whose type is a number.
                "inputSchema": {"type": "object", "properties": {
                    "name": {"type": if refused { json!(5) } else { json!("string") }},
                }},
            }]}),
            "tools/call" => json!({"content": [], "structuredContent": {"layers": 3}}),
            _ => {
                return Some(json!({"jsonrpc": "2.0", "id": id,
                    "error": {"code": -32601, "message": "Method not found"}}));
            }
        };
        Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
    }

    /// Answer one HTTP request with plain JSON, like a server without sessions.
    async fn respond(mut stream: TcpStream, refused: Arc<AtomicBool>) -> std::io::Result<()> {
        let mut data = Vec::new();
        let body = loop {
            let mut chunk = [0_u8; 4096];
            let read = stream.read(&mut chunk).await?;
            if read == 0 {
                return Ok(());
            }
            data.extend_from_slice(&chunk[..read]);
            let text = String::from_utf8_lossy(&data).into_owned();
            let Some((head, body)) = text.split_once("\r\n\r\n") else {
                continue;
            };
            let length = head
                .lines()
                .filter_map(|line| line.split_once(':'))
                .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                .and_then(|(_, value)| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if body.len() >= length {
                break body.to_owned();
            }
        };
        let reply = serde_json::from_str::<Value>(&body)
            .ok()
            .map(|request| answer(&request, refused.load(Ordering::SeqCst)));
        let (status, body) = match reply {
            Some(Some(reply)) => ("200 OK", reply.to_string()),
            Some(None) => ("202 Accepted", String::new()),
            None => ("405 Method Not Allowed", String::new()),
        };
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(response.as_bytes()).await?;
        stream.shutdown().await
    }

    async fn call(broker: &Arc<Broker>, command: &str) -> Envelope {
        let request = ExecuteRequest {
            command: command.into(),
            args: json!({"name": "x"}),
            dry_run: false,
            backend: None,
        };
        broker
            .clone()
            .execute(unique_id(), unique_id(), request, CancellationToken::new())
            .await
    }

    async fn wait_until_it_runs(broker: &Arc<Broker>, command: &str) {
        tokio::time::timeout(Duration::from_secs(40), async {
            while !call(broker, command).await.ok {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("the tool is available");
    }

    #[tokio::test]
    async fn a_refused_tool_list_does_not_need_a_broker_restart() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let refused = Arc::new(AtomicBool::new(false));
        let state = refused.clone();
        let server = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(respond(stream, state.clone()));
            }
        });
        let mut config = RemoteUpstreamConfig {
            slug: "app".into(),
            url,
            auth: RemoteAuth::None,
            expected_name: None,
            expected_version: None,
            request_timeout_ms: 5_000,
            enabled: true,
            tools: vec![],
        };
        let provider = ExternalMcpProvider::connect_remote(config.clone(), None)
            .await
            .unwrap();
        let reports = provider.tool_reports().await.unwrap();
        let decision = [("list_layers".to_owned(), ReviewedRisk::ReadOnly)];
        apply_decisions(&mut config.tools, &reports, &decision).unwrap();
        let command = provider.capabilities().await.unwrap()[0]
            .descriptor
            .name
            .clone();
        provider.shutdown().await.unwrap();

        let directory = tempfile::tempdir().unwrap();
        let mut policy = PolicyConfig::default();
        policy.allow.insert("external-mcp:app".into());
        let broker = Broker::new(
            Policy::new(policy).unwrap(),
            vec![],
            Audit::open(&directory.path().join("audit"), 65_536, 2).unwrap(),
            Arc::new(NoApprover),
            None,
            json!({}),
            false,
        )
        .unwrap();
        let stop = CancellationToken::new();
        let task = tokio::spawn(supervise(
            broker.clone(),
            config,
            directory.path().join("mcp-upstreams.toml"),
            stop.clone(),
        ));
        wait_until_it_runs(&broker, &command).await;

        refused.store(true, Ordering::SeqCst);
        assert!(!call(&broker, &command).await.ok);
        // Long enough for the broker to read the list again and refuse it.
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(!call(&broker, &command).await.ok);

        refused.store(false, Ordering::SeqCst);
        wait_until_it_runs(&broker, &command).await;

        stop.cancel();
        task.await.unwrap();
        broker.shutdown().await;
        server.abort();
    }
}
