// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Sudo-broker configuration types.
//!
//! These keys configure the configurable sudo broker described in
//! `specs/Sandboxing/Sudo-Broker.md`. They live under the `[sudo]`
//! section in config files and map to `AH_SUDO_*` environment variables and the
//! `--allowed-sudo-commands` / `--allow-dynamic-sudo` / `--sudo-run-as` /
//! `--no-sudo-daemon` launch flags.
//!
//! # Configuration Keys
//!
//! ```toml
//! [sudo]
//! allow-dynamic    = false                 # AH_SUDO_ALLOW_DYNAMIC
//! allowed-commands = "apt-get *, npm *"    # AH_SUDO_ALLOWED_COMMANDS
//! run-as           = "root"                # AH_SUDO_RUN_AS
//! use-daemon       = true                  # AH_SUDO_USE_DAEMON
//! keepalive-secs   = 60                    # AH_SUDO_KEEPALIVE_SECS
//! ```
//!
//! Either `allow-dynamic = true` or a non-empty `allowed-commands` **arms the
//! broker**; supplying neither leaves `sudo` unavailable (the default, unchanged
//! behavior).
//!
//! # Scope and precedence
//!
//! Arming the broker lets an agent run commands with elevated privileges
//! (root by default), so the section is not settable from a repository or a
//! task's workspace and database layers: it is `host` scope with the invoking
//! user's process input admitted ([`crate::key_scopes`]). The loader takes it
//! from the system, managed and user files and the `--config` file, and
//! `ah agent start` applies the `AH_SUDO_*` variables and its sudo flags over
//! it, so the precedence is (highest first):
//!
//! 1. CLI flags (e.g. `--allow-dynamic-sudo`)
//! 2. Environment variables (e.g. `AH_SUDO_ALLOW_DYNAMIC`)
//! 3. CLI config file (via `--config`)
//! 4. User config / managed config / system config
//!
//! A value in a repository's `.agents/config.toml` or `.agents/config.user.toml`,
//! the workspace file or a database layer is removed at load and reported as
//! a warning naming the key and the layer (`specs/Configuration.md` §
//! "Enforcement at load").

use serde::{Deserialize, Serialize};

/// Configuration for the per-session sudo broker.
///
/// All fields are optional so the section can be partially specified and merged
/// across config layers; a fully-absent `[sudo]` section leaves the broker
/// disabled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Default)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub struct SudoConfig {
    /// Permit runtime dynamic requests via `ah agent request-sudo`. Arms the
    /// broker when `true`.
    ///
    /// CLI: `--allow-dynamic-sudo`
    /// Env: `AH_SUDO_ALLOW_DYNAMIC`
    ///
    /// Default: false
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_dynamic: Option<bool>,

    /// Comma-separated allowlist of pre-approved privileged commands (glob
    /// patterns over the canonical command string). A non-empty value arms the
    /// broker.
    ///
    /// CLI: `--allowed-sudo-commands <pats>`
    /// Env: `AH_SUDO_ALLOWED_COMMANDS`
    ///
    /// Default: "" (nothing pre-approved)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_commands: Option<String>,

    /// Default elevation identity for approved commands.
    ///
    /// CLI: `--sudo-run-as <user>`
    /// Env: `AH_SUDO_RUN_AS`
    ///
    /// Default: "root" (`Administrator` on Windows)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_as: Option<String>,

    /// Whether to use the privileged daemon backend when available. When
    /// `false`, force the per-session `sudo -v` backend (the `--no-sudo-daemon`
    /// flag sets this to `false`).
    ///
    /// CLI: `--no-sudo-daemon` (sets this to false)
    /// Env: `AH_SUDO_USE_DAEMON`
    ///
    /// Default: true
    #[serde(skip_serializing_if = "Option::is_none")]
    pub use_daemon: Option<bool>,

    /// Keepalive interval (seconds) for the fallback `sudo -n -v` backend.
    ///
    /// Env: `AH_SUDO_KEEPALIVE_SECS`
    ///
    /// Default: 60
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keepalive_secs: Option<u64>,
}

impl SudoConfig {
    /// Construct an empty config (broker disabled).
    pub fn new() -> Self {
        Self::default()
    }

    /// Effective `allow-dynamic` (default false).
    pub fn effective_allow_dynamic(&self) -> bool {
        self.allow_dynamic.unwrap_or(false)
    }

    /// Effective allowlist string (default empty).
    pub fn effective_allowed_commands(&self) -> String {
        self.allowed_commands.clone().unwrap_or_default()
    }

