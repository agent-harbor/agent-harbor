// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LLM Provider preset configuration types.
//!
//! This module provides configuration types for LLM provider presets that allow
//! users to save and reuse LLM provider settings (URL, API key) as named presets.
//! Presets are selectable from the TUI's Advanced Launch Options dialog.
//!
//! # Configuration Example
//!
//! ```toml
//! [[llm-provider]]
//! name = "openrouter"
//! base-url = "https://openrouter.ai/api/v1"
//! api-key-file = "~/.config/agent-harbor/keys/openrouter.key"
//! api-style = "openai"
//!
//! [[llm-provider]]
//! name = "local-ollama"
//! base-url = "http://localhost:11434/v1"
//! # No API key needed for local servers
//! api-style = "openai"
//!
//! [[llm-provider]]
//! name = "custom-anthropic"
//! base-url = "https://api.anthropic.com"
//! api-key-file = "~/.config/agent-harbor/keys/anthropic.key"
//! api-style = "anthropic"
//! model = "claude-3-opus-20240229"
//! ```
//!
//! # API Key Resolution
//!
//! API keys are resolved in the following priority order:
//! 1. `api-key-file` - Path to file containing the key (recommended for security)
//! 2. `api-key-env` - Environment variable name containing the key
//! 3. `api-key` - Direct key value (not recommended for security)
//!
//! If no key is configured, `None` is returned, which is valid for local servers
//! that don't require authentication.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Pre-configured LLM provider settings for agent execution.
///
/// Presets can define base URL, API key source, and optional model defaults.
/// These are stored in the configuration file as `[[llm-provider]]` blocks.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub struct LlmProviderPreset {
    /// Preset name for reference in UI and configuration.
    ///
    /// This identifier is used to select the preset in the TUI's Advanced
    /// Launch Options dialog.
    pub name: String,

    /// LLM API base URL.
    ///
    /// Examples:
    /// - `https://openrouter.ai/api/v1`
    /// - `http://localhost:11434/v1`
    /// - `https://api.anthropic.com`
    pub base_url: String,

    /// Path to file containing API key (recommended - supports `~` expansion).
    ///
    /// The file should contain only the API key, with optional trailing whitespace.
    /// For security, the file should have restricted permissions (e.g., `chmod 600`).
    ///
    /// Example: `~/.config/agent-harbor/keys/openrouter.key`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key_file: Option<PathBuf>,

    /// Environment variable name containing API key.
    ///
    /// Alternative to `api-key-file`. The named environment variable will be
    /// read at runtime.
    ///
    /// Example: `OPENROUTER_API_KEY`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,

    /// Direct API key value (not recommended for security).
    ///
    /// It's better to use `api-key-file` to keep secrets out of configuration
    /// files that might be checked into version control.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,

    /// API style: "openai" (default) or "anthropic".
    ///
    /// Determines the API format/protocol used to communicate with the provider.
    #[serde(default = "default_api_style")]
    pub api_style: String,

    /// Optional default model to use with this provider.
    ///
    /// If specified, this model will be selected by default when using this
    /// preset. Can be overridden per-task.
    ///
    /// Example: `claude-3-opus-20240229`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// Returns the default API style ("openai").
fn default_api_style() -> String {
    "openai".to_string()
}

impl LlmProviderPreset {
    /// Resolves the API key using priority: file > env > direct value.
    ///
    /// Returns `Ok(None)` if no key is configured (valid for local servers).
    ///
    /// # Errors
    ///
    /// Returns an error if `api-key-file` is specified but cannot be read.
    ///
    /// # Priority Order
    ///
    /// 1. `api-key-file` - Read from file, with `~` expansion
    /// 2. `api-key-env` - Read from environment variable
    /// 3. `api-key` - Direct value from configuration
    pub fn resolve_api_key(&self) -> std::io::Result<Option<String>> {
        // Priority 1: Read from file
        if let Some(ref path) = self.api_key_file {
            let path_str = path.to_string_lossy();
            let expanded = shellexpand::tilde(&path_str);
            let key = std::fs::read_to_string(expanded.as_ref())?.trim().to_string();
            if !key.is_empty() {
                return Ok(Some(key));
            }
        }

        // Priority 2: Read from environment variable
        if let Some(ref env_var) = self.api_key_env {
            if let Ok(key) = std::env::var(env_var) {
                if !key.is_empty() {
                    return Ok(Some(key));
                }
            }
        }

        // Priority 3: Direct value
        if let Some(ref key) = self.api_key {
            if !key.is_empty() {
                return Ok(Some(key.clone()));
            }
        }

        Ok(None)
    }

