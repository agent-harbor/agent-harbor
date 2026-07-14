// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration types for the `[extras]` section.
//!
//! An Extra bundles skill files, MCP servers, plugins, and the credentials
//! those pieces require (see `crates/ah-extras` and `specs/Public/Extras.md`).
//! The `[extras] default` key declares the default Extra set for a scope, as a
//! list of `name[@version]` references — mirroring `[bundles.<name>]` and
//! resolved like `manager.auto-answer` (`specs/Public/Configuration.md`).
//!
//! ```toml
//! # .agents/config.toml (repo scope) — applies to every workspace including
//! # this repo, since Repo scope IS the workspace-inheritance mechanism.
//! [extras]
//! default = ["figma-wireframing", "spec-review"]
//! ```
//!
//! Extra grants are **security-critical**: because Extras carry code execution,
//! network egress, and secret access, `extras.default` participates in the
//! **monotonic policy floor** (`specs/Public/Configuration.md`
//! §"Security-critical keys and the monotonic policy floor"). This crate only
//! carries the raw declaration; the privilege classification and floor clamp run
//! at resolution time in `ah-cli` (which depends on `ah-extras`), because
//! `ah-config-types` deliberately does **not** depend on `ah-extras`. The
//! references are therefore stored verbatim as `name[@version]` strings and
//! parsed via `ah_extras::ExtraRef` downstream.

use serde::{Deserialize, Serialize};

/// Configuration for the `[extras]` section.
///
/// The single knob today is `default` — the default Extra set for the scope.
/// It is precedence-participating with **no default here**: `None` means no
/// layer set it, and the effective set is composed after the layers merge (and,
/// for the security dimension, under the monotonic policy floor).
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub struct ExtrasConfig {
    /// The default Extra set for this scope, as `name[@version]` references.
    ///
    /// TOML: `[extras] default = ["figma-wireframing", "spec-review@1.2.0"]`.
    ///
    /// Because configuration arrays are replaced wholesale on merge
    /// (`config-core`), a higher-precedence scope's list replaces a lower one's
    /// rather than concatenating. A lower-trust scope may thereby *narrow*
    /// (remove) freely, but the monotonic policy floor clamps any *privileged*
    /// Extra it tries to add that the user/org floor does not permit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Vec<String>>,

    /// The install-time trust policy for signature verification (`[extras.trust]`).
    ///
    /// Governs how `ah extras install|add` treats an **unsigned / untrusted**
    /// source (a local `--from` directory, or a Marketplace artifact lacking a
    /// valid trust-anchored signature). See [`ExtrasTrustConfig`]. The raw
    /// declaration is carried here; `ah-extras` classifies it into a runtime
    /// `TrustPolicy` (this crate deliberately does not depend on `ah-extras`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust: Option<ExtrasTrustConfig>,
}

impl ExtrasConfig {
    /// The declared default Extra references, or an empty slice when unset.
    pub fn default_refs(&self) -> &[String] {
        self.default.as_deref().unwrap_or(&[])
    }

    /// The declared trust policy for this scope, if any layer set it.
    pub fn trust(&self) -> Option<&ExtrasTrustConfig> {
        self.trust.as_ref()
    }
}

/// The install-time trust policy (`[extras.trust]`).
///
/// Because third-party Extras run code, request credentials, and reach the
/// network, installing an unsigned/untrusted one is a security decision. This
/// section declares how the installer treats such a source
/// (`specs/Public/Extras.md` §"Extras Marketplace").
///
/// ```toml
/// [extras.trust]
/// unsigned = "warn"          # "refuse" | "warn" | "allow"
/// require-signature = false  # when true, every install must be trust-anchored
/// ```
///
/// A signed Extra fetched from a Marketplace registry is verified against the
/// registry's `publishers.toml` trust anchor regardless of this policy — the
/// policy only relaxes/tightens what happens for an **unsigned** source.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub struct ExtrasTrustConfig {
    /// How to treat an unsigned/untrusted source: refuse (error), warn (install
    /// with a surfaced warning), or allow (install silently). Unset ⇒ the
    /// engine default (`warn`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsigned: Option<UnsignedTrustPolicy>,

    /// Require every install to carry a trust-anchored signature. When `true`,
    /// an unsigned source is refused regardless of the `unsigned` disposition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub require_signature: Option<bool>,
}

/// Disposition for an unsigned/untrusted Extra source under `[extras.trust]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnsignedTrustPolicy {
    /// Refuse to install an unsigned/untrusted Extra (fail closed).
    Refuse,
    /// Install, but surface an honest warning that the source is unsigned.
    Warn,
    /// Install an unsigned/untrusted Extra silently (opt-in relaxation).
    Allow,
}

impl UnsignedTrustPolicy {
    /// The config token (`refuse` | `warn` | `allow`), so downstream crates can
    /// classify without depending on this type.
    pub fn as_token(self) -> &'static str {
        match self {
            UnsignedTrustPolicy::Refuse => "refuse",
            UnsignedTrustPolicy::Warn => "warn",
            UnsignedTrustPolicy::Allow => "allow",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extras_config_deserialization() {
        let toml = r#"
default = ["figma-wireframing", "spec-review@1.2.0"]
"#;
        let config: ExtrasConfig = toml::from_str(toml).unwrap();
        assert_eq!(
            config.default,
            Some(vec![
                "figma-wireframing".to_string(),
                "spec-review@1.2.0".to_string()
            ])
        );
        assert_eq!(config.default_refs().len(), 2);
    }

    #[test]
    fn test_extras_config_defaults() {
        let config = ExtrasConfig::default();
        assert!(config.default.is_none());
        assert!(config.default_refs().is_empty());
    }

    #[test]
    fn test_extras_trust_deserialization() {
        let toml = r#"
default = ["figma-wireframing"]

[trust]
unsigned = "refuse"
require-signature = true
"#;
        let config: ExtrasConfig = toml::from_str(toml).unwrap();
        let trust = config.trust().expect("trust section present");
        assert_eq!(trust.unsigned, Some(UnsignedTrustPolicy::Refuse));
        assert_eq!(trust.require_signature, Some(true));
    }

    #[test]
    fn test_extras_trust_absent_by_default() {
        let config = ExtrasConfig::default();
        assert!(config.trust().is_none());
    }

    #[test]
    fn test_extras_section_deserialization() {
        let toml = r#"
[extras]
default = ["figma-wireframing"]
"#;
        #[derive(serde::Deserialize)]
        struct Outer {
            extras: ExtrasConfig,
        }
        let outer: Outer = toml::from_str(toml).unwrap();
        assert_eq!(
            outer.extras.default,
            Some(vec!["figma-wireframing".to_string()])
        );
    }
}
