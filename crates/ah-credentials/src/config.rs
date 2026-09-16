// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration integration for credentials management

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::str::FromStr;

/// Credential failover mode for mid-session account rotation.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum FailoverMode {
    /// Do not rotate credentials mid-session.
    Disabled,
    /// Restart the native agent and resume native session state.
    #[default]
    NativeRestart,
    /// Switch credentials inside the LLM API proxy.
    ProxySwitch,
}

/// Per-agent/auth-mode failover override.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub struct FailoverOverride {
    pub agent: String,
    pub auth_mode: String,
    pub mode: FailoverMode,
    #[serde(default)]
    pub acknowledge_subscription_proxy_risk: bool,
    pub acknowledged_by: Option<String>,
    pub acknowledged_at: Option<String>,
}

/// Strategy for selecting which credential account to use when multiple are available.
///
/// This controls how the system chooses between multiple active accounts for the same
/// agent type during session creation. See M9 of Credentials-Management.status.md.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum SelectionStrategy {
    /// Default behavior: use config defaults, most-recently-used, or prompt.
    /// This matches the M5 priority chain without additional rotation logic.
    #[default]
    Default,

    /// Round-robin selection: cycle through active accounts in order.
    /// Tracks rotation state per agent type, wraps around when reaching the end.
    /// Works even when no usage/limit data is available.
    RoundRobin,

    /// Highest-limit selection: pick the account with the largest remaining quota.
    /// Uses cached telemetry data from M6 auto-verification.
    /// Falls back to round-robin when no limit data is available.
    HighestLimit,

    /// Scored-policy selection (see `selection::score_account`): combines
    /// weekly-pressure (depletion goal), fresh-window bonus, rolling-cap
    /// risk, failure back-off, and a rotation tie-breaker into a single
    /// score. Multi-account aware (so callers running N concurrent
    /// reviewers can round-robin across slots while still respecting the
    /// per-account concurrency cap). With no telemetry adapter wired for
    /// an agent the policy degrades to "round-robin + concurrency cap +
    /// health-probe back-off", strictly stronger than `RoundRobin`.
    /// Kept side-by-side with `RoundRobin` and `HighestLimit` while we
    /// collect operational data on which policy to keep.
    Auto,
}

impl SelectionStrategy {
    /// The set of human-readable strategy names accepted by the CLI flag
    /// parser. Kept here (rather than on the clap side) so the spec, the
    /// help text, and the parser stay in sync.
    pub const CLI_VALUES: &'static [&'static str] =
        &["default", "round-robin", "highest-limit", "auto"];

    /// Render the strategy as the same kebab-case string the CLI parser
    /// accepts. Useful for `--help` text, log lines, and round-trip tests.
    pub fn as_cli_str(&self) -> &'static str {
        match self {
            SelectionStrategy::Default => "default",
            SelectionStrategy::RoundRobin => "round-robin",
            SelectionStrategy::HighestLimit => "highest-limit",
            SelectionStrategy::Auto => "auto",
        }
    }
}

impl FromStr for SelectionStrategy {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        // Accept both kebab-case (the spec form) and snake_case (handy
        // when the value lands here via `RUST_LOG`-style env vars).
        match s.trim() {
            "default" => Ok(SelectionStrategy::Default),
            "round-robin" | "round_robin" | "roundrobin" => Ok(SelectionStrategy::RoundRobin),
            "highest-limit" | "highest_limit" | "highestlimit" => {
                Ok(SelectionStrategy::HighestLimit)
            }
            "auto" => Ok(SelectionStrategy::Auto),
            other => Err(format!(
                "unknown selection strategy {other:?}; expected one of {:?}",
                SelectionStrategy::CLI_VALUES
            )),
        }
    }
}

/// Credentials-related configuration section
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, Default)]
#[serde(rename_all = "kebab-case")]
pub struct CredentialsConfig {
    /// Custom storage path for credentials directory
    /// If not set, uses the standard config directory
    pub storage_path: Option<PathBuf>,

    /// Default accounts to use when no account is specified
    /// Maps agent type to account identifier
    #[serde(default)]
    pub default_accounts: std::collections::HashMap<String, String>,

    /// Auto-verification settings
    #[serde(default)]
    pub auto_verify: AutoVerifyConfig,

    /// Usage-limit refresh settings for browser-backed provider telemetry
    #[serde(default)]
    pub usage_refresh: UsageRefreshConfig,

    /// Cryptography tunables (Argon2 + cache TTL)
    #[serde(default)]
    pub crypto: CryptoTunables,

