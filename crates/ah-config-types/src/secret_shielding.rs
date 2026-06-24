// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Outbound Secret Shielding configuration types.
//!
//! These types describe the `[secret-shielding]` manifest declared in
//! [Configuration](../../../specs/Public/Configuration.md) and consumed by the
//! LLM MITM proxy (see
//! [Outbound-Secret-Shielding](../../../specs/Public/Outbound-Secret-Shielding.md)).
//!
//! The manifest declares which **local project secrets** the proxy must keep out
//! of provider traffic. Known-value sources (files/globs, env vars, explicit
//! values) are the primary detection mechanism; a `patterns` backstop is a
//! best-effort fallback for undeclared secrets.
//!
//! # Configuration Keys
//!
//! ```toml
//! [secret-shielding]
//! mode = "strict"          # off | on | strict
//! patterns = true          # enable the detect-secrets-style backstop
//!
//! [[secret-shielding.secrets]]
//! from-files = [".env", "~/.aws/credentials", "**/*.pem"]
//! from-env   = ["DATABASE_URL", "STRIPE_SECRET_KEY"]
//! values     = []
//! min-length = 8
//! ```
//!
//! # Precedence
//!
//! The table is layered through the standard user/project/org config hierarchy.
//! Scalars (`mode`, `patterns`) follow last-writer-wins. The `secrets` list is
//! **accumulated** across layers so that, e.g., an org-wide secret set and a
//! per-project secret set both contribute their sources. Per-session CLI/REST
//! overrides are applied on top via [`SecretShieldingConfig::merge`].

use serde::{Deserialize, Serialize};

/// Shielding mode controlling how the proxy treats outbound bodies.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Default,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum SecretShieldMode {
    /// No shielding.
    #[default]
    Off,
    /// Best-effort: tokenize known values and pattern hits; forward and record a
    /// degraded event when a body cannot be fully scanned.
    On,
    /// Fail-closed: block any outbound body that cannot be fully scanned.
    Strict,
}

impl std::fmt::Display for SecretShieldMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SecretShieldMode::Off => write!(f, "off"),
            SecretShieldMode::On => write!(f, "on"),
            SecretShieldMode::Strict => write!(f, "strict"),
        }
    }
}

impl std::str::FromStr for SecretShieldMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" => Ok(SecretShieldMode::Off),
            "on" => Ok(SecretShieldMode::On),
            "strict" => Ok(SecretShieldMode::Strict),
            other => Err(format!(
                "invalid secret-shield mode '{other}', expected one of: off, on, strict"
            )),
        }
    }
}

/// A declared known-value secret source group.
///
/// Each `[[secret-shielding.secrets]]` block contributes one of these. The proxy
/// loads the exact secret strings at session start from the declared files/globs,
/// environment variables, and explicit values.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub struct SecretSource {
    /// Paths or globs to secret-bearing files. Dotenv-style files contribute the
    /// value side of `KEY=VALUE` lines; key-material files contribute the whole
    /// (trimmed) file contents.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub from_files: Vec<String>,

    /// Names of environment variables whose values are shielded.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub from_env: Vec<String>,

    /// Explicit literal values or secret-store references. Inline literals are
    /// discouraged in checked-in config.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<String>,

    /// Length/entropy floor: declared values shorter than this are ignored so
    /// short low-entropy values do not over-tokenize benign text. Applies to the
    /// values produced by this source group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_length: Option<usize>,
}

impl SecretSource {
    /// True when this source group declares no sources at all.
    pub fn is_empty(&self) -> bool {
        self.from_files.is_empty() && self.from_env.is_empty() && self.values.is_empty()
    }
}

/// The `[secret-shielding]` manifest table.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub struct SecretShieldingConfig {
    /// Shielding mode (`off` | `on` | `strict`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<SecretShieldMode>,

    /// Enable the detect-secrets-style entropy/regex backstop for undeclared
    /// secrets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patterns: Option<bool>,

    /// Known-value secret sources. Accumulated across config layers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secrets: Vec<SecretSource>,
}

impl SecretShieldingConfig {
    /// Effective shielding mode (default: `Off`).
    pub fn effective_mode(&self) -> SecretShieldMode {
        self.mode.unwrap_or_default()
    }

    /// Effective pattern-backstop setting (default: `false`).
    pub fn effective_patterns(&self) -> bool {
        self.patterns.unwrap_or(false)
    }

    /// True when no shielding is requested and nothing would be loaded.
    pub fn is_noop(&self) -> bool {
        self.effective_mode() == SecretShieldMode::Off
            && self.secrets.iter().all(SecretSource::is_empty)
    }

