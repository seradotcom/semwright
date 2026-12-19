//! Keep owner-configured remote MCP upstreams connected.
//!
//! A remote server is often an application's own endpoint on this computer, so it comes
//! and goes with the application. The broker never waits for it at startup: each remote
//! upstream gets a task that connects when the server is reachable, mounts it, and after a
//! disconnect removes the stale provider and tries again with capped backoff. Every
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
                        tracing::warn!(provider = %id, code = ?error.code, "remote MCP upstream could not be mounted");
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
