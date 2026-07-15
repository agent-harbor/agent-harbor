// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Network-access (egress-broker) configuration types.
//!
//! These keys configure the **egress broker** described in
//! `specs/Public/Sandboxing/Egress-Broker.md`. They live under the `[network]`
//! section in config files and map to `AH_NET_*` environment variables and the
//! `--allow-dynamic-domains` launch flag.
//!
//! # Configuration Keys
//!
//! ```toml
//! [network]
//! allow-dynamic-domains = false            # AH_NET_ALLOW_DYNAMIC_DOMAINS
//! ```
//!
//! When `allow-dynamic-domains = true` the egress broker is **armed**: the agent
//! may *request* runtime access to a network domain via
//! `ah agent request-domain`, and each request is routed to the same human
//! approval surface as the sudo broker. Supplying nothing (the default) leaves
//! the dynamic-domain request path unavailable — no env / prompt change and no
//! behavior difference from a session that never heard of the egress broker.
//!
//! # Security-critical: the monotonic policy floor
//!
//! Unlike the sudo knob, `network.allow-dynamic-domains` is **security-critical
//! and participates in the monotonic policy floor**
//! (`specs/Public/Configuration.md` §"Security-critical keys and the monotonic
//! policy floor"), exactly like `extras.default`'s egress-carrying Extras
//! (`crates/ah-config-types/src/extras.rs`). Granting a domain **widens egress**,
//! so a lower-trust scope (repo/workspace) may *narrow* the permission (turn it
//! off) but must **not** self-grant a broader dynamic-domain capability than the
//! user/org floor allows. This crate only carries the raw declaration; the
//! privilege classification and floor clamp run at resolution time in `ah-cli`
//! (mirroring how `extras.default` is clamped there), because `ah-config-types`
//! deliberately stays free of the resolution-time policy machinery.
//!
//! # Precedence
//!
//! Resolved with the standard precedence (highest first):
//!
//! 1. CLI flags (e.g. `--allow-dynamic-domains`)
//! 2. Environment variables (e.g. `AH_NET_ALLOW_DYNAMIC_DOMAINS`)
//! 3. CLI config file (via `--config`)
//! 4. Repo-user config / repo config / user config / system config
//!
//! …then clamped by the monotonic policy floor so a lower-trust scope cannot
//! *raise* the capability above the user/org ceiling.

use serde::{Deserialize, Serialize};

/// Configuration for the per-session egress (network domain) broker.
///
/// All fields are optional so the section can be partially specified and merged
/// across config layers; a fully-absent `[network]` section leaves the
/// dynamic-domain request path disabled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Default)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub struct NetworkAccessConfig {
    /// Permit the agent to request runtime access to a network domain via
    /// `ah agent request-domain`. Arms the egress broker when `true`.
    ///
    /// **Security-critical**: participates in the monotonic policy floor — a
    /// lower-trust scope may set this to `false` (narrow) but may not raise it
    /// to `true` above the user/org floor.
    ///
    /// CLI: `--allow-dynamic-domains`
    /// Env: `AH_NET_ALLOW_DYNAMIC_DOMAINS`
    ///
    /// Default: false
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_dynamic_domains: Option<bool>,
}

impl NetworkAccessConfig {
    /// Construct an empty config (dynamic-domain requests disabled).
    pub fn new() -> Self {
        Self::default()
    }

    /// Effective `allow-dynamic-domains` (default false).
    pub fn effective_allow_dynamic_domains(&self) -> bool {
        self.allow_dynamic_domains.unwrap_or(false)
    }

    /// Whether the egress broker is armed by this config: dynamic-domain
    /// requests are enabled. The default (no flag, no config) is disarmed.
    pub fn is_armed(&self) -> bool {
        self.effective_allow_dynamic_domains()
    }

    /// Merge another config into this one, with `other` taking precedence.
    /// Only `Some` fields from `other` are applied (layered-config semantics).
    ///
    /// This is the raw layered merge; the monotonic-floor clamp (which forbids a
    /// lower-trust scope from *raising* the capability) is applied separately at
    /// resolution time in `ah-cli`, not here.
    pub fn merge(&mut self, other: &NetworkAccessConfig) {
        if other.allow_dynamic_domains.is_some() {
            self.allow_dynamic_domains = other.allow_dynamic_domains;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_disarmed() {
        let cfg = NetworkAccessConfig::default();
        assert!(!cfg.is_armed());
        assert!(!cfg.effective_allow_dynamic_domains());
    }

    #[test]
    fn armed_by_dynamic_domains() {
        let cfg = NetworkAccessConfig {
            allow_dynamic_domains: Some(true),
        };
        assert!(cfg.is_armed());
        assert!(cfg.effective_allow_dynamic_domains());
    }

    #[test]
    fn merge_applies_only_set_fields() {
        let mut base = NetworkAccessConfig {
            allow_dynamic_domains: Some(false),
        };
        let overlay = NetworkAccessConfig {
            allow_dynamic_domains: Some(true),
        };
        base.merge(&overlay);
        assert_eq!(base.allow_dynamic_domains, Some(true));

        // A None overlay leaves the base untouched.
        let noop = NetworkAccessConfig::default();
        base.merge(&noop);
        assert_eq!(base.allow_dynamic_domains, Some(true));
    }

    #[test]
    fn toml_kebab_case_parsing() {
        let toml_str = r#"
            allow-dynamic-domains = true
        "#;
        let cfg: NetworkAccessConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(cfg.allow_dynamic_domains, Some(true));
    }

    #[test]
    fn json_uses_kebab_case_and_omits_none() {
        let cfg = NetworkAccessConfig {
            allow_dynamic_domains: Some(true),
        };
        let json = serde_json::to_string(&cfg).unwrap();
        assert!(
            json.contains("\"allow-dynamic-domains\""),
            "kebab-case: {json}"
        );

        let empty = NetworkAccessConfig::default();
        let json = serde_json::to_string(&empty).unwrap();
        assert_eq!(json, "{}", "None omitted: {json}");
    }
}