    /// Merge a higher-precedence layer into this one.
    ///
    /// Scalars (`mode`, `patterns`) follow last-writer-wins: a value present in
    /// `other` overrides the existing one. The `secrets` source list is
    /// **accumulated** (appended) so lower layers (org/user) contribute their
    /// sources alongside higher layers (project/session). This matches the spec:
    /// the proxy loads the union of all declared known-value sources.
    pub fn merge(&mut self, other: &SecretShieldingConfig) {
        if other.mode.is_some() {
            self.mode = other.mode;
        }
        if other.patterns.is_some() {
            self.patterns = other.patterns;
        }
        for source in &other.secrets {
            if !source.is_empty() {
                self.secrets.push(source.clone());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_parses_and_displays() {
        assert_eq!(
            "off".parse::<SecretShieldMode>().unwrap(),
            SecretShieldMode::Off
        );
        assert_eq!(
            "ON".parse::<SecretShieldMode>().unwrap(),
            SecretShieldMode::On
        );
        assert_eq!(
            " strict ".parse::<SecretShieldMode>().unwrap(),
            SecretShieldMode::Strict
        );
        assert!("nope".parse::<SecretShieldMode>().is_err());
        assert_eq!(SecretShieldMode::Strict.to_string(), "strict");
    }

    /// Verifies the `[secret-shielding]` manifest parses from TOML with the
    /// documented kebab-case keys and merges across user/project/org layers with
    /// the correct precedence: scalar last-writer-wins, secret sources
    /// accumulated.
    #[test]
    fn test_secret_shielding_manifest_parse_and_merge() {
        // Org-wide layer (lowest precedence): strict mode, one env source.
        let org_toml = r#"
            mode = "strict"
            patterns = true

            [[secrets]]
            from-env = ["ORG_TOKEN"]
            min-length = 8
        "#;
        let org: SecretShieldingConfig = toml::from_str(org_toml).unwrap();
        assert_eq!(org.mode, Some(SecretShieldMode::Strict));
        assert_eq!(org.patterns, Some(true));
        assert_eq!(org.secrets.len(), 1);
        assert_eq!(org.secrets[0].from_env, vec!["ORG_TOKEN".to_string()]);
        assert_eq!(org.secrets[0].min_length, Some(8));

        // Project layer: overrides patterns off, adds file + value sources.
        let project_toml = r#"
            patterns = false

            [[secrets]]
            from-files = [".env", "**/*.pem"]
            values = ["literal-secret"]
        "#;
        let project: SecretShieldingConfig = toml::from_str(project_toml).unwrap();

        // User/session layer (highest precedence): switch mode to on.
        let user_toml = r#"mode = "on""#;
        let user: SecretShieldingConfig = toml::from_str(user_toml).unwrap();

        // Layer org -> project -> user (each higher layer wins for scalars).
        let mut merged = org.clone();
        merged.merge(&project);
        merged.merge(&user);

        // Scalars: mode comes from user (highest), patterns from project.
        assert_eq!(merged.effective_mode(), SecretShieldMode::On);
        assert!(!merged.effective_patterns());

        // Secret sources accumulate from org + project.
        assert_eq!(merged.secrets.len(), 2);
        assert_eq!(merged.secrets[0].from_env, vec!["ORG_TOKEN".to_string()]);
        assert_eq!(
            merged.secrets[1].from_files,
            vec![".env".to_string(), "**/*.pem".to_string()]
        );
        assert_eq!(merged.secrets[1].values, vec!["literal-secret".to_string()]);

        // An empty source group in a higher layer does not pollute the union.
        let empty: SecretShieldingConfig = toml::from_str("mode = \"off\"").unwrap();
        merged.merge(&empty);
        assert_eq!(merged.secrets.len(), 2);
        assert_eq!(merged.effective_mode(), SecretShieldMode::Off);
    }

    #[test]
    fn round_trips_through_json_with_kebab_case() {
        let config = SecretShieldingConfig {
            mode: Some(SecretShieldMode::On),
            patterns: Some(true),
            secrets: vec![SecretSource {
                from_files: vec![".env".to_string()],
                from_env: vec!["DATABASE_URL".to_string()],
                values: vec![],
                min_length: Some(12),
            }],
        };
        let json = serde_json::to_string(&config).unwrap();
        assert!(json.contains("\"from-files\""));
        assert!(json.contains("\"from-env\""));
        assert!(json.contains("\"min-length\""));
        let parsed: SecretShieldingConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, config);
    }
}
