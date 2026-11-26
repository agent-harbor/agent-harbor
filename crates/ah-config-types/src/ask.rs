// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration types for the `ah ask` and `ah research` commands.
//!
//! These types provide configuration for querying AI chat services and local
//! agent CLIs from the command line.

use serde::{Deserialize, Serialize};

use crate::research::ResearchService;

/// Thinking level for AI queries, controlling reasoning depth.
///
/// Higher levels produce more thorough responses but take longer.
#[derive(
    Debug, Clone, Copy, Default, Serialize, Deserialize, schemars::JsonSchema, PartialEq, Eq,
)]
#[serde(rename_all = "kebab-case")]
pub enum ThinkingLevel {
    /// Fast response, no extended thinking (default for `ah ask`)
    #[default]
    Instant,
    /// Enable thinking / reasoning mode
    Think,
    /// Extra thinking: higher reasoning budget, more thorough
    Xthink,
    /// Maximum reasoning depth. Slowest but most capable
    DeepThink,
}

impl std::fmt::Display for ThinkingLevel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ThinkingLevel::Instant => write!(f, "instant"),
            ThinkingLevel::Think => write!(f, "think"),
            ThinkingLevel::Xthink => write!(f, "xthink"),
            ThinkingLevel::DeepThink => write!(f, "deep-think"),
        }
    }
}

/// Configuration for the `ah ask` command.
///
/// Example configuration:
/// ```toml
/// [ask]
/// service-preference = ["chatgpt", "claude", "gemini", "grok"]
/// agent-preference = ["claude", "codex", "copilot", "cursor", "gemini", "amp"]
/// timeout = 120
/// stream = true
/// thinking-level = "instant"
/// allow-login = false
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, Default)]
#[serde(rename_all = "kebab-case")]
pub struct AskConfig {
    /// Preferred order of chat services to try.
    /// The first service with an authenticated browser profile is used.
    /// Default: ["chatgpt", "claude", "gemini", "grok"]
    pub service_preference: Option<Vec<ResearchService>>,

    /// Preferred order of local agent CLIs to try.
    /// Default: ["claude", "codex", "copilot", "cursor", "gemini", "amp"]
    pub agent_preference: Option<Vec<String>>,

    /// Default timeout in seconds per service.
    /// Defaults to 120 seconds if not specified.
    pub timeout: Option<u64>,

    /// Enable streaming output by default.
    /// Defaults to true if not specified.
    pub stream: Option<bool>,

    /// Default browser profile name for authentication.
    pub browser_profile: Option<String>,

    /// Deprecated and ignored. Browser automation uses the Electron app browser.
    pub browser_executable: Option<std::path::PathBuf>,

    /// Default thinking level for queries.
    /// Defaults to "instant" if not specified.
    pub thinking_level: Option<ThinkingLevel>,

    /// Allow using services without an authenticated browser profile.
    /// Defaults to false if not specified.
    pub allow_login: Option<bool>,

    /// Enable email-client-style background downloading and indexing of existing
    /// web chat conversations from authenticated browser profiles (`chatgpt`,
    /// `claude`, `gemini`, `grok`) into the local encrypted chat history database.
    ///
    /// Strictly disabled (`false`) by default so browser chat history is never
    /// scraped unless explicitly opted into by the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backfill_history: Option<bool>,

    /// Interval in seconds between background chat history sync sweeps when
    /// `backfill-history = true`. Defaults to 900 seconds (15 minutes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backfill_interval_secs: Option<u64>,

    /// Maximum number of conversations to download per `(provider, profile)`
    /// during a single background backfill sweep. Defaults to 50.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backfill_batch_limit: Option<usize>,

    /// Least time in milliseconds between the starts of two requests a chat
    /// history backfill sends to a provider (`ah chat-history backfill
    /// --request-spacing-ms` overrides it). `0` turns the spacing off; values
    /// above 600000 are rejected. Defaults to 2000
    /// (`specs/Encrypted-Chat-History-Database.md` §6.6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backfill_request_spacing_ms: Option<u64>,

    /// Days after which a backfill lists an account context to the end
    /// again instead of stopping early at its watermark (`ah chat-history
    /// backfill --full-listing` forces one). Defaults to 7
    /// (`specs/Chat-History-Sync-State.md` §5.2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backfill_full_listing_interval_days: Option<u64>,

