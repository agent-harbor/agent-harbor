// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Research/ask-expert configuration types.
//!
//! This module provides configuration types for the `ah agent ask-expert` command,
//! which queries AI chat services via browser automation.

use serde::{Deserialize, Serialize};

/// Default chat service for ask-expert command.
///
/// Matches the ChatService enum in cloud_coding.rs but as a config value.
#[derive(
    Debug, Clone, Copy, Default, Serialize, Deserialize, schemars::JsonSchema, PartialEq, Eq,
)]
#[serde(rename_all = "kebab-case")]
pub enum ResearchService {
    /// ChatGPT (OpenAI)
    #[default]
    Chatgpt,
    /// Claude (Anthropic)
    Claude,
    /// Gemini (Google)
    Gemini,
    /// Grok (X.AI)
    Grok,
}

impl std::fmt::Display for ResearchService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ResearchService::Chatgpt => write!(f, "chatgpt"),
            ResearchService::Claude => write!(f, "claude"),
            ResearchService::Gemini => write!(f, "gemini"),
            ResearchService::Grok => write!(f, "grok"),
        }
    }
}

/// Configuration for research/ask-expert functionality.
///
/// This section configures defaults for the `ah agent ask-expert` command.
/// CLI arguments and environment variables take precedence over these settings.
///
/// Example configuration:
/// ```toml
/// [research]
/// service = "claude"
/// browser-profile = "research-agent"
/// timeout = 600
/// stream = true
/// ```
///
/// Environment variable overrides:
/// - `AGENT_RESEARCH_SERVICE`: Default chat service
/// - `AGENT_RESEARCH_PROFILE`: Browser profile name (falls back to `AGENT_BROWSER_PROFILE`)
/// - `AGENT_RESEARCH_TIMEOUT`: Request timeout in seconds
/// - `AGENT_RESEARCH_STREAM`: Enable streaming output ("true" or "false")
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, Default)]
#[serde(rename_all = "kebab-case")]
pub struct ResearchConfig {
    /// Default chat service to use (chatgpt, claude, gemini, grok).
    /// Defaults to "chatgpt" if not specified.
    pub service: Option<ResearchService>,

    /// Default browser profile name for authentication.
    /// If not specified, uses the global `browser-profile` setting or
    /// the `AGENT_BROWSER_PROFILE` environment variable.
    pub browser_profile: Option<String>,

    /// Default timeout in seconds for research requests.
    /// Defaults to 300 seconds (5 minutes) if not specified.
    pub timeout: Option<u64>,

    /// Enable streaming output by default.
    /// When enabled, response text is streamed to stderr as it arrives.
    /// Defaults to false if not specified.
    pub stream: Option<bool>,
}

impl ResearchConfig {
    /// Default timeout in seconds (5 minutes).
    pub const DEFAULT_TIMEOUT: u64 = 300;

    /// Get the configured timeout or the default value.
    pub fn timeout_or_default(&self) -> u64 {
        self.timeout.unwrap_or(Self::DEFAULT_TIMEOUT)
    }

    /// Get the configured service or the default value.
    pub fn service_or_default(&self) -> ResearchService {
        self.service.unwrap_or_default()
    }

    /// Get whether streaming is enabled (defaults to false).
    pub fn stream_enabled(&self) -> bool {
        self.stream.unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_research_config_defaults() {
        let config = ResearchConfig::default();
        assert_eq!(config.service_or_default(), ResearchService::Chatgpt);
        assert_eq!(config.timeout_or_default(), 300);
        assert!(!config.stream_enabled());
    }

    #[test]
    fn test_research_config_custom_values() {
        let config = ResearchConfig {
            service: Some(ResearchService::Claude),
            browser_profile: Some("my-profile".to_string()),
            timeout: Some(600),
            stream: Some(true),
        };
        assert_eq!(config.service_or_default(), ResearchService::Claude);
        assert_eq!(config.timeout_or_default(), 600);
        assert!(config.stream_enabled());
        assert_eq!(config.browser_profile.as_deref(), Some("my-profile"));
    }

    #[test]
    fn test_research_service_display() {
        assert_eq!(ResearchService::Chatgpt.to_string(), "chatgpt");
        assert_eq!(ResearchService::Claude.to_string(), "claude");
        assert_eq!(ResearchService::Gemini.to_string(), "gemini");
        assert_eq!(ResearchService::Grok.to_string(), "grok");
    }

    #[test]
    fn test_research_config_serialization() {
        let config = ResearchConfig {
            service: Some(ResearchService::Claude),
            browser_profile: Some("test".to_string()),
            timeout: Some(600),
            stream: Some(true),
        };

        let json = serde_json::to_value(&config).unwrap();
        assert_eq!(json["service"], "claude");
        assert_eq!(json["browser-profile"], "test");
        assert_eq!(json["timeout"], 600);
        assert_eq!(json["stream"], true);
    }

    #[test]
    fn test_research_config_deserialization() {
        let json = serde_json::json!({
            "service": "gemini",
            "browser-profile": "research",
            "timeout": 900,
            "stream": true
        });

        let config: ResearchConfig = serde_json::from_value(json).unwrap();
        assert_eq!(config.service, Some(ResearchService::Gemini));
        assert_eq!(config.browser_profile.as_deref(), Some("research"));
        assert_eq!(config.timeout, Some(900));
        assert_eq!(config.stream, Some(true));
    }
}
