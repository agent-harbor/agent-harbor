// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Server, fleet, and sandbox-related configuration types

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// How the local daemon authenticates to a connected server
/// (`[servers.<name>] auth_mode`). See `specs/Remote-Mode.md` §3.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ServerAuthMode {
    /// OSS per-user API key, sent as `Authorization: ApiKey <key>`.
    ApiKey,
    /// Cooperative self-identification via the `X-User-Id` header only.
    Header,
    /// Commercial platform OAuth2/OIDC bearer credentials (registered by
    /// `ah login`; the token itself lives in the credentials vault, not here).
    Oauth2,
}

impl ServerAuthMode {
    /// The stable TOML/string spelling of this auth mode.
    pub fn as_str(self) -> &'static str {
        match self {
            ServerAuthMode::ApiKey => "api_key",
            ServerAuthMode::Header => "header",
            ServerAuthMode::Oauth2 => "oauth2",
        }
    }
}

/// A single connected-server entry in the workstation's servers catalog
/// (`[servers.<name>]`). The local resident daemon reads every enabled entry and
/// maintains an authenticated control connection to it (`specs/Remote-Mode.md`
/// §3). The map KEY is the server's short name; this struct is the value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ServerEntry {
    /// Base URL of the remote Agent Harbor server.
    pub url: String,
    /// How the daemon authenticates to this server.
    pub auth_mode: ServerAuthMode,
    /// OSS per-user API key (only meaningful for `auth_mode = "api_key"`).
    ///
    /// Secret credential material: kept here so the daemon can send
    /// `Authorization: ApiKey <key>`. The servers catalog file is written with
    /// `0600` permissions for exactly this reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    /// Cooperative user identity, sent as `X-User-Id` for attribution (OSS M2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    /// Whether the daemon should connect to this server. Defaults to `true`.
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

impl ServerEntry {
    /// Validate a server entry independent of any file format.
    ///
    /// Enforces the invariants the catalog relies on: a non-empty `http(s)` URL,
    /// and an API key present whenever `auth_mode = "api_key"` (an api-key entry
    /// with no key would silently authenticate as nobody). Returns a
    /// human-readable message on failure so both the CLI and the daemon reload
    /// can surface the same diagnostic.
    pub fn validate(&self) -> Result<(), String> {
        let url = self.url.trim();
        if url.is_empty() {
            return Err("server url must not be empty".to_string());
        }
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            return Err(format!(
                "server url '{url}' must start with http:// or https://"
            ));
        }
        if matches!(self.auth_mode, ServerAuthMode::ApiKey)
            && self.api_key.as_deref().map(str::trim).unwrap_or("").is_empty()
        {
            return Err("auth_mode = \"api_key\" requires a non-empty api_key".to_string());
        }
        Ok(())
    }
}

/// The `[servers]` section of a config file: name → entry.
///
/// Deserialized from the same TOML document the rest of the config lives in, but
/// parsed on its own (both the CLI catalog commands and the daemon's
/// `config/reload` "servers" subsystem read it in isolation) so a catalog
/// mutation never has to round-trip the entire [`crate`] config model.
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ServersFile {
    /// The connected-servers catalog, keyed by short name.
    #[serde(default)]
    pub servers: BTreeMap<String, ServerEntry>,
}

/// Parse the `[servers.*]` catalog out of a TOML document body.
///
/// Pure (no IO): the caller reads the file. Shared by `ah servers` (CLI) and the
/// daemon's `config/reload` "servers" subsystem so both agree on the schema.
pub fn parse_servers_catalog(toml_body: &str) -> Result<BTreeMap<String, ServerEntry>, String> {
    if toml_body.trim().is_empty() {
        return Ok(BTreeMap::new());
    }
    let parsed: ServersFile = toml::from_str(toml_body).map_err(|err: toml::de::Error| {
        // These diagnostics reach logs and config-reload responses. Neither
        // Display nor message() is safe: both can contain credential values,
        // including a secret accidentally pasted into a non-secret field.
        let location =
            err.span().map(|span| format!(" at byte {}", span.start)).unwrap_or_default();
        format!("failed to parse servers catalog{location}: invalid TOML or catalog fields")
    })?;
    Ok(parsed.servers)
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub struct Server {
    /// Server name for reference
    pub name: Option<String>,
    /// Server URL
    pub url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub struct Fleet {
    /// Fleet name
    pub name: Option<String>,
    /// Fleet members - combination of local testing strategies and remote servers
    #[serde(default)]
    pub member: Vec<FleetMember>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub struct FleetMember {
    /// Member type - either a sandbox profile name or "remote"
    #[serde(rename = "type")]
    pub r#type: Option<String>,
    /// For sandbox members: the sandbox profile name. For remote members: server URL
    pub profile: Option<String>,
    /// For remote members: explicit server URL (alternative to server name reference)
    pub url: Option<String>,
}

/// Named sandbox profile for fleet configurations.
///
/// This defines a reusable sandbox profile that can be referenced by fleet members.
/// For sandbox runtime configuration (mode, limits, etc.), see `SandboxConfig` in
/// the `sandbox` module.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub struct SandboxProfile {
    /// Sandbox profile name
    pub name: Option<String>,
    /// Sandbox type
    #[serde(rename = "type")]
    pub kind: Option<String>,
}