    /// Days after which a conversation the provider lists without an update
    /// time is read again (its body replaced only when its content changed).
    /// Defaults to 30 (`specs/Chat-History-Sync-State.md` §5.6.1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backfill_unversioned_refresh_days: Option<u64>,

    /// Per-service limits that `ah ask --upload` refuses to exceed, keyed by
    /// service name (`[ask.upload-limits.gemini]`). A key set here replaces the
    /// built-in default for that service ([`UploadLimits::builtin_for`]); an
    /// unset key keeps it (`specs/Configuration.md` § `[ask]` Section,
    /// `ask.upload-limits.<service>`; Proposed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload_limits: Option<std::collections::BTreeMap<String, UploadLimits>>,
}

/// What one service accepts as real file attachments on one message
/// (`[ask.upload-limits.<service>]`).
///
/// Every key is optional so a config table can override one limit and keep
/// the others; [`AskConfig::upload_limits_for`] fills the rest from
/// [`UploadLimits::builtin_for`]. `None` after resolution means "no limit".
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub struct UploadLimits {
    /// Files per message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_files: Option<usize>,
    /// Bytes per file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_file_bytes: Option<u64>,
    /// Bytes of all files of one message together.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_total_bytes: Option<u64>,
    /// Whether a zip archive may be attached at all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accept_zip: Option<bool>,
    /// Files (not directories) inside one zip archive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_zip_entries: Option<usize>,
}

impl UploadLimits {
    /// The built-in limits for a service, from the vendors' published limits
    /// as read on 2026-11-26 (the source of each value is in
    /// `specs/Configuration.md` § `ask.upload-limits.<service>`).
    ///
    /// - Gemini: "Up to 10 files ... in the same prompt", 100 MB per non-video
    ///   file, a ZIP "may contain up to 10 files"
    ///   (<https://support.google.com/gemini/answer/14903178>).
    /// - ChatGPT: 512 MB per file
    ///   (<https://help.openai.com/en/articles/8555545-file-uploads-faq>). No
    ///   per-message count is published, so 10 is an assumption, and ZIP is not
    ///   in the supported-type list, so zips are refused unless configured.
    ///
    /// A service with no uploads support has no built-in limits (`None`): the
    /// caller refuses `--upload` for it.
    pub fn builtin_for(service: &str) -> Option<UploadLimits> {
        match service {
            "gemini" => Some(UploadLimits {
                max_files: Some(10),
                max_file_bytes: Some(100_000_000),
                max_total_bytes: None,
                accept_zip: Some(true),
                max_zip_entries: Some(10),
            }),
            "chatgpt" => Some(UploadLimits {
                max_files: Some(10),
                max_file_bytes: Some(512_000_000),
                max_total_bytes: None,
                accept_zip: Some(false),
                max_zip_entries: Some(10),
            }),
            _ => None,
        }
    }

    /// `self` with every unset key taken from `defaults`.
    fn or(self, defaults: UploadLimits) -> UploadLimits {
        UploadLimits {
            max_files: self.max_files.or(defaults.max_files),
            max_file_bytes: self.max_file_bytes.or(defaults.max_file_bytes),
            max_total_bytes: self.max_total_bytes.or(defaults.max_total_bytes),
            accept_zip: self.accept_zip.or(defaults.accept_zip),
            max_zip_entries: self.max_zip_entries.or(defaults.max_zip_entries),
        }
    }
}

impl AskConfig {
    /// Default timeout in seconds (2 minutes).
    pub const DEFAULT_TIMEOUT: u64 = 120;

    /// Default interval in seconds between background chat history sync sweeps (15 minutes).
    pub const DEFAULT_BACKFILL_INTERVAL_SECS: u64 = 900;

    /// Default maximum number of conversations fetched per background backfill batch.
    pub const DEFAULT_BACKFILL_BATCH_LIMIT: usize = 50;

    /// Default least time between two backfill requests to a provider (2 s).
    pub const DEFAULT_BACKFILL_REQUEST_SPACING_MS: u64 = 2000;

