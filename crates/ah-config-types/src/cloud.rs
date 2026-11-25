// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `[cloud]` section: `ah cloud`, the Claude Code for web integration
//! (`specs/3rd-Party-Agents/Claude-Code-Web.md` § "Registry (CLD-AREQ1)",
//! "Reaching the hub"; `specs/Configuration.md`).
//!
//! ```toml
//! [cloud]
//! registry-server = ""   # the [servers.<name>] holding the hub's registry; empty = local only
//! ```
//!
//! `registry-server` names a `[servers.<name>]` catalog entry, never a URL,
//! and is read from the user configuration only (as
//! `credentials.account-limits.sync-server` is): a repository's
//! `.agents/config.toml` does not choose where this device's session
//! records go.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The section's top-level key.
pub const SECTION: &str = "cloud";

/// The dotted key of [`CloudConfig::registry_server`].
pub const REGISTRY_SERVER_KEY: &str = "cloud.registry-server";

/// The `[cloud]` section.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct CloudConfig {
    /// The `[servers.<name>]` whose cloud-session registry this device shares
    /// its records with and reads with `ah cloud list --registry`; empty or
    /// absent is none (the registry is local only).
    ///
    /// Key: `cloud.registry-server`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry_server: Option<String>,
}

impl CloudConfig {
    /// The configured registry server: the trimmed name, `None` when unset
    /// or empty.
    pub fn registry_server(&self) -> Option<&str> {
        self.registry_server.as_deref().map(str::trim).filter(|name| !name.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_registry_server_is_local_only() {
        let config: CloudConfig = toml::from_str("registry-server = \"  \"").unwrap();
        assert_eq!(config.registry_server(), None);
        let config: CloudConfig = toml::from_str("registry-server = \" hub \"").unwrap();
        assert_eq!(config.registry_server(), Some("hub"));
        assert!(toml::from_str::<CloudConfig>("registry-servr = \"hub\"").is_err());
    }
}
