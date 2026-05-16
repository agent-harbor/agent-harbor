// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Rendezvous directory configuration for cross-machine AgentFS imports.

use serde::{Deserialize, Serialize};

/// AH backend used to resolve `agent-harbor://fs/...?...host=<host-id>`
/// imports into reachable AgentFS endpoints.
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub struct RendezvousConfig {
    /// Base URL of the AH rendezvous directory server.
    pub url: Option<String>,
}
