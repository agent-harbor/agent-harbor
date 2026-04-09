// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration types for fleet-oriented drivers (fleetctl, followerd, access-pointd).
//! These structs intentionally mirror the CLI flags used by the thin driver
//! binaries so they can participate in the central configuration precedence
//! chain managed by `config-core`.

use ah_domain_types::{OperatingSystem, Tag, TransportMethod};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Fleet control defaults and runtime toggles.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub struct FleetCtlConfig {
    /// Default fleet to target when none is provided on the CLI.
    #[serde(default)]
    pub default_fleet: Option<String>,
    /// Whether to synthesize mock exec responses instead of real execution.
    #[serde(default)]
    pub mock_exec: Option<bool>,
    /// Force non-interactive behavior for drivers (no prompts).
    #[serde(default)]
    pub non_interactive: Option<bool>,
}

/// Metadata for follower entries that can be reused by access points and drivers.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub struct FollowerConfig {
    /// Unique host name used in selectors.
    pub name: String,
    /// Operating system of the follower (defaults to Linux when omitted).
    #[serde(default)]
    pub os: Option<OperatingSystem>,
    /// Optional tag list for selector matching.
    #[serde(default)]
    pub tags: Vec<Tag>,
    /// Preferred transports in priority order.
    #[serde(default = "TransportMethod::preference_order")]
    pub transports: Vec<TransportMethod>,
    /// Local workspace directory for this follower.
    ///
    /// In local execution mode, commands run in this directory. In production,
    /// the workspace is on the remote host (synced via Mutagen). For E2E tests,
    /// each follower gets its own workspace copy to simulate multi-host isolation.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "workspace-dir"
    )]
    pub workspace_dir: Option<std::path::PathBuf>,
}

/// Optional collection of followers grouped under a fleet.
///
/// In multi-tenant mode, each fleet is bound to a single tenant. This ensures
/// that fleet members share the same tenant and cannot access cross-tenant data.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub struct FleetFollowers {
    /// Name of the fleet these followers belong to.
    pub fleet: String,
    /// Followers attached to this fleet.
    #[serde(default)]
    pub followers: Vec<FollowerConfig>,
    /// The tenant this fleet belongs to.
    ///
    /// All followers in this fleet are bound to this tenant. In single-user mode,
    /// this defaults to the nil UUID (00000000-0000-0000-0000-000000000000).
    ///
    /// # Security
    ///
    /// This value is used to enforce tenant isolation:
    /// - Executors can only run tasks from their bound tenant
    /// - Fleet inventory is scoped to the tenant
    /// - Cross-tenant access attempts are rejected
    #[serde(default = "default_tenant_id")]
    pub tenant_id: String,
}

/// Returns the default tenant ID (tenant zero) for single-user mode.
fn default_tenant_id() -> String {
    "00000000-0000-0000-0000-000000000000".to_string()
}