    /// Strategy for selecting credentials when multiple accounts are available.
    /// Options: "default", "round-robin", "highest-limit"
    #[serde(default)]
    pub selection_strategy: SelectionStrategy,

    /// Enable automatic credential switching in the proxy on 401/403/429 errors.
    /// When enabled, the proxy will try alternate credentials before failing.
    /// This provides defense-in-depth alongside selection strategies.
    #[serde(default)]
    pub proxy_auto_switch: bool,

    /// Default mid-session failover mode.
    #[serde(default)]
    pub failover_mode: FailoverMode,

    /// Agent/auth-mode specific failover overrides.
    #[serde(default)]
    pub failover_overrides: Vec<FailoverOverride>,

    /// Base configuration directory (resolved by config-core)
    /// This is set when extracting from resolved configuration
    #[serde(skip)]
    pub base_config_dir: Option<PathBuf>,

    /// Override for AH_HOME (used for testing to avoid environment conflicts)
    #[serde(skip)]
    pub ah_home_override: Option<PathBuf>,
}

/// Auto-verification configuration
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, Default)]
#[serde(rename_all = "kebab-case")]
pub struct AutoVerifyConfig {
    /// Whether to verify credentials on startup
    #[serde(default)]
    pub on_start: bool,

    /// Interval for background verification (in seconds)
    /// None means no background verification
    pub interval: Option<u64>,
}

/// Browser-backed usage telemetry refresh configuration.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub struct UsageRefreshConfig {
    /// Whether unattended browser usage refresh is enabled.
    #[serde(default)]
    pub enabled: bool,

    /// Refresh interval in seconds. Defaults to 30 minutes.
    #[serde(default = "UsageRefreshConfig::default_interval_seconds")]
    pub interval_seconds: u64,
}

impl Default for UsageRefreshConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            interval_seconds: Self::default_interval_seconds(),
        }
    }
}

impl UsageRefreshConfig {
    pub const fn default_interval_seconds() -> u64 {
        30 * 60
    }
}

/// Cryptography tuning options surfaced via config
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub struct CryptoTunables {
    /// Argon2 memory cost in KiB (default 64 MiB)
    #[serde(default = "CryptoTunables::default_memory_kib")]
    pub memory_kib: u32,

    /// Argon2 iterations/time cost (default 3)
    #[serde(default = "CryptoTunables::default_iterations")]
    pub iterations: u32,

    /// Argon2 parallelism (lanes) (default 1)
    #[serde(default = "CryptoTunables::default_parallelism")]
    pub parallelism: u32,

    /// Session cache TTL in seconds (default 900s = 15m)
    #[serde(default = "CryptoTunables::default_cache_ttl_secs")]
    pub cache_ttl_secs: u64,
}

impl Default for CryptoTunables {
    fn default() -> Self {
        Self {
            memory_kib: crate::crypto::DEFAULT_MEMORY_KIB,
            iterations: crate::crypto::DEFAULT_ITERATIONS,
            parallelism: crate::crypto::DEFAULT_PARALLELISM,
            cache_ttl_secs: crate::crypto::DEFAULT_CACHE_TTL.as_secs(),
        }
    }
}

impl CryptoTunables {
    const fn default_memory_kib() -> u32 {
        crate::crypto::DEFAULT_MEMORY_KIB
    }
    const fn default_iterations() -> u32 {
        crate::crypto::DEFAULT_ITERATIONS
    }
    const fn default_parallelism() -> u32 {
        crate::crypto::DEFAULT_PARALLELISM
    }
    const fn default_cache_ttl_secs() -> u64 {
        crate::crypto::DEFAULT_CACHE_TTL.as_secs()
    }
}

impl CredentialsConfig {
    /// Set the base configuration directory (resolved by config-core)
    pub fn with_base_config_dir(mut self, base_dir: PathBuf) -> Self {
        self.base_config_dir = Some(base_dir);
        self
    }

    /// Extract credentials config from resolved config-core configuration
    pub fn from_resolved_config(
        resolved_json: &serde_json::Value,
        base_config_dir: PathBuf,
    ) -> crate::error::Result<Self> {
        use config_core::extract::get_at;

        // Try to extract the credentials section
        let mut config: CredentialsConfig =
            get_at(resolved_json, "credentials").unwrap_or_else(|_| CredentialsConfig::default());

        // Set the base config directory from config-core resolution
        config.base_config_dir = Some(base_config_dir);
        config.validate_failover_overrides()?;

        Ok(config)
    }

