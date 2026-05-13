// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Backend registry: manages backends, health checks, and model discovery.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::RwLock;
use tracing::{debug, info, warn};

use super::backend::Backend;

/// Configuration for the registry's background tasks.
#[derive(Debug, Clone)]
pub struct RegistryConfig {
    /// Interval between health check probes.
    pub health_check_interval: Duration,
    /// Timeout for each health check HTTP request.
    pub health_check_timeout: Duration,
    /// Interval between model discovery refreshes.
    pub model_refresh_interval: Duration,
}

impl Default for RegistryConfig {
    fn default() -> Self {
        Self {
            health_check_interval: Duration::from_secs(10),
            health_check_timeout: Duration::from_secs(5),
            model_refresh_interval: Duration::from_secs(60),
        }
    }
}

/// Manages a set of backends with health monitoring and model indexing.
pub struct BackendRegistry {
    backends: Vec<Arc<Backend>>,
    /// Model name → list of backends serving that model.
    model_index: RwLock<HashMap<String, Vec<Arc<Backend>>>>,
    config: RegistryConfig,
    http_client: reqwest::Client,
}

impl BackendRegistry {
    pub fn new(backends: Vec<Arc<Backend>>, config: RegistryConfig) -> Self {
        let http_client = reqwest::Client::builder()
            .timeout(config.health_check_timeout)
            .build()
            .expect("Failed to create HTTP client for health checks");

        Self {
            backends,
            model_index: RwLock::new(HashMap::new()),
            config,
            http_client,
        }
    }

    /// All registered backends.
    pub fn backends(&self) -> &[Arc<Backend>] {
        &self.backends
    }

    /// Backends that serve a given model (may include unhealthy ones).
    pub async fn backends_for_model(&self, model: &str) -> Option<Vec<Arc<Backend>>> {
        let index = self.model_index.read().await;
        index.get(model).cloned()
    }

    /// Aggregate models from all healthy backends (deduplicated).
    pub async fn all_models(&self) -> Vec<serde_json::Value> {
        let index = self.model_index.read().await;
        let mut seen = std::collections::HashSet::new();
        let mut models = Vec::new();

        for (model_id, backends) in index.iter() {
            // Only include models that have at least one healthy backend.
            if backends.iter().any(|b| b.is_available()) && seen.insert(model_id.clone()) {
                models.push(serde_json::json!({
                    "id": model_id,
                    "object": "model",
                    "created": 0,
                    "owned_by": "local",
                }));
            }
        }

        models
    }

    // -----------------------------------------------------------------------
    // Health checking
    // -----------------------------------------------------------------------

    /// Run a single health check round against all backends.
    pub async fn check_health_all(&self) {
        let futures: Vec<_> =
            self.backends.iter().map(|b| self.check_health_one(b.clone())).collect();
        futures::future::join_all(futures).await;
    }

    async fn check_health_one(&self, backend: Arc<Backend>) {
        let url = backend.health_url();
        let result = self.http_client.get(&url).send().await;

        match result {
            Ok(resp) if resp.status().is_success() => {
                let was_unhealthy = !backend.is_healthy();
                backend.set_healthy(true);
                if was_unhealthy {
                    // Backend recovered — reset the circuit breaker so it's
                    // immediately available (don't wait for timeout_duration).
                    backend.circuit_breaker().reset();
                    info!(
                        backend = %backend.name,
                        url = %url,
                        "Backend is healthy (circuit breaker reset)"
                    );
                } else {
                    debug!(
                        backend = %backend.name,
                        url = %url,
                        "Backend health check succeeded"
                    );
                    backend.circuit_breaker().record_outcome(true);
                }
            }
            Ok(resp) => {
                // Got a response but not 2xx — try /v1/models as fallback.
                debug!(
                    "{}: health endpoint returned {}, trying /v1/models",
                    backend.name,
                    resp.status()
                );
                self.check_health_via_models(&backend).await;
            }
            Err(e) => {
                warn!(
                    backend = %backend.name,
                    url = %url,
                    error = %e,
                    "Backend health check failed"
                );
                backend.set_healthy(false);
                backend.circuit_breaker().record_outcome(false);
            }
        }
    }

