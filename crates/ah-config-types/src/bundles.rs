// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration types for `[bundles.<name>]` sections.
//!
//! Named bundles are config-driven, first-class context artifacts used by
//! `ah bundle`, `ah ask --attach-bundle`, `ah research --attach-bundle`, and
//! `ah spec refine`. Each `[bundles.<name>]` section declares a set of include
//! globs and an optional primer set (emitted first) that orients a cold reader.
//!
//! Bundle sections participate in normal precedence layering: a repo-scope
//! `.agents/config.toml` declares project bundles; a user- or repo-user-scope
//! file may add or override bundles by name.

use serde::{Deserialize, Serialize};

/// Output format for a packed bundle.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum BundleFormat {
    /// Markdown output style (default).
    #[default]
    Markdown,
    /// XML output style.
    Xml,
}

impl std::fmt::Display for BundleFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BundleFormat::Markdown => write!(f, "markdown"),
            BundleFormat::Xml => write!(f, "xml"),
        }
    }
}

impl std::str::FromStr for BundleFormat {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "markdown" | "md" => Ok(BundleFormat::Markdown),
            "xml" => Ok(BundleFormat::Xml),
            other => Err(format!(
                "unknown bundle format {other:?}; expected `markdown` or `xml`"
            )),
        }
    }
}

/// Configuration for a single named bundle (`[bundles.<name>]`).
///
/// Example:
/// ```toml
/// [bundles.commercial-model]
/// include    = ["specs/Billing*.md", "crates/ah-billing/**"]
/// primer     = ["specs/Glossary.md", "specs/Architecture-Map.md"]
/// header     = "Commercial model — specs + implementation"
/// format     = "markdown"
/// max-tokens = 120000
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub struct BundleConfig {
    /// Glob patterns / paths forming the bundle body, relative to repo root.
    ///
    /// These files form the main content of the bundle (the "review target").
    /// Honors the same ignore rules as the packer backend.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub include: Vec<String>,

    /// Optional glob patterns / paths emitted first, ahead of the body.
    ///
    /// Kept distinct from `include` so consumers can treat primer files as
    /// framing context (e.g. Glossary + Architecture Map), not the review target.
    /// Files are emitted in declared order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub primer: Vec<String>,

    /// One-line header text for the packed artifact.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,

    /// Packer output style (`markdown` or `xml`). Defaults to `markdown`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<BundleFormat>,

    /// Soft single-submission size budget (in tokens). `ah bundle` warns (and
    /// may split) when the produced pack exceeds this.
    #[serde(rename = "max-tokens", skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,

    /// Optional cap on the primer's share of the budget: a fraction greater
    /// than 0 and at most 1 of `max-tokens`. Packing warns when the primer's
    /// estimated size exceeds it. Unset means no cap.
    #[serde(rename = "primer-max-share", skip_serializing_if = "Option::is_none")]
    pub primer_max_share: Option<f64>,

    /// When `true`, a primer over `primer-max-share` (or a cap with no budget
    /// to apply it to) is refused instead of warned about. Defaults to `false`.
    #[serde(rename = "primer-strict", skip_serializing_if = "Option::is_none")]
    pub primer_strict: Option<bool>,
}

impl BundleConfig {
    /// Resolved output format (falls back to `markdown`).
    pub fn format_or_default(&self) -> BundleFormat {
        self.format.unwrap_or_default()
    }
}

/// The full `[bundles]` map from configuration, keyed by bundle name.
pub type BundlesConfig = std::collections::BTreeMap<String, BundleConfig>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_bundle_format_display() {
        assert_eq!(BundleFormat::Markdown.to_string(), "markdown");
        assert_eq!(BundleFormat::Xml.to_string(), "xml");
    }

    #[test]
    fn test_bundle_format_parse() {
        assert_eq!(
            "markdown".parse::<BundleFormat>().unwrap(),
            BundleFormat::Markdown
        );
        assert_eq!(
            "md".parse::<BundleFormat>().unwrap(),
            BundleFormat::Markdown
        );
        assert_eq!("xml".parse::<BundleFormat>().unwrap(), BundleFormat::Xml);
        assert!("json".parse::<BundleFormat>().is_err());
    }

    #[test]
    fn test_bundle_config_deserialization() {
        let toml = r#"
include    = ["specs/**/*.md", "crates/foo/**"]
primer     = ["specs/Glossary.md"]
header     = "Foo subsystem"
format     = "markdown"
max-tokens = 80000
primer-max-share = 0.25
primer-strict = true
"#;
        let config: BundleConfig = toml::from_str(toml).unwrap();
        assert_eq!(config.primer_max_share, Some(0.25));
        assert_eq!(config.primer_strict, Some(true));
        assert_eq!(config.include, vec!["specs/**/*.md", "crates/foo/**"]);
        assert_eq!(config.primer, vec!["specs/Glossary.md"]);
        assert_eq!(config.header.as_deref(), Some("Foo subsystem"));
        assert_eq!(config.format, Some(BundleFormat::Markdown));
        assert_eq!(config.max_tokens, Some(80000));
    }

    #[test]
    fn test_bundle_config_defaults() {
        let config = BundleConfig::default();
        assert!(config.include.is_empty());
        assert!(config.primer.is_empty());
        assert!(config.header.is_none());
        assert_eq!(config.format_or_default(), BundleFormat::Markdown);
        assert!(config.max_tokens.is_none());
        assert!(config.primer_max_share.is_none());
        assert!(config.primer_strict.is_none());
    }

    #[test]
    fn test_bundles_map_deserialization() {
        let toml = r#"
[bundles.webui]
include = ["packages/webui/**"]
header  = "WebUI"

[bundles.specs]
include = ["specs/**"]
primer  = ["specs/Glossary.md"]
"#;
        #[derive(serde::Deserialize)]
        struct Outer {
            bundles: BundlesConfig,
        }
        let outer: Outer = toml::from_str(toml).unwrap();
        assert_eq!(outer.bundles.len(), 2);
        assert!(outer.bundles.contains_key("webui"));
        assert!(outer.bundles.contains_key("specs"));
        assert_eq!(outer.bundles["specs"].primer, vec!["specs/Glossary.md"]);
    }
}
