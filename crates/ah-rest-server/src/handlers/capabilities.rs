// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Capability discovery endpoints

use crate::ServerResult;
use ah_rest_api_contract::{AgentCapability, Executor, RuntimeCapability, RuntimeType};
use axum::Json;
use serde::Serialize;

/// Response wrapper for list endpoints to match client expectations.
/// The TypeScript client expects all list endpoints to return `{ items: [...] }` structure.
#[derive(Serialize)]
pub struct AgentsListResponse {
    pub items: Vec<AgentCapability>,
}

/// Response wrapper for runtimes list endpoint
#[derive(Serialize)]
pub struct RuntimesListResponse {
    pub items: Vec<RuntimeCapability>,
}

/// Response wrapper for executors list endpoint
#[derive(Serialize)]
pub struct ExecutorsListResponse {
    pub items: Vec<Executor>,
}

/// List available agents
pub async fn list_agents() -> ServerResult<Json<AgentsListResponse>> {
    let agents = vec![
        AgentCapability {
            agent_type: "claude-code".to_string(),
            versions: vec!["latest".to_string()],
        },
        AgentCapability {
            agent_type: "openhands".to_string(),
            versions: vec!["latest".to_string()],
        },
    ];

    Ok(Json(AgentsListResponse { items: agents }))
}

/// List available runtimes
pub async fn list_runtimes() -> ServerResult<Json<RuntimesListResponse>> {
    let runtimes = vec![
        RuntimeCapability {
            runtime_type: RuntimeType::Devcontainer,
            images: vec!["ghcr.io/devcontainers/base:ubuntu".to_string()],
            paths: vec![".devcontainer/devcontainer.json".to_string()],
            sandbox_profiles: vec!["default".to_string(), "disabled".to_string()],
        },
        RuntimeCapability {
            runtime_type: RuntimeType::Local,
            images: vec![],
            paths: vec![],
            sandbox_profiles: vec!["default".to_string(), "disabled".to_string()],
        },
    ];

    Ok(Json(RuntimesListResponse { items: runtimes }))
}

/// List available executors
pub async fn list_executors() -> ServerResult<Json<ExecutorsListResponse>> {
    let executors = vec![Executor {
        id: "local-linux".to_string(),
        os: "linux".to_string(),
        arch: "x86_64".to_string(),
        snapshot_capabilities: vec!["git".to_string(), "zfs".to_string(), "btrfs".to_string()],
        health: "healthy".to_string(),
        overlay: None,
    }];

    Ok(Json(ExecutorsListResponse { items: executors }))
}