    /// Fallback health check via /v1/models endpoint.
    async fn check_health_via_models(&self, backend: &Backend) {
        let url = backend.models_url();
        match self.http_client.get(&url).send().await {
            Ok(resp) if resp.status().is_success() => {
                let was_unhealthy = !backend.is_healthy();
                backend.set_healthy(true);
                if was_unhealthy {
                    backend.circuit_breaker().reset();
                    info!(
                        "{}: now healthy (via /v1/models, circuit breaker reset)",
                        backend.name
                    );
                } else {
                    backend.circuit_breaker().record_outcome(true);
                }
            }
            Ok(resp) => {
                warn!(
                    backend = %backend.name,
                    url = %url,
                    status = %resp.status(),
                    "Backend /v1/models health fallback failed"
                );
                backend.set_healthy(false);
                backend.circuit_breaker().record_outcome(false);
            }
            Err(e) => {
                warn!(
                    backend = %backend.name,
                    url = %url,
                    error = %e,
                    "Backend /v1/models health fallback failed"
                );
                backend.set_healthy(false);
                backend.circuit_breaker().record_outcome(false);
            }
        }
    }

    // -----------------------------------------------------------------------
    // Model discovery
    // -----------------------------------------------------------------------

    /// Query /v1/models on all backends and rebuild the model index.
    pub async fn refresh_models(&self) {
        let futures: Vec<_> =
            self.backends.iter().map(|b| self.discover_models(b.clone())).collect();
        futures::future::join_all(futures).await;
        self.rebuild_model_index().await;
    }

    async fn discover_models(&self, backend: Arc<Backend>) {
        if !backend.is_healthy() {
            return;
        }

        let url = backend.models_url();
        let result = self.http_client.get(&url).send().await;

        match result {
            Ok(resp) if resp.status().is_success() => {
                if let Ok(body) = resp.json::<serde_json::Value>().await {
                    let model_ids: Vec<String> = body
                        .get("data")
                        .and_then(|d| d.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|m| m.get("id").and_then(|id| id.as_str()))
                                .map(|s| s.to_string())
                                .collect()
                        })
                        .unwrap_or_default();

                    debug!(
                        "{}: serving {} models: {:?}",
                        backend.name,
                        model_ids.len(),
                        model_ids
                    );
                    info!(
                        backend = %backend.name,
                        url = %url,
                        model_count = model_ids.len(),
                        models = ?model_ids,
                        "Discovered local backend models"
                    );
                    backend.set_models(model_ids);
                }
            }
            Ok(resp) => {
                warn!(
                    backend = %backend.name,
                    url = %url,
                    status = %resp.status(),
                    "Local backend model discovery returned non-success status"
                );
            }
            Err(e) => {
                warn!(
                    backend = %backend.name,
                    url = %url,
                    error = %e,
                    "Local backend model discovery failed"
                );
            }
        }
    }

    async fn rebuild_model_index(&self) {
        let mut index: HashMap<String, Vec<Arc<Backend>>> = HashMap::new();

        for backend in &self.backends {
            for model in backend.models() {
                index.entry(model).or_default().push(backend.clone());
            }
        }

        let model_count = index.len();
        *self.model_index.write().await = index;
        info!(
            model_count = model_count,
            "Local backend model index rebuilt"
        );
    }

    // -----------------------------------------------------------------------
    // Background task
    // -----------------------------------------------------------------------

    /// Spawn the background health check and model discovery loops.
    /// Returns a `JoinHandle` that runs until the token is cancelled.
    pub fn spawn_background_tasks(
        self: &Arc<Self>,
        cancel: tokio_util::sync::CancellationToken,
    ) -> tokio::task::JoinHandle<()> {
        let registry = Arc::clone(self);
        let health_interval = self.config.health_check_interval;
        let model_interval = self.config.model_refresh_interval;

        tokio::spawn(async move {
            // Initial probe immediately on startup.
            registry.check_health_all().await;
            registry.refresh_models().await;

            let mut health_tick = tokio::time::interval(health_interval);
            let mut model_tick = tokio::time::interval(model_interval);
            // Skip the first tick (we already probed above).
            health_tick.tick().await;
            model_tick.tick().await;

            loop {
                tokio::select! {
                    _ = cancel.cancelled() => {
                        info!("Backend registry background tasks shutting down");
                        break;
                    }
                    _ = health_tick.tick() => {
                        registry.check_health_all().await;
                    }
                    _ = model_tick.tick() => {
                        registry.refresh_models().await;
                    }
                }
            }
        })
    }
}
