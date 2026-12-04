// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The control API (Inference-Node.md IN-AREQ3, IN-AREQ4, IN-AREQ6,
//! IN-AREQ9).
//!
//! | Route | What it returns |
//! | --- | --- |
//! | `GET /health` | the node's aggregate health and every engine's status and digests |
//! | `GET /v1/node` | the manifest, schema `agent-harbor.inference-node.manifest.v1` |
//! | `GET /v1/node/load` | host load, per-GPU use, busy slots and clients per engine |
//! | `GET /v1/node/models` | every catalog model and its state |
//! | `POST /v1/node/models/{id}/pull` | starts a pull in the background |
//! | `POST /v1/node/models/prune?dry_run=true` | prunes models no engine uses |
//!
//! **Authentication.** A node that listens beyond loopback requires
//! `Authorization: Bearer <key>` on every route (RFC 6750 §2.1); a wrong or
//! missing key gets 401 with `WWW-Authenticate: Bearer`. The key is compared
//! in constant time. A loopback-only node needs no key.

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::extract::{Path, Query, Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use crate::catalog::Catalog;
use crate::config::NodeConfig;
use crate::gpu::GpuTool;
use crate::models::ModelManager;
use crate::supervisor::{EngineState, EngineStatus, Statuses};

/// The manifest schema identifier (IN-AREQ4).
pub const MANIFEST_SCHEMA: &str = "agent-harbor.inference-node.manifest.v1";

/// Everything the routes read.
#[derive(Clone)]
pub struct AppState {
    pub node: Arc<NodeConfig>,
    pub catalog: Arc<Catalog>,
    pub manager: ModelManager,
    pub gpu_tool: GpuTool,
    pub statuses: Statuses,
    /// The bearer key, when the node requires one.
    pub key: Option<Arc<String>>,
    pub http: reqwest::Client,
}

/// The router for the control API.
pub fn router(state: AppState) -> Router {
    let protected = Router::new()
        .route("/health", get(health))
        .route("/v1/node", get(manifest))
        .route("/v1/node/load", get(load))
        .route("/v1/node/models", get(models))
        .route("/v1/node/models/{id}/pull", post(pull))
        .route("/v1/node/models/prune", post(prune))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            require_key,
        ));
    protected.with_state(state)
}

async fn require_key(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let Some(key) = &state.key else {
        return next.run(request).await;
    };
    let presented = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    match presented {
        Some(p) if constant_time_eq(p.as_bytes(), key.as_bytes()) => next.run(request).await,
        _ => (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
            "a valid bearer key is required\n",
        )
            .into_response(),
    }
}

/// Compares two byte strings in time that depends only on their lengths.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[derive(Serialize)]
struct Health {
    /// `ok` when every engine is ready, `degraded` when some are, `down`
    /// when none is (or the node has no engine).
    status: &'static str,
    version: &'static str,
    engines: Vec<EngineStatus>,
}

fn overall(engines: &[EngineStatus]) -> &'static str {
    let ready = engines.iter().filter(|e| e.state == EngineState::Ready).count();
    if !engines.is_empty() && ready == engines.len() {
        "ok"
    } else if ready > 0 {
        "degraded"
    } else {
        "down"
    }
}

async fn health(State(state): State<AppState>) -> Response {
    let engines: Vec<EngineStatus> = state.statuses.read().await.values().cloned().collect();
    let status = overall(&engines);
    let code = if status == "down" {
        StatusCode::SERVICE_UNAVAILABLE
    } else {
        StatusCode::OK
    };
    (
        code,
        Json(Health {
            status,
            version: env!("CARGO_PKG_VERSION"),
            engines,
        }),
    )
        .into_response()
}

#[derive(Serialize)]
struct ManifestModel {
    id: String,
    alias: Option<String>,
    digest: String,
    revision: String,
    license: String,
    public_hosting_allowed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    attribution: Option<String>,
}

#[derive(Serialize)]
struct ManifestCapability {
    capability: String,
    protocol: &'static str,
    /// The engine's own base URL, as clients reach it (host from the request).
    port: u16,
    path: &'static str,
    engine: String,
    #[serde(flatten)]
    state: EngineState,
    model: ManifestModel,
    settings_digest: String,
    limits: serde_json::Value,
}

#[derive(Serialize)]
struct Manifest {
    schema: &'static str,
    version: &'static str,
    exposure: &'static str,
    capabilities: Vec<ManifestCapability>,
}

/// The wire protocol and base path each capability is served with.
fn protocol_of(capability: &str) -> (&'static str, &'static str) {
    match capability {
        "llm" => ("openai-chat", "/v1"),
        "embeddings" => ("openai-embeddings", "/v1"),
        "stt" => ("openai-audio-transcriptions", "/v1"),
        "tts" => ("openai-audio-speech", "/v1"),
        "dialogue" => ("realtime-ws", "/v1/realtime"),
        _ => ("unknown", "/"),
    }
}

