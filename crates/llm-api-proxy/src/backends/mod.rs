// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Local inference backend routing with health checks and session affinity.
//!
//! This module handles load balancing across self-hosted OpenAI-compatible
//! inference servers (vLLM, llama-server, Ollama). It provides:
//!
//! - **Health checking** with circuit breakers
//! - **Session affinity** via consistent hashing (preserves KV cache)
//! - **Model discovery** by querying `/v1/models` on each backend
//! - **Graceful failover** when a pinned backend goes down

pub mod backend;
pub mod consistent_hash;
pub mod registry;

use std::sync::Arc;

use tracing::{debug, info, warn};

use backend::Backend;
use consistent_hash::{ConsistentHashRing, extract_session_key};
use registry::{BackendRegistry, RegistryConfig};

use crate::config::BackendsConfig;

/// Result of backend routing — the selected backend to forward the request to.
pub struct BackendRouteResult {
    pub backend: Arc<Backend>,
}

/// Top-level router for local inference backends.
///
/// Combines the registry (health/model tracking) with consistent hashing
/// (session affinity) to select a backend for each request.
pub struct BackendRouter {
    pub registry: Arc<BackendRegistry>,
    hasher: ConsistentHashRing,
    session_affinity: bool,
    cancel: tokio_util::sync::CancellationToken,
    _bg_handle: tokio::task::JoinHandle<()>,
}

impl BackendRouter {
    /// Create a new backend router from configuration and start background tasks.
    pub fn new(config: &BackendsConfig) -> Self {
        let backends: Vec<Arc<Backend>> = config
            .backends
            .iter()
            .map(|bc| {
                Arc::new(Backend::new(
                    bc.name.clone(),
                    bc.url.clone(),
                    bc.health_endpoint.clone(),
                ))
            })
            .collect();

        let registry_config = RegistryConfig {
            health_check_interval: std::time::Duration::from_secs(
                config.health_check_interval_secs,
            ),
            ..Default::default()
        };

        let registry = Arc::new(BackendRegistry::new(backends, registry_config));
        let hasher = ConsistentHashRing::new();
        let cancel = tokio_util::sync::CancellationToken::new();
        let bg_handle = registry.spawn_background_tasks(cancel.clone());

        Self {
            registry,
            hasher,
            session_affinity: config.session_affinity,
            cancel,
            _bg_handle: bg_handle,
        }
    }

    /// Whether a local backend advertises `model`, healthy or not: a request
    /// for it that [`Self::try_route`] could not place falls through to a
    /// cloud provider instead of the local model the client asked for
    /// (`llm_proxy_fell_through`, specs/Fleet-Observability.md § 3.5).
    pub async fn advertises_model(&self, model: &str) -> bool {
        self.registry.backends_for_model(model).await.is_some()
    }

    /// Try to route a request to a local backend.
    ///
    /// Returns `None` if no backend serves the requested model, allowing
    /// the caller to fall through to cloud provider routing.
    pub async fn try_route(
        &self,
        model: &str,
        headers: &std::collections::HashMap<String, String>,
        payload: &serde_json::Value,
    ) -> Option<BackendRouteResult> {
        let candidates = match self.registry.backends_for_model(model).await {
            Some(candidates) => candidates,
            None => {
                // A cloud model is never advertised locally, so this is the
                // ordinary path for most requests, not a warning.
                debug!(
                    model = %model,
                    "No local backend advertises requested model; refreshing model index before fallback"
                );
                self.registry.refresh_models().await;
                match self.registry.backends_for_model(model).await {
                    Some(candidates) => candidates,
                    None => {
                        // A backend that is down has advertised nothing (models
                        // are discovered only from healthy backends), so the
                        // model may be one it serves: the request then goes to
                        // a cloud provider with no `llm_proxy_fell_through` to
                        // say so. Warn while any backend is down; with all of
                        // them up, the model is simply not a local one.
                        let down: Vec<&str> = self
                            .registry
                            .backends()
                            .iter()
                            .filter(|backend| !backend.is_available())
                            .map(|backend| backend.name.as_str())
                            .collect();
                        if down.is_empty() {
                            debug!(
                                model = %model,
                                "No local backend advertises requested model after refresh"
                            );
                        } else {
                            warn!(
                                model = %model,
                                unavailable_backends = ?down,
                                "No local backend advertises requested model, and a local backend \
                                 is unavailable; the request goes to provider routing"
                            );
                        }
                        return None;
                    }
                }
            }
        };
        let healthy: Vec<_> = candidates.iter().filter(|b| b.is_available()).collect();

        if healthy.is_empty() {
            let candidates_summary = candidates
                .iter()
                .map(|b| {
                    format!(
                        "{} url={} healthy={} circuit={} load={}",
                        b.name,
                        b.url,
                        b.is_healthy(),
                        b.circuit_breaker().state(),
                        b.active_requests()
                    )
                })
                .collect::<Vec<_>>()
                .join("; ");
            warn!(
                model = %model,
                candidates = %candidates_summary,
                "All local backends for requested model are unavailable"
            );
            return None;
        }

        // Single healthy backend — no routing decision needed.
        if healthy.len() == 1 {
            info!(
                model = %model,
                backend = %healthy[0].name,
                backend_url = %healthy[0].url,
                "Selected only healthy local backend"
            );
            return Some(BackendRouteResult {
                backend: healthy[0].clone(),
            });
        }

        if self.session_affinity {
            // Update hash ring with healthy backend URLs.
            let urls: Vec<String> = healthy.iter().map(|b| b.url.clone()).collect();
            self.hasher.update(&urls);

            let session_key = extract_session_key(headers, payload);

            // Lookup with health filter (the ring may contain stale entries).
            if let Some(url) =
                self.hasher.lookup(&session_key, |url| healthy.iter().any(|b| b.url == url))
            {
                if let Some(backend) = healthy.iter().find(|b| b.url == url) {
                    info!(
                        model = %model,
                        backend = %backend.name,
                        backend_url = %backend.url,
                        "Selected local backend by session affinity"
                    );
                    return Some(BackendRouteResult {
                        backend: (*backend).clone(),
                    });
                }
            }
        }

        // Fallback: least-loaded healthy backend.
        let selected = healthy.iter().min_by_key(|b| b.active_requests()).unwrap();
        info!(
            model = %model,
            backend = %selected.name,
            backend_url = %selected.url,
            active_requests = selected.active_requests(),
            "Selected least-loaded local backend"
        );
        Some(BackendRouteResult {
            backend: (*selected).clone(),
        })
    }

    /// Aggregated models from all healthy backends.
    pub async fn all_models(&self) -> Vec<serde_json::Value> {
        self.registry.all_models().await
    }

    /// Shut down background tasks.
    pub fn shutdown(&self) {
        self.cancel.cancel();
    }
}

impl Drop for BackendRouter {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}