    /// Default days between complete listings of an account context (7).
    pub const DEFAULT_BACKFILL_FULL_LISTING_INTERVAL_DAYS: u64 = 7;

    /// Default days before an unversioned conversation is read again (30).
    pub const DEFAULT_BACKFILL_UNVERSIONED_REFRESH_DAYS: u64 = 30;

    /// Largest accepted backfill request spacing (10 minutes).
    pub const MAX_BACKFILL_REQUEST_SPACING_MS: u64 = 600_000;

    /// Default service preference order.
    pub const DEFAULT_SERVICE_PREFERENCE: &'static [ResearchService] = &[
        ResearchService::Chatgpt,
        ResearchService::Claude,
        ResearchService::Gemini,
        ResearchService::Grok,
    ];

    /// Default agent preference order.
    pub const DEFAULT_AGENT_PREFERENCE: &'static [&'static str] =
        &["claude", "codex", "copilot", "cursor", "gemini", "amp"];

    /// Get the configured timeout or the default value.
    pub fn timeout_or_default(&self) -> u64 {
        self.timeout.unwrap_or(Self::DEFAULT_TIMEOUT)
    }

    /// Get the configured thinking level or the default value.
    pub fn thinking_level_or_default(&self) -> ThinkingLevel {
        self.thinking_level.unwrap_or_default()
    }

    /// Get whether streaming is enabled (defaults to true).
    pub fn stream_enabled(&self) -> bool {
        self.stream.unwrap_or(true)
    }

    /// Get whether allow-login is enabled (defaults to false).
    pub fn allow_login_enabled(&self) -> bool {
        self.allow_login.unwrap_or(false)
    }

    /// Get whether background chat history backfill is enabled (defaults to `false`).
    pub fn backfill_history_enabled(&self) -> bool {
        self.backfill_history.unwrap_or(false)
    }

    /// Get the background backfill sweep interval in seconds (defaults to 900).
    pub fn backfill_interval_secs_or_default(&self) -> u64 {
        self.backfill_interval_secs
            .unwrap_or(Self::DEFAULT_BACKFILL_INTERVAL_SECS)
            .max(1)
    }

    /// Get the maximum number of conversations fetched per backfill sweep (defaults to 50).
    pub fn backfill_batch_limit_or_default(&self) -> usize {
        self.backfill_batch_limit.unwrap_or(Self::DEFAULT_BACKFILL_BATCH_LIMIT).max(1)
    }

    /// The backfill request spacing: `flag` (the CLI's `--request-spacing-ms`)
    /// over the configured value over the default.
    ///
    /// # Errors
    ///
    /// A message naming the source when the value exceeds
    /// [`Self::MAX_BACKFILL_REQUEST_SPACING_MS`].
    pub fn backfill_request_spacing_ms_or_default(&self, flag: Option<u64>) -> Result<u64, String> {
        let (value, source) = match (flag, self.backfill_request_spacing_ms) {
            (Some(v), _) => (v, "--request-spacing-ms"),
            (None, Some(v)) => (v, "[ask] backfill-request-spacing-ms"),
            (None, None) => return Ok(Self::DEFAULT_BACKFILL_REQUEST_SPACING_MS),
        };
        if value > Self::MAX_BACKFILL_REQUEST_SPACING_MS {
            return Err(format!(
                "{source} is {value}; it must be at most {} (milliseconds)",
                Self::MAX_BACKFILL_REQUEST_SPACING_MS
            ));
        }
        Ok(value)
    }

    /// Days between complete listings (`[ask] backfill-full-listing-interval-days`, default 7).
    pub fn backfill_full_listing_interval_days_or_default(&self) -> u64 {
        self.backfill_full_listing_interval_days
            .unwrap_or(Self::DEFAULT_BACKFILL_FULL_LISTING_INTERVAL_DAYS)
    }

    /// Days before an unversioned conversation is read again
    /// (`[ask] backfill-unversioned-refresh-days`, default 30).
    pub fn backfill_unversioned_refresh_days_or_default(&self) -> u64 {
        self.backfill_unversioned_refresh_days
            .unwrap_or(Self::DEFAULT_BACKFILL_UNVERSIONED_REFRESH_DAYS)
    }

    /// The upload limits for `service`: the configured table over the
    /// built-in defaults, key by key. `None` when the service has no built-in
    /// upload support, whatever the config says: a config table cannot add
    /// uploads to an adapter that has no upload path.
    pub fn upload_limits_for(&self, service: &str) -> Option<UploadLimits> {
        let builtin = UploadLimits::builtin_for(service)?;
        let configured =
            self.upload_limits.as_ref().and_then(|limits| limits.get(service)).cloned();
        Some(configured.unwrap_or_default().or(builtin))
    }

    /// Get the service preference list or the default order.
    pub fn service_preference_or_default(&self) -> Vec<ResearchService> {
        self.service_preference
            .clone()
            .unwrap_or_else(|| Self::DEFAULT_SERVICE_PREFERENCE.to_vec())
    }

    /// Get the agent preference list or the default order.
    pub fn agent_preference_or_default(&self) -> Vec<String> {
        self.agent_preference.clone().unwrap_or_else(|| {
            Self::DEFAULT_AGENT_PREFERENCE.iter().map(|s| s.to_string()).collect()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upload_limits_default_to_the_published_vendor_limits() {
        let config = AskConfig::default();
        let gemini = config.upload_limits_for("gemini").expect("gemini takes uploads");
        assert_eq!(gemini.max_files, Some(10));
        assert_eq!(gemini.max_file_bytes, Some(100_000_000));
        assert_eq!(gemini.max_total_bytes, None);
        assert_eq!(gemini.accept_zip, Some(true));
        assert_eq!(gemini.max_zip_entries, Some(10));
        let chatgpt = config.upload_limits_for("chatgpt").expect("chatgpt takes uploads");
        assert_eq!(chatgpt.max_file_bytes, Some(512_000_000));
        assert_eq!(chatgpt.accept_zip, Some(false));
        assert_eq!(config.upload_limits_for("claude"), None);
    }

    #[test]
    fn a_configured_upload_limit_replaces_only_its_own_key() {
        let config: AskConfig = toml::from_str(
            r#"
            [upload-limits.chatgpt]
            accept-zip = true
            max-total-bytes = 1000

            [upload-limits.claude]
            max-files = 3
            "#,
        )
        .expect("parses");
        let chatgpt = config.upload_limits_for("chatgpt").expect("chatgpt takes uploads");
        assert_eq!(chatgpt.accept_zip, Some(true));
        assert_eq!(chatgpt.max_total_bytes, Some(1000));
        // Unset keys keep the built-in values.
        assert_eq!(chatgpt.max_files, Some(10));
        assert_eq!(chatgpt.max_file_bytes, Some(512_000_000));
        // A table for a service with no upload path does not enable uploads.
        assert_eq!(config.upload_limits_for("claude"), None);
    }

    #[test]
    fn test_ask_config_defaults() {
        let config = AskConfig::default();
        assert_eq!(config.timeout_or_default(), 120);
        assert_eq!(config.thinking_level_or_default(), ThinkingLevel::Instant);
        assert!(config.stream_enabled());
        assert!(!config.allow_login_enabled());
        assert!(!config.backfill_history_enabled());
        assert_eq!(config.backfill_interval_secs_or_default(), 900);
        assert_eq!(config.backfill_batch_limit_or_default(), 50);
        assert_eq!(
            config.backfill_request_spacing_ms_or_default(None),
            Ok(2000)
        );
        assert_eq!(config.backfill_full_listing_interval_days_or_default(), 7);
        assert_eq!(config.backfill_unversioned_refresh_days_or_default(), 30);
    }

    #[test]
    fn test_ask_config_custom_values() {
        let config = AskConfig {
            service_preference: Some(vec![ResearchService::Claude, ResearchService::Chatgpt]),
            agent_preference: Some(vec!["claude".to_string()]),
            timeout: Some(60),
            stream: Some(false),
            browser_profile: Some("work".to_string()),
            browser_executable: None,
            thinking_level: Some(ThinkingLevel::Think),
            allow_login: Some(true),
            backfill_history: Some(true),
            backfill_interval_secs: Some(300),
            backfill_batch_limit: Some(25),
            backfill_request_spacing_ms: Some(500),
            backfill_full_listing_interval_days: Some(3),
            backfill_unversioned_refresh_days: Some(10),
            upload_limits: None,
        };
        assert_eq!(config.timeout_or_default(), 60);
        assert_eq!(config.thinking_level_or_default(), ThinkingLevel::Think);
        assert!(!config.stream_enabled());
        assert!(config.allow_login_enabled());
        assert!(config.backfill_history_enabled());
        assert_eq!(config.backfill_interval_secs_or_default(), 300);
        assert_eq!(config.backfill_batch_limit_or_default(), 25);
        assert_eq!(config.backfill_request_spacing_ms_or_default(None), Ok(500));
        assert_eq!(config.backfill_full_listing_interval_days_or_default(), 3);
        assert_eq!(config.backfill_unversioned_refresh_days_or_default(), 10);
        // The flag overrides the key, and 0 turns the spacing off.
        assert_eq!(
            config.backfill_request_spacing_ms_or_default(Some(0)),
            Ok(0)
        );
    }

    #[test]
    fn test_thinking_level_display() {
        assert_eq!(ThinkingLevel::Instant.to_string(), "instant");
        assert_eq!(ThinkingLevel::Think.to_string(), "think");
        assert_eq!(ThinkingLevel::Xthink.to_string(), "xthink");
        assert_eq!(ThinkingLevel::DeepThink.to_string(), "deep-think");
    }

    #[test]
    fn test_ask_config_serialization() {
        let config = AskConfig {
            service_preference: Some(vec![ResearchService::Claude]),
            agent_preference: None,
            timeout: Some(60),
            stream: Some(true),
            browser_profile: None,
            browser_executable: None,
            thinking_level: Some(ThinkingLevel::DeepThink),
            allow_login: Some(false),
            backfill_history: Some(false),
            backfill_interval_secs: None,
            backfill_batch_limit: None,
            backfill_request_spacing_ms: None,
            backfill_full_listing_interval_days: None,
            backfill_unversioned_refresh_days: None,
            upload_limits: None,
        };

        let json = serde_json::to_value(&config).unwrap();
        assert_eq!(json["timeout"], 60);
        assert_eq!(json["stream"], true);
        assert_eq!(json["thinking-level"], "deep-think");
        assert_eq!(json["allow-login"], false);
        assert_eq!(json["backfill-history"], false);
    }

    #[test]
    fn test_ask_config_deserialization() {
        let json = serde_json::json!({
            "service-preference": ["claude", "gemini"],
            "timeout": 90,
            "stream": false,
            "thinking-level": "xthink",
            "allow-login": true,
            "backfill-history": true,
            "backfill-interval-secs": 600,
            "backfill-batch-limit": 100,
            "backfill-request-spacing-ms": 600001
        });

        let config: AskConfig = serde_json::from_value(json).unwrap();
        assert_eq!(
            config.service_preference,
            Some(vec![ResearchService::Claude, ResearchService::Gemini])
        );
        assert_eq!(config.timeout, Some(90));
        assert_eq!(config.stream, Some(false));
        assert_eq!(config.thinking_level, Some(ThinkingLevel::Xthink));
        assert_eq!(config.allow_login, Some(true));
        assert!(config.backfill_history_enabled());
        assert_eq!(config.backfill_interval_secs_or_default(), 600);
        assert_eq!(config.backfill_batch_limit_or_default(), 100);
        assert_eq!(config.backfill_request_spacing_ms, Some(600_001));
        assert_eq!(
            config.backfill_request_spacing_ms_or_default(None),
            Err(
                "[ask] backfill-request-spacing-ms is 600001; it must be at most 600000 (milliseconds)"
                    .to_string()
            )
        );
        assert_eq!(
            config.backfill_request_spacing_ms_or_default(Some(600_000)),
            Ok(600_000)
        );
    }

    #[test]
    fn test_default_preferences() {
        let config = AskConfig::default();
        let services = config.service_preference_or_default();
        assert_eq!(services.len(), 4);
        assert_eq!(services[0], ResearchService::Chatgpt);

        let agents = config.agent_preference_or_default();
        assert_eq!(agents.len(), 6);
        assert_eq!(agents[0], "claude");
    }
}
