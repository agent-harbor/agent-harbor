// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration types for the `[extensions]` section, and the manifest
//! filename rule every Extension loader shares.
//!
//! An Extension bundles skill files, MCP servers, plugins, and the credentials
//! those pieces require (see `crates/ah-extensions` and `specs/Extensions.md`).
//! The `[extensions] default` key declares the default Extension set for a scope, as a
//! list of `name[@version]` references — mirroring `[bundles.<name>]` and
//! resolved like `manager.auto-answer` (`specs/Configuration.md`).
//!
//! The section is read only as `[extensions]`. The pre-rebrand `[extras]`
//! spelling is **not** an alias for it: the Extensions campaign is a clean break
//! for this section (`milestones/2026-09-25-Extensions.milestones.org`,
//! "backwards compatibility for [extras] is explicitly not required"), so an
//! `[extras] default` or `[extras.trust]` table in a config file configures
//! nothing here. The per-Extension `extras.<name>.*` enablement keys and the
//! `extras` database fragment are a separate namespace, renamed by
//! Enabled-Practices EP1.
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

/// Canonical filename for an Extension manifest (`specs/Extensions.md`
/// §"The Extension Model").
pub const EXTENSION_MANIFEST_FILENAME: &str = "extension.toml";

/// Pre-rebrand filename for an Extension manifest. It is still **read**, so
/// source trees, store entries and Marketplace artifacts created before the
/// rename keep loading, but a directory may not carry both names (see
/// [`select_manifest_filename`]). Extensions M7 renames the shipped ah-lib
/// built-ins.
pub const LEGACY_EXTRA_MANIFEST_FILENAME: &str = "extra.toml";

/// Every filename an Extension manifest may have, canonical first.
pub const MANIFEST_FILENAMES: [&str; 2] =
    [EXTENSION_MANIFEST_FILENAME, LEGACY_EXTRA_MANIFEST_FILENAME];

/// A directory holds both `extension.toml` and the legacy `extra.toml`.
///
/// Refused rather than resolved by a precedence rule: the two files would
/// describe the same Extension twice, and silently loading one of them leaves
/// the other looking authoritative to whoever edits it. The Extension payload
/// loader never lets iteration order choose a winner between overlapping
/// declarations, and the manifest is held to the same rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AmbiguousManifest;

impl std::fmt::Display for AmbiguousManifest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "ambiguous Extension manifest: both {EXTENSION_MANIFEST_FILENAME} and the legacy \
             {LEGACY_EXTRA_MANIFEST_FILENAME} are present; keep only \
             {EXTENSION_MANIFEST_FILENAME}"
        )
    }
}

impl std::error::Error for AmbiguousManifest {}

/// Choose the manifest filename from which of the two candidates exist.
///
/// This is the single statement of the rule. It does no I/O, so each loader
/// probes presence its own way: the payload loader through a held, no-follow
/// directory handle, [`discover_manifest_in`] by path.
///
/// - only `extension.toml` → `extension.toml`;
/// - only `extra.toml` → `extra.toml` (legacy read);
/// - both → [`AmbiguousManifest`];
/// - neither → `None`.
pub fn select_manifest_filename(
    canonical_present: bool,
    legacy_present: bool,
) -> Result<Option<&'static str>, AmbiguousManifest> {
    match (canonical_present, legacy_present) {
        (true, true) => Err(AmbiguousManifest),
        (true, false) => Ok(Some(EXTENSION_MANIFEST_FILENAME)),
        (false, true) => Ok(Some(LEGACY_EXTRA_MANIFEST_FILENAME)),
        (false, false) => Ok(None),
    }
}

/// Discovers the Extension manifest file within `dir` under
/// [`select_manifest_filename`].
///
/// A candidate counts as present when a directory entry of that name exists in
/// any form (a symlink or a directory included), so a stray entry cannot make
/// the other file look like the only manifest. Whoever reads the chosen file
/// still has to reject anything that is not a regular file.
pub fn discover_manifest_in(dir: &Path) -> Result<Option<PathBuf>, AmbiguousManifest> {
    let present = |name: &str| dir.join(name).symlink_metadata().is_ok();
    Ok(select_manifest_filename(
        present(EXTENSION_MANIFEST_FILENAME),
        present(LEGACY_EXTRA_MANIFEST_FILENAME),
    )?
    .map(|name| dir.join(name)))
}

/// Configuration for the `[extensions]` section.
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

    /// `[extensions]` is the section; `[extras]` is not an alias for it.
    ///
    /// The field that owns the section in `ah-cli` (`Config.extensions`)
    /// carries no `#[serde(alias = "extras")]`, so a legacy `[extras] default`
    /// leaves the section absent. Mirrored here on a minimal outer struct of
    /// the same shape; the real `ah-cli` struct and the layered merge are
    /// covered by `tests/extensions_config_precedence.rs` and `ah-cli`'s tests.
    #[test]
    fn test_extensions_section_has_no_extras_alias() {
        #[derive(serde::Deserialize)]
        struct Outer {
            extensions: Option<ExtensionsConfig>,
        }

        let canonical: Outer =
            toml::from_str("[extensions]\ndefault = [\"figma-wireframing\"]\n").unwrap();
        assert_eq!(
            canonical.extensions.and_then(|e| e.default),
            Some(vec!["figma-wireframing".to_string()])
        );

        let legacy: Outer =
            toml::from_str("[extras]\ndefault = [\"figma-wireframing\"]\n").unwrap();
        assert!(
            legacy.extensions.is_none(),
            "[extras] must not configure the [extensions] section"
        );
    }

    #[test]
    fn test_select_manifest_filename_covers_every_combination() {
        assert_eq!(select_manifest_filename(false, false), Ok(None));
        assert_eq!(
            select_manifest_filename(true, false),
            Ok(Some(EXTENSION_MANIFEST_FILENAME))
        );
        assert_eq!(
            select_manifest_filename(false, true),
            Ok(Some(LEGACY_EXTRA_MANIFEST_FILENAME))
        );
        assert_eq!(select_manifest_filename(true, true), Err(AmbiguousManifest));
        let message = AmbiguousManifest.to_string();
        assert!(
            message.contains("extension.toml") && message.contains("extra.toml"),
            "the refusal must name both files: {message}"
        );
        assert_eq!(MANIFEST_FILENAMES[0], EXTENSION_MANIFEST_FILENAME);
    }

    #[test]
    fn test_manifest_discovery_on_disk() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path();

        // Neither exists.
        assert_eq!(discover_manifest_in(path), Ok(None));

        // Only the legacy extra.toml exists: it is read.
        let extra_path = path.join(LEGACY_EXTRA_MANIFEST_FILENAME);
        std::fs::write(&extra_path, "name = 'test'").unwrap();
        assert_eq!(discover_manifest_in(path), Ok(Some(extra_path.clone())));

        // Both exist: refused, never resolved by precedence.
        let ext_path = path.join(EXTENSION_MANIFEST_FILENAME);
        std::fs::write(&ext_path, "name = 'test'").unwrap();
        assert_eq!(discover_manifest_in(path), Err(AmbiguousManifest));

        // Only extension.toml exists.
        std::fs::remove_file(&extra_path).unwrap();
        assert_eq!(discover_manifest_in(path), Ok(Some(ext_path)));

        // A legacy entry that is not a regular file still counts as present,
        // so it cannot hide behind the canonical manifest.
        std::fs::create_dir(&extra_path).unwrap();
        assert_eq!(discover_manifest_in(path), Err(AmbiguousManifest));
    }
}