    /// Get the credentials storage directory path
    /// Precedence: storage_path > AH_HOME > base_config_dir > dirs::config_dir
    pub fn storage_dir(&self) -> Result<PathBuf, crate::Error> {
        // First priority: explicit storage path from config
        if let Some(custom_path) = &self.storage_path {
            return Ok(custom_path.clone());
        }

        // Second priority: AH_HOME environment variable (or test override)
        // Note: ah_home_override is for testing, AH_HOME is the real environment variable
        if let Some(ah_home_override) = &self.ah_home_override {
            return Ok(ah_home_override.join("credentials"));
        }
        if let Ok(ah_home) = std::env::var("AH_HOME") {
            return Ok(PathBuf::from(ah_home).join("credentials"));
        }

        // Third priority: base config directory from config-core resolution
        if let Some(base_dir) = &self.base_config_dir {
            return Ok(base_dir.join("credentials"));
        }

        // Fourth priority: fallback to standard config directory
        let base_dir = dirs::config_dir().ok_or_else(|| {
            crate::Error::Config("Could not determine config directory".to_string())
        })?;
        Ok(base_dir.join("agent-harbor").join("credentials"))
    }

    /// Get the accounts.toml file path
    pub fn accounts_file(&self) -> Result<PathBuf, crate::Error> {
        Ok(self.storage_dir()?.join("accounts.toml"))
    }

    /// Get the keys directory path
    pub fn keys_dir(&self) -> Result<PathBuf, crate::Error> {
        Ok(self.storage_dir()?.join("keys"))
    }

    /// Get the temp directory path
    pub fn temp_dir(&self) -> Result<PathBuf, crate::Error> {
        Ok(self.storage_dir()?.join("temp"))
    }

    /// Get the rotation state file path for tracking round-robin selection indices.
    ///
    /// This file stores per-agent rotation indices that persist across process restarts,
    /// enabling round-robin credential selection to continue from where it left off.
    pub fn rotation_state_file(&self) -> Result<PathBuf, crate::Error> {
        Ok(self.storage_dir()?.join("rotation-state.toml"))
    }

    /// Get the default account for a given agent type
    pub fn default_account_for_agent(&self, agent: &str) -> Option<&str> {
        self.default_accounts.get(agent).map(|s| s.as_str())
    }

    /// Resolve the effective failover mode for an agent/auth-mode pair.
    ///
    /// Claude and Codex subscription credentials default to native restart even
    /// when the global mode is `proxy-switch`; routing those subscriptions
    /// through the proxy requires an explicit acknowledged override.
    pub fn effective_failover_mode(&self, agent: &str, auth_mode: &str) -> FailoverMode {
        let normalized_agent = normalize_failover_value(agent);
        let normalized_auth_mode = normalize_failover_value(auth_mode);

        if let Some(override_entry) = self.failover_overrides.iter().find(|override_entry| {
            normalize_failover_value(&override_entry.agent) == normalized_agent
                && normalize_failover_value(&override_entry.auth_mode) == normalized_auth_mode
        }) {
            return override_entry.mode;
        }

        if matches!(self.failover_mode, FailoverMode::ProxySwitch)
            && is_guarded_subscription_proxy(&normalized_agent, &normalized_auth_mode)
        {
            return FailoverMode::NativeRestart;
        }

        self.failover_mode
    }

    /// Build KDF parameters from tunables, generating a fresh salt.
    pub fn kdf_params(&self) -> crate::error::Result<crate::crypto::KdfParams> {
        crate::crypto::KdfParams::new(
            self.crypto.memory_kib,
            self.crypto.iterations,
            self.crypto.parallelism,
            None,
        )
    }

    /// Build a key cache honoring configured TTL
    pub fn key_cache(&self) -> crate::crypto::KeyCache {
        crate::crypto::KeyCache::with_ttl(std::time::Duration::from_secs(
            self.crypto.cache_ttl_secs,
        ))
    }

    /// Validate failover overrides that require explicit user acknowledgement.
    pub fn validate_failover_overrides(&self) -> crate::error::Result<()> {
        for override_entry in &self.failover_overrides {
            let risky_subscription_proxy = matches!(override_entry.mode, FailoverMode::ProxySwitch)
                && is_guarded_subscription_proxy(
                    &normalize_failover_value(&override_entry.agent),
                    &normalize_failover_value(&override_entry.auth_mode),
                );

            if risky_subscription_proxy && !override_entry.acknowledge_subscription_proxy_risk {
                return Err(crate::Error::Config(format!(
                    "{} oauth_subscription proxy-switch requires acknowledge-subscription-proxy-risk = true",
                    override_entry.agent
                )));
            }
        }

        Ok(())
    }
}

