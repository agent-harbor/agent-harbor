// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration types for the `[experimental]` section.
//!
//! Experimental features are unstable, may change or be removed without notice,
//! and are **off by default**. Each knob is a plain opt-in flag; when unset the
//! feature is inert so the default product is unaffected.
//!
//! The first flag is `experimental.plugins`, the master gate for the Plugin
//! Framework (see `specs/Public/Plugin-Framework.md`). While it is off, the
//! Plugin Host is never started, no plugin package is discovered or loaded, and
//! no plugin surface is exposed on the WebUI or TUI.
//!
//! ```toml
//! [experimental]
//! plugins = true
//! ```
//!
//! Environment override: `AH_EXPERIMENTAL_PLUGINS=true`.

use serde::{Deserialize, Serialize};

/// Configuration for the `[experimental]` section.
///
/// Every field is an `Option<bool>`: `None` means "no layer set it" and the
/// effective value is the feature's built-in default (always **off**). This
/// keeps experimental features precedence-participating without ever turning one
/// on implicitly.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
#[serde(deny_unknown_fields)]
pub struct ExperimentalConfig {
    /// Master gate for the experimental Plugin Framework.
    ///
    /// When absent or `false`, the framework is entirely inert: the Plugin Host
    /// is not started, no plugin is loaded, and no plugin surface is exposed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugins: Option<bool>,
}

impl ExperimentalConfig {
    /// Whether the experimental Plugin Framework is enabled.
    ///
    /// Off unless a config layer explicitly set `experimental.plugins = true`.
    pub fn plugins_enabled(&self) -> bool {
        self.plugins.unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_experimental_defaults_off() {
        let config = ExperimentalConfig::default();
        assert!(config.plugins.is_none());
        assert!(
            !config.plugins_enabled(),
            "the plugin framework must be off by default"
        );
    }

    #[test]
    fn test_experimental_plugins_opt_in() {
        let toml = r#"
plugins = true
"#;
        let config: ExperimentalConfig = toml::from_str(toml).unwrap();
        assert_eq!(config.plugins, Some(true));
        assert!(config.plugins_enabled());
    }

    #[test]
    fn test_experimental_section_deserialization() {
        let toml = r#"
[experimental]
plugins = true
"#;
        #[derive(serde::Deserialize)]
        struct Outer {
            experimental: ExperimentalConfig,
        }
        let outer: Outer = toml::from_str(toml).unwrap();
        assert_eq!(outer.experimental.plugins, Some(true));
        assert!(outer.experimental.plugins_enabled());
    }

    #[test]
    fn test_experimental_explicit_false_is_off() {
        let toml = r#"
plugins = false
"#;
        let config: ExperimentalConfig = toml::from_str(toml).unwrap();
        assert_eq!(config.plugins, Some(false));
        assert!(!config.plugins_enabled());
    }
}