    /// Effective run-as identity (default "root").
    pub fn effective_run_as(&self) -> String {
        self.run_as.clone().unwrap_or_else(|| "root".to_string())
    }

    /// Effective `use-daemon` (default true).
    pub fn effective_use_daemon(&self) -> bool {
        self.use_daemon.unwrap_or(true)
    }

    /// Effective keepalive interval (default 60s).
    pub fn effective_keepalive_secs(&self) -> u64 {
        self.keepalive_secs.unwrap_or(60)
    }

    /// Whether the broker is armed by this config: either dynamic requests are
    /// enabled or a non-empty allowlist is present.
    pub fn is_armed(&self) -> bool {
        self.effective_allow_dynamic() || !self.effective_allowed_commands().trim().is_empty()
    }

    /// Merge another config into this one, with `other` taking precedence.
    /// Only `Some` fields from `other` are applied (layered-config semantics).
    pub fn merge(&mut self, other: &SudoConfig) {
        if other.allow_dynamic.is_some() {
            self.allow_dynamic = other.allow_dynamic;
        }
        if other.allowed_commands.is_some() {
            self.allowed_commands = other.allowed_commands.clone();
        }
        if other.run_as.is_some() {
            self.run_as = other.run_as.clone();
        }
        if other.use_daemon.is_some() {
            self.use_daemon = other.use_daemon;
        }
        if other.keepalive_secs.is_some() {
            self.keepalive_secs = other.keepalive_secs;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_disarmed() {
        let cfg = SudoConfig::default();
        assert!(!cfg.is_armed());
        assert!(!cfg.effective_allow_dynamic());
        assert_eq!(cfg.effective_allowed_commands(), "");
        assert_eq!(cfg.effective_run_as(), "root");
        assert!(cfg.effective_use_daemon());
        assert_eq!(cfg.effective_keepalive_secs(), 60);
    }

    #[test]
    fn armed_by_dynamic_or_allowlist() {
        let dyn_only = SudoConfig {
            allow_dynamic: Some(true),
            ..Default::default()
        };
        assert!(dyn_only.is_armed());

        let list_only = SudoConfig {
            allowed_commands: Some("apt-get *".to_string()),
            ..Default::default()
        };
        assert!(list_only.is_armed());

        let blank_list = SudoConfig {
            allowed_commands: Some("   ".to_string()),
            ..Default::default()
        };
        assert!(
            !blank_list.is_armed(),
            "whitespace-only allowlist is disarmed"
        );
    }

    #[test]
    fn merge_applies_only_set_fields() {
        let mut base = SudoConfig {
            allow_dynamic: Some(false),
            allowed_commands: Some("apt-get *".to_string()),
            run_as: Some("root".to_string()),
            use_daemon: Some(true),
            keepalive_secs: Some(60),
        };
        let overlay = SudoConfig {
            allow_dynamic: Some(true),
            allowed_commands: None,
            run_as: None,
            use_daemon: Some(false),
            keepalive_secs: None,
        };
        base.merge(&overlay);
        assert_eq!(base.allow_dynamic, Some(true)); // overridden
        assert_eq!(base.allowed_commands, Some("apt-get *".to_string())); // kept
        assert_eq!(base.run_as, Some("root".to_string())); // kept
        assert_eq!(base.use_daemon, Some(false)); // overridden
        assert_eq!(base.keepalive_secs, Some(60)); // kept
    }

    #[test]
    fn toml_kebab_case_parsing() {
        let toml_str = r#"
            allow-dynamic = true
            allowed-commands = "apt-get *, npm *"
            run-as = "postgres"
            use-daemon = false
            keepalive-secs = 30
        "#;
        let cfg: SudoConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(cfg.allow_dynamic, Some(true));
        assert_eq!(cfg.allowed_commands.as_deref(), Some("apt-get *, npm *"));
        assert_eq!(cfg.run_as.as_deref(), Some("postgres"));
        assert_eq!(cfg.use_daemon, Some(false));
        assert_eq!(cfg.keepalive_secs, Some(30));
    }

    #[test]
    fn json_uses_kebab_case_and_omits_none() {
        let cfg = SudoConfig {
            allow_dynamic: Some(true),
            ..Default::default()
        };
        let json = serde_json::to_string(&cfg).unwrap();
        assert!(json.contains("\"allow-dynamic\""), "kebab-case: {json}");
        assert!(!json.contains("allowed-commands"), "None omitted: {json}");
    }
}