fn is_guarded_subscription_proxy(agent: &str, auth_mode: &str) -> bool {
    matches!(agent, "claude" | "codex") && matches!(auth_mode, "oauth_subscription")
}

fn normalize_failover_value(value: &str) -> String {
    let normalized = value.trim().replace('-', "_").to_ascii_lowercase();
    if normalized == "o_auth_subscription" {
        "oauth_subscription".to_string()
    } else {
        normalized
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// Verifies storage_dir returns custom path when set, or default path otherwise.
    #[test]
    fn test_credentials_config_storage_dir() {
        // Test with custom storage path
        let mut config = CredentialsConfig {
            storage_path: Some("/custom/path".into()),
            default_accounts: HashMap::new(),
            auto_verify: Default::default(),
            usage_refresh: Default::default(),
            crypto: Default::default(),
            selection_strategy: Default::default(),
            proxy_auto_switch: false,
            failover_mode: Default::default(),
            failover_overrides: Default::default(),
            base_config_dir: None,
            ah_home_override: None,
        };

        assert_eq!(
            config.storage_dir().unwrap(),
            std::path::PathBuf::from("/custom/path")
        );

        // Test without custom storage path (should use default logic)
        config.storage_path = None;
        let storage_dir = config.storage_dir().unwrap();
        // Should use the standard agent-harbor credentials suffix even when
        // the platform config root itself is user-customized.
        assert_eq!(storage_dir.file_name().unwrap(), "credentials");
        if let Ok(ah_home) = std::env::var("AH_HOME") {
            assert_eq!(
                storage_dir,
                std::path::Path::new(&ah_home).join("credentials")
            );
        } else {
            assert_eq!(
                storage_dir.parent().unwrap().file_name().unwrap(),
                "agent-harbor"
            );
        }
    }

    /// Tests default account lookup returns correct agent mappings or None.
    #[test]
    fn test_credentials_config_default_accounts() {
        let mut default_accounts = HashMap::new();
        default_accounts.insert("codex".to_string(), "work-account".to_string());
        default_accounts.insert("claude".to_string(), "personal-account".to_string());

        let config = CredentialsConfig {
            storage_path: None,
            default_accounts,
            auto_verify: Default::default(),
            usage_refresh: Default::default(),
            crypto: Default::default(),
            selection_strategy: Default::default(),
            proxy_auto_switch: false,
            failover_mode: Default::default(),
            failover_overrides: Default::default(),
            base_config_dir: None,
            ah_home_override: None,
        };

        assert_eq!(
            config.default_account_for_agent("codex"),
            Some("work-account")
        );
        assert_eq!(
            config.default_account_for_agent("claude"),
            Some("personal-account")
        );
        assert_eq!(config.default_account_for_agent("cursor"), None);
    }

    /// Verifies AutoVerifyConfig defaults to disabled with no interval.
    #[test]
    fn test_auto_verify_config_defaults() {
        let config = AutoVerifyConfig::default();
        assert!(!config.on_start);
        assert!(config.interval.is_none());
    }

    #[test]
    fn test_usage_refresh_config_defaults_to_opt_out() {
        let config = UsageRefreshConfig::default();
        assert!(!config.enabled);
        assert_eq!(config.interval_seconds, 30 * 60);

        let parsed: CredentialsConfig = toml::from_str("").unwrap();
        assert!(!parsed.usage_refresh.enabled);
        assert_eq!(parsed.usage_refresh.interval_seconds, 30 * 60);
    }

    // =========================================================================
    // M9 Selection Strategy Tests
    // =========================================================================

    /// Verifies SelectionStrategy defaults to Default.
    #[test]
    fn test_selection_strategy_default() {
        let strategy = SelectionStrategy::default();
        assert_eq!(strategy, SelectionStrategy::Default);
    }

    /// Verifies SelectionStrategy serializes to kebab-case.
    #[test]
    fn test_selection_strategy_serialization() {
        // Test Default
        let json = serde_json::to_string(&SelectionStrategy::Default).unwrap();
        assert_eq!(json, r#""default""#);

        // Test RoundRobin
        let json = serde_json::to_string(&SelectionStrategy::RoundRobin).unwrap();
        assert_eq!(json, r#""round-robin""#);

        // Test HighestLimit
        let json = serde_json::to_string(&SelectionStrategy::HighestLimit).unwrap();
        assert_eq!(json, r#""highest-limit""#);
    }

    /// Verifies SelectionStrategy deserializes from kebab-case.
    #[test]
    fn test_selection_strategy_deserialization() {
        let default: SelectionStrategy = serde_json::from_str(r#""default""#).unwrap();
        assert_eq!(default, SelectionStrategy::Default);

        let round_robin: SelectionStrategy = serde_json::from_str(r#""round-robin""#).unwrap();
        assert_eq!(round_robin, SelectionStrategy::RoundRobin);

        let highest_limit: SelectionStrategy = serde_json::from_str(r#""highest-limit""#).unwrap();
        assert_eq!(highest_limit, SelectionStrategy::HighestLimit);
    }

    /// Verifies CredentialsConfig includes selection-strategy and proxy-auto-switch.
    #[test]
    fn test_credentials_config_m9_options() {
        let config = CredentialsConfig::default();
        assert_eq!(config.selection_strategy, SelectionStrategy::Default);
        assert!(!config.proxy_auto_switch);
        assert_eq!(config.failover_mode, FailoverMode::NativeRestart);
        assert!(config.failover_overrides.is_empty());

        // Test with custom values
        let toml_config = r#"
selection-strategy = "round-robin"
proxy-auto-switch = true
failover-mode = "proxy-switch"

[usage-refresh]
enabled = true
interval-seconds = 900

[[failover-overrides]]
agent = "custom-agent"
auth-mode = "api_key"
mode = "proxy-switch"
"#;
        let parsed: CredentialsConfig = toml::from_str(toml_config).unwrap();
        assert_eq!(parsed.selection_strategy, SelectionStrategy::RoundRobin);
        assert!(parsed.proxy_auto_switch);
        assert!(parsed.usage_refresh.enabled);
        assert_eq!(parsed.usage_refresh.interval_seconds, 900);
        assert_eq!(parsed.failover_mode, FailoverMode::ProxySwitch);
        assert_eq!(parsed.failover_overrides.len(), 1);
    }

    /// Verifies rotation_state_file returns correct path.
    #[test]
    fn test_rotation_state_file_path() {
        let config = CredentialsConfig {
            storage_path: Some("/custom/path".into()),
            ..Default::default()
        };
        let rotation_file = config.rotation_state_file().unwrap();
        assert_eq!(
            rotation_file,
            std::path::PathBuf::from("/custom/path/rotation-state.toml")
        );
    }

    #[test]
    fn test_subscription_proxy_switch_requires_acknowledgement() {
        let config: CredentialsConfig = toml::from_str(
            r#"
[[failover-overrides]]
agent = "codex"
auth-mode = "oauth_subscription"
mode = "proxy-switch"
"#,
        )
        .unwrap();

        let error = config.validate_failover_overrides().unwrap_err().to_string();
        assert!(
            error.contains("acknowledge-subscription-proxy-risk"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn test_acknowledged_subscription_proxy_switch_is_accepted() {
        let config: CredentialsConfig = toml::from_str(
            r#"
[[failover-overrides]]
agent = "claude"
auth-mode = "oauth_subscription"
mode = "proxy-switch"
acknowledge-subscription-proxy-risk = true
"#,
        )
        .unwrap();

        config.validate_failover_overrides().unwrap();
    }

    #[test]
    fn test_non_subscription_proxy_switch_does_not_require_acknowledgement() {
        let config: CredentialsConfig = toml::from_str(
            r#"
[[failover-overrides]]
agent = "some-proxy-compatible-agent"
auth-mode = "api_key"
mode = "proxy-switch"
"#,
        )
        .unwrap();

        config.validate_failover_overrides().unwrap();
    }

    #[test]
    fn native_failover_does_not_route_default_subscription_through_proxy() {
        let config = CredentialsConfig {
            failover_mode: FailoverMode::ProxySwitch,
            proxy_auto_switch: true,
            ..Default::default()
        };

        assert_eq!(
            config.effective_failover_mode("claude", "oauth_subscription"),
            FailoverMode::NativeRestart
        );
        assert_eq!(
            config.effective_failover_mode("codex", "o_auth_subscription"),
            FailoverMode::NativeRestart
        );
        assert_eq!(
            config.effective_failover_mode("custom-agent", "oauth_subscription"),
            FailoverMode::ProxySwitch
        );
    }

    #[test]
    fn explicit_acknowledged_proxy_override_routes_through_proxy() {
        let config: CredentialsConfig = toml::from_str(
            r#"
failover-mode = "native-restart"

[[failover-overrides]]
agent = "codex"
auth-mode = "oauth_subscription"
mode = "proxy-switch"
acknowledge-subscription-proxy-risk = true
"#,
        )
        .unwrap();

        config.validate_failover_overrides().unwrap();
        assert_eq!(
            config.effective_failover_mode("codex", "o_auth_subscription"),
            FailoverMode::ProxySwitch
        );
    }
}
