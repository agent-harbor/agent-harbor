// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration types for the `[extensions]` section.
//!
//! An Extension bundles skill files, MCP servers, plugins, and the credentials
//! those pieces require (see `crates/ah-extensions` and `specs/Extensions.md`).
//! The `[extensions] default` key declares the default Extension set for a scope, as a
//! list of `name[@version]` references — mirroring `[bundles.<name>]` and
//! resolved like `manager.auto-answer` (`specs/Configuration.md`).
//! Legacy `[extras]` configuration sections are supported as an alias for backwards
//! compatibility.
//!
//! ```toml
//! # .agents/config.toml (repo scope) — applies to every workspace including
//! # this repo, since Repo scope IS the workspace-inheritance mechanism.
//! [extensions]
//! default = ["figma-wireframing", "spec-review"]
//! ```
//!
//! Extension grants are **security-critical**: because Extensions carry code execution,
//! network egress, and secret access, `extensions.default` participates in the
//! **monotonic policy floor** (`specs/Configuration.md`
//! §"Security-critical keys and the monotonic policy floor"). This crate only
//! carries the raw declaration; the privilege classification and floor clamp run
//! at resolution time in `ah-cli` (which depends on `ah-extensions`), because
//! `ah-config-types` deliberately does **not** depend on `ah-extensions`. The
//! references are therefore stored verbatim as `name[@version]` strings and
//! parsed via `ah_extensions::ExtensionRef` downstream.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Canonical filename for an extension manifest.
pub const EXTENSION_MANIFEST_FILENAME: &str = "extension.toml";

/// Backwards-compatible legacy filename for an extension manifest.
pub const LEGACY_EXTRA_MANIFEST_FILENAME: &str = "extra.toml";

/// Candidate manifest filenames, ordered by precedence (canonical `extension.toml` first, then legacy `extra.toml`).
pub const MANIFEST_FILENAMES: [&str; 2] =
    [EXTENSION_MANIFEST_FILENAME, LEGACY_EXTRA_MANIFEST_FILENAME];