    /// Creates a new preset with the minimum required fields.
    ///
    /// # Arguments
    ///
    /// * `name` - Preset identifier for selection
    /// * `base_url` - LLM API base URL
    pub fn new(name: impl Into<String>, base_url: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            base_url: base_url.into(),
            api_key_file: None,
            api_key_env: None,
            api_key: None,
            api_style: default_api_style(),
            model: None,
        }
    }

    /// Sets the API key file path.
    pub fn with_api_key_file(mut self, path: impl Into<PathBuf>) -> Self {
        self.api_key_file = Some(path.into());
        self
    }

    /// Sets the API key environment variable name.
    pub fn with_api_key_env(mut self, env_var: impl Into<String>) -> Self {
        self.api_key_env = Some(env_var.into());
        self
    }

    /// Sets the API key directly.
    pub fn with_api_key(mut self, key: impl Into<String>) -> Self {
        self.api_key = Some(key.into());
        self
    }

    /// Sets the API style.
    pub fn with_api_style(mut self, style: impl Into<String>) -> Self {
        self.api_style = style.into();
        self
    }

    /// Sets the default model.
    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn test_preset_creation() {
        let preset = LlmProviderPreset::new("test-preset", "https://api.example.com/v1");
        assert_eq!(preset.name, "test-preset");
        assert_eq!(preset.base_url, "https://api.example.com/v1");
        assert_eq!(preset.api_style, "openai");
        assert!(preset.api_key_file.is_none());
        assert!(preset.api_key_env.is_none());
        assert!(preset.api_key.is_none());
        assert!(preset.model.is_none());
    }

    #[test]
    fn test_preset_builder_pattern() {
        let preset = LlmProviderPreset::new("custom", "https://api.example.com")
            .with_api_key_file("/path/to/key")
            .with_api_style("anthropic")
            .with_model("claude-3-opus");

        assert_eq!(preset.name, "custom");
        assert_eq!(preset.api_key_file, Some(PathBuf::from("/path/to/key")));
        assert_eq!(preset.api_style, "anthropic");
        assert_eq!(preset.model, Some("claude-3-opus".to_string()));
    }

    #[test]
    fn test_resolve_api_key_from_file() {
        // Create a temporary file with an API key
        let mut temp_file = tempfile::NamedTempFile::new().unwrap();
        writeln!(temp_file, "sk-test-api-key-123").unwrap();

        let preset = LlmProviderPreset::new("test", "https://api.example.com")
            .with_api_key_file(temp_file.path());

        let key = preset.resolve_api_key().unwrap();
        assert_eq!(key, Some("sk-test-api-key-123".to_string()));
    }

    #[test]
    fn test_resolve_api_key_from_env() {
        // Set environment variable
        std::env::set_var("TEST_LLM_API_KEY_FOR_PRESET_TEST", "env-api-key-456");

        let preset = LlmProviderPreset::new("test", "https://api.example.com")
            .with_api_key_env("TEST_LLM_API_KEY_FOR_PRESET_TEST");

        let key = preset.resolve_api_key().unwrap();
        assert_eq!(key, Some("env-api-key-456".to_string()));

        // Clean up
        std::env::remove_var("TEST_LLM_API_KEY_FOR_PRESET_TEST");
    }

    #[test]
    fn test_resolve_api_key_direct() {
        let preset = LlmProviderPreset::new("test", "https://api.example.com")
            .with_api_key("direct-key-789");

        let key = preset.resolve_api_key().unwrap();
        assert_eq!(key, Some("direct-key-789".to_string()));
    }

    #[test]
    fn test_resolve_api_key_priority() {
        // Create a temporary file with an API key
        let mut temp_file = tempfile::NamedTempFile::new().unwrap();
        writeln!(temp_file, "file-key").unwrap();

        // Set environment variable
        std::env::set_var("TEST_LLM_PRIORITY_KEY", "env-key");

        // Create preset with all three sources
        let preset = LlmProviderPreset::new("test", "https://api.example.com")
            .with_api_key_file(temp_file.path())
            .with_api_key_env("TEST_LLM_PRIORITY_KEY")
            .with_api_key("direct-key");

        // File should take priority
        let key = preset.resolve_api_key().unwrap();
        assert_eq!(key, Some("file-key".to_string()));

        // Clean up
        std::env::remove_var("TEST_LLM_PRIORITY_KEY");
    }

    #[test]
    fn test_resolve_api_key_none() {
        let preset = LlmProviderPreset::new("test", "https://api.example.com");
        let key = preset.resolve_api_key().unwrap();
        assert!(key.is_none());
    }

    #[test]
    fn test_serde_round_trip() {
        let original = LlmProviderPreset::new("openrouter", "https://openrouter.ai/api/v1")
            .with_api_key_file("~/.config/keys/openrouter.key")
            .with_api_style("openai")
            .with_model("gpt-4");

        // Serialize to TOML
        let toml_str = toml::to_string(&original).unwrap();
        assert!(toml_str.contains("name = \"openrouter\""));
        assert!(toml_str.contains("base-url = \"https://openrouter.ai/api/v1\""));

        // Deserialize back
        let parsed: LlmProviderPreset = toml::from_str(&toml_str).unwrap();
        assert_eq!(parsed.name, original.name);
        assert_eq!(parsed.base_url, original.base_url);
        assert_eq!(parsed.api_key_file, original.api_key_file);
        assert_eq!(parsed.api_style, original.api_style);
        assert_eq!(parsed.model, original.model);
    }

    #[test]
    fn test_deserialize_from_config() {
        let config = r#"
            name = "test-provider"
            base-url = "https://api.example.com/v1"
            api-key-file = "~/.config/agent-harbor/keys/test.key"
            api-style = "anthropic"
            model = "claude-3-opus"
        "#;

        let preset: LlmProviderPreset = toml::from_str(config).unwrap();
        assert_eq!(preset.name, "test-provider");
        assert_eq!(preset.base_url, "https://api.example.com/v1");
        assert_eq!(
            preset.api_key_file,
            Some(PathBuf::from("~/.config/agent-harbor/keys/test.key"))
        );
        assert_eq!(preset.api_style, "anthropic");
        assert_eq!(preset.model, Some("claude-3-opus".to_string()));
    }

    #[test]
    fn test_deserialize_minimal() {
        let config = r#"
            name = "local-ollama"
            base-url = "http://localhost:11434/v1"
        "#;

        let preset: LlmProviderPreset = toml::from_str(config).unwrap();
        assert_eq!(preset.name, "local-ollama");
        assert_eq!(preset.base_url, "http://localhost:11434/v1");
        assert_eq!(preset.api_style, "openai"); // Default value
        assert!(preset.api_key_file.is_none());
        assert!(preset.api_key_env.is_none());
        assert!(preset.api_key.is_none());
        assert!(preset.model.is_none());
    }
}
