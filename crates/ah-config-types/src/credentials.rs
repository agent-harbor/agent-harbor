// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration schema surface for credential management.
//!
//! The authoritative runtime type lives in `ah-credentials`. This lightweight
//! schema type keeps `config-core` independent from `ah-credentials` while still
//! allowing `[credentials]` sections through global config validation.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Credentials configuration section accepted by the global config schema.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub struct CredentialsSection {
    pub storage_path: Option<String>,
    #[serde(default)]
    pub default_accounts: HashMap<String, String>,
    pub auto_verify: Option<serde_json::Value>,
    pub crypto: Option<serde_json::Value>,
    pub selection_strategy: Option<String>,
    pub proxy_auto_switch: Option<bool>,
    pub failover_mode: Option<String>,
    #[serde(default)]
    pub failover_overrides: Vec<CredentialsFailoverOverride>,
}

/// Per-agent/auth-mode failover override accepted by the global config schema.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub struct CredentialsFailoverOverride {
    pub agent: String,
    pub auth_mode: String,
    pub mode: String,
    #[serde(default)]
    pub acknowledge_subscription_proxy_risk: bool,
    pub acknowledged_by: Option<String>,
    pub acknowledged_at: Option<String>,
}