/// Discovers an extension manifest file within `dir`.
///
/// Returns the path to `extension.toml` if present, falling back to `extra.toml`.
/// Returns `None` if neither exists.
pub fn discover_manifest_in(dir: &Path) -> Option<PathBuf> {
    for filename in MANIFEST_FILENAMES {
        let candidate = dir.join(filename);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Configuration for the `[extensions]` section (aliased to `[extras]`).
///
/// The single knob today is `default` — the default Extension set for the scope.
/// It is precedence-participating with **no default here**: `None` means no
/// layer set it, and the effective set is composed after the layers merge (and,
/// for the security dimension, under the monotonic policy floor).
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub struct ExtensionsConfig {
    /// The default Extension set for this scope, as `name[@version]` references.
    ///
    /// TOML: `[extensions] default = ["figma-wireframing", "spec-review@1.2.0"]`.
    ///
    /// Because configuration arrays are replaced wholesale on merge
    /// (`config-core`), a higher-precedence scope's list replaces a lower one's
    /// rather than concatenating. A lower-trust scope may thereby *narrow*
    /// (remove) freely, but the monotonic policy floor clamps any *privileged*
    /// Extension it tries to add that the user/org floor does not permit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Vec<String>>,

    /// The install-time trust policy for signature verification (`[extensions.trust]`).
    ///
    /// Governs how `ah extensions install|add` treats an **unsigned / untrusted**
    /// source (a local `--from` directory, or a Marketplace artifact lacking a
    /// valid trust-anchored signature). See [`ExtensionsTrustConfig`]. The raw
    /// declaration is carried here; `ah-extensions` classifies it into a runtime
    /// `TrustPolicy` (this crate deliberately does not depend on `ah-extensions`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust: Option<ExtensionsTrustConfig>,
}

/// Backwards compatibility alias for `ExtensionsConfig`.
pub type ExtrasConfig = ExtensionsConfig;

impl ExtensionsConfig {
    /// The declared default Extension references, or an empty slice when unset.
    pub fn default_refs(&self) -> &[String] {
        self.default.as_deref().unwrap_or(&[])
    }

    /// The declared trust policy for this scope, if any layer set it.
    pub fn trust(&self) -> Option<&ExtensionsTrustConfig> {
        self.trust.as_ref()
    }
}

/// The install-time trust policy (`[extensions.trust]`).
///
/// Because third-party Extensions run code, request credentials, and reach the
/// network, installing an unsigned/untrusted one is a security decision. This
/// section declares how the installer treats such a source
/// (`specs/Extensions.md` §"Extensions Marketplace").
///
/// ```toml
/// [extensions.trust]
/// unsigned = "warn"          # "refuse" | "warn" | "allow"
/// require-signature = false  # when true, every install must be trust-anchored
/// ```
///
/// A signed Extension fetched from a Marketplace registry is verified against the
/// registry's `publishers.toml` trust anchor regardless of this policy — the
/// policy only relaxes/tightens what happens for an **unsigned** source.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub struct ExtensionsTrustConfig {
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

/// Backwards compatibility alias for `ExtensionsTrustConfig`.
pub type ExtrasTrustConfig = ExtensionsTrustConfig;

/// Disposition for an unsigned/untrusted Extension source under `[extensions.trust]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnsignedTrustPolicy {
    /// Refuse to install an unsigned/untrusted Extension (fail closed).
    Refuse,
    /// Install, but surface an honest warning that the source is unsigned.
    Warn,
    /// Install an unsigned/untrusted Extension silently (opt-in relaxation).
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
    fn test_extensions_config_deserialization() {
        let toml = r#"
default = ["figma-wireframing", "spec-review@1.2.0"]
"#;
        let config: ExtensionsConfig = toml::from_str(toml).unwrap();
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
    fn test_extensions_config_defaults() {
        let config = ExtensionsConfig::default();
        assert!(config.default.is_none());
        assert!(config.default_refs().is_empty());
    }

    #[test]
    fn test_extensions_trust_deserialization() {
        let toml = r#"
default = ["figma-wireframing"]

[trust]
unsigned = "refuse"
require-signature = true
"#;
        let config: ExtensionsConfig = toml::from_str(toml).unwrap();
        let trust = config.trust().expect("trust section present");
        assert_eq!(trust.unsigned, Some(UnsignedTrustPolicy::Refuse));
        assert_eq!(trust.require_signature, Some(true));
    }

    #[test]
    fn test_extensions_trust_absent_by_default() {
        let config = ExtensionsConfig::default();
        assert!(config.trust().is_none());
    }

    #[test]
    fn test_extensions_and_extras_section_deserialization() {
        #[derive(serde::Deserialize)]
        struct Outer {
            #[serde(alias = "extras")]
            extensions: ExtensionsConfig,
        }

        // Test with canonical [extensions]
        let toml_extensions = r#"
[extensions]
default = ["figma-wireframing"]
"#;
        let outer_ext: Outer = toml::from_str(toml_extensions).unwrap();
        assert_eq!(
            outer_ext.extensions.default,
            Some(vec!["figma-wireframing".to_string()])
        );

        // Test with legacy [extras] alias
        let toml_extras = r#"
[extras]
default = ["figma-wireframing"]
"#;
        let outer_extras: Outer = toml::from_str(toml_extras).unwrap();
        assert_eq!(
            outer_extras.extensions.default,
            Some(vec!["figma-wireframing".to_string()])
        );
    }

    #[test]
    fn test_manifest_discovery_order() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path();

        // 1. Neither exists
        assert_eq!(discover_manifest_in(path), None);

        // 2. Only extra.toml exists
        let extra_path = path.join(LEGACY_EXTRA_MANIFEST_FILENAME);
        std::fs::write(&extra_path, "name = 'test'").unwrap();
        assert_eq!(discover_manifest_in(path), Some(extra_path.clone()));

        // 3. Both exist: extension.toml takes precedence over extra.toml
        let ext_path = path.join(EXTENSION_MANIFEST_FILENAME);
        std::fs::write(&ext_path, "name = 'test'").unwrap();
        assert_eq!(discover_manifest_in(path), Some(ext_path));
    }
}
