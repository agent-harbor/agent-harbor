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
}

impl ExtrasConfig {
    /// The declared default Extra references, or an empty slice when unset.
    pub fn default_refs(&self) -> &[String] {
        self.default.as_deref().unwrap_or(&[])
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