async fn manifest(State(state): State<AppState>) -> Json<Manifest> {
    let statuses = state.statuses.read().await;
    let now = chrono::Utc::now();
    let capabilities = state
        .node
        .engines
        .iter()
        .filter_map(|cfg| {
            let status = statuses.get(&crate::supervisor::engine_name(cfg))?;
            let model = state.catalog.get(&cfg.model)?;
            let verdict = state.node.evaluate_license_gate(model, now);
            let (protocol, path) = protocol_of(cfg.capability.as_str());
            let mut limits = serde_json::Map::new();
            for (k, v) in &cfg.args {
                if let Ok(j) = serde_json::to_value(v) {
                    limits.insert(k.clone(), j);
                }
            }
            Some(ManifestCapability {
                capability: cfg.capability.as_str().into(),
                protocol,
                port: cfg.port,
                path,
                engine: cfg.engine.clone(),
                state: status.state.clone(),
                model: ManifestModel {
                    id: model.id.clone(),
                    alias: cfg.alias.clone(),
                    digest: status.model_digest.clone(),
                    revision: model.revision.clone(),
                    license: model.license.clone(),
                    public_hosting_allowed: verdict.public_hosting_allowed(),
                    attribution: model.attribution.clone(),
                },
                settings_digest: status.settings_digest.clone(),
                limits: serde_json::Value::Object(limits),
            })
        })
        .collect();
    Json(Manifest {
        schema: MANIFEST_SCHEMA,
        version: env!("CARGO_PKG_VERSION"),
        exposure: state.node.exposure.as_str(),
        capabilities,
    })
}

#[derive(Serialize)]
struct EngineLoad {
    name: String,
    /// Busy llama.cpp slots, or the talker's connected clients.
    busy: Option<u64>,
    capacity: Option<u64>,
}

#[derive(Serialize)]
struct Load {
    load1: Option<f64>,
    gpus: Vec<crate::gpu::Gpu>,
    gpu_error: Option<String>,
    engines: Vec<EngineLoad>,
}

fn load1() -> Option<f64> {
    std::fs::read_to_string("/proc/loadavg")
        .ok()?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

async fn load(State(state): State<AppState>) -> Json<Load> {
    let used: BTreeSet<u32> =
        state.node.engines.iter().flat_map(|e| e.gpus.iter().copied()).collect();
    let (gpus, gpu_error) = if used.is_empty() {
        (Vec::new(), None)
    } else {
        let wanted: Vec<u32> = used.into_iter().collect();
        match state.gpu_tool.gpus(&wanted).await {
            Ok(g) => (g, None),
            Err(e) => (Vec::new(), Some(e.to_string())),
        }
    };
    let mut engines = Vec::new();
    for cfg in &state.node.engines {
        let name = crate::supervisor::engine_name(cfg);
        // The engine's own port: a fronted engine's public port is the front.
        let port = crate::front::engine_port(&state.node, cfg);
        let (busy, capacity) = match cfg.engine.as_str() {
            // llama-server's GET /slots lists every slot with is_processing.
            // With the node's key on its port (--api-key-file), /slots needs
            // the key too.
            "llama-cpp" => match state
                .key
                .iter()
                .fold(
                    state.http.get(format!("http://127.0.0.1:{port}/slots")),
                    |req, key| req.bearer_auth(key.as_str()),
                )
                .send()
                .await
                .and_then(|r| r.error_for_status())
            {
                Ok(r) => match r.json::<Vec<serde_json::Value>>().await {
                    Ok(slots) => (
                        Some(slots.iter().filter(|s| s["is_processing"] == true).count() as u64),
                        Some(slots.len() as u64),
                    ),
                    Err(_) => (None, None),
                },
                Err(_) => (None, None),
            },
            // The talker's GET /health reports its connected clients.
            "voice-talker" => match state
                .http
                .get(format!("http://127.0.0.1:{port}/health"))
                .send()
                .await
                .and_then(|r| r.error_for_status())
            {
                Ok(r) => (
                    r.json::<serde_json::Value>().await.ok().and_then(|v| v["clients"].as_u64()),
                    None,
                ),
                Err(_) => (None, None),
            },
            _ => (None, None),
        };
        engines.push(EngineLoad {
            name,
            busy,
            capacity,
        });
    }
    Json(Load {
        load1: load1(),
        gpus,
        gpu_error,
        engines,
    })
}

async fn models(State(state): State<AppState>) -> Response {
    match state.manager.list(&state.catalog, &state.node.enabled_models()) {
        Ok(list) => Json(list).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn pull(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let Some(entry) = state.catalog.get(&id).cloned() else {
        return (
            StatusCode::NOT_FOUND,
            format!("model {id:?} is not in the catalog\n"),
        )
            .into_response();
    };
    let manager = state.manager.clone();
    tokio::spawn(async move {
        if let Err(e) = manager.pull(&entry, &|_, _| {}).await {
            tracing::error!(model = %entry.id, error = %e, "pull failed");
        }
    });
    (
        StatusCode::ACCEPTED,
        format!("pulling {id}; watch GET /v1/node/models\n"),
    )
        .into_response()
}

#[derive(Deserialize)]
struct PruneQuery {
    #[serde(default)]
    dry_run: bool,
}

async fn prune(State(state): State<AppState>, Query(q): Query<PruneQuery>) -> Response {
    match state.manager.prune(&state.node.enabled_models(), q.dry_run) {
        Ok(report) => Json(report).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_compare_by_content_and_length() {
        assert!(constant_time_eq(b"secret", b"secret"));
        assert!(!constant_time_eq(b"secret", b"secreT"));
        assert!(!constant_time_eq(b"secret", b"secret2"));
    }
}
