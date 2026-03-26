// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Runtime control API for the LLM API proxy.
//!
//! Exposes `/_admin/logging` endpoints that allow reading and mutating the
//! logging configuration while the proxy is running.

use axum::extract::State;
use axum::response::IntoResponse;
use axum::{Json, Router, routing::get};
use serde::Deserialize;
use std::sync::Arc;
use tokio::sync::RwLock;

use crate::logging::LoggingConfig;

/// Shared state for the control API handlers.
#[derive(Clone)]
pub struct ControlState {
    pub logging_config: Arc<RwLock<LoggingConfig>>,
}

/// GET /_admin/logging — return current logging configuration.
async fn get_logging(State(state): State<ControlState>) -> impl IntoResponse {
    let cfg = state.logging_config.read().await.clone();
    Json(cfg)
}

/// PUT /_admin/logging — replace the entire logging configuration.
async fn put_logging(
    State(state): State<ControlState>,
    Json(new_config): Json<LoggingConfig>,
) -> impl IntoResponse {
    *state.logging_config.write().await = new_config.clone();
    tracing::info!("Logging config replaced via control API");
    Json(new_config)
}

/// JSON body for PATCH requests — all fields are optional.
#[derive(Debug, Deserialize)]
pub struct LoggingPatch {
    pub enabled: Option<bool>,
    pub log_path: Option<String>,
    pub log_headers: Option<bool>,
    pub log_body: Option<bool>,
    pub log_responses: Option<bool>,
    pub minimize: Option<bool>,
    pub model_filter: Option<Vec<String>>,
}

/// PATCH /_admin/logging — selectively update logging fields.
async fn patch_logging(
    State(state): State<ControlState>,
    Json(patch): Json<LoggingPatch>,
) -> impl IntoResponse {
    let mut cfg = state.logging_config.write().await;
    if let Some(v) = patch.enabled {
        cfg.enabled = v;
    }
    if let Some(v) = patch.log_path {
        cfg.log_path = Some(v);
    }
    if let Some(v) = patch.log_headers {
        cfg.log_headers = v;
    }
    if let Some(v) = patch.log_body {
        cfg.log_body = v;
    }
    if let Some(v) = patch.log_responses {
        cfg.log_responses = v;
    }
    if let Some(v) = patch.minimize {
        cfg.minimize = v;
    }
    if let Some(v) = patch.model_filter {
        cfg.model_filter = v;
    }
    tracing::info!("Logging config patched via control API");
    Json(cfg.clone())
}

/// Build an axum Router with the control API routes.
pub fn control_router(state: ControlState) -> Router {
    Router::new()
        .route(
            "/_admin/logging",
            get(get_logging).put(put_logging).patch(patch_logging),
        )
        .with_state(state)
}
