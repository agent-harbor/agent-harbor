// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `[credentials.account-limits]`: the account limits refresh scheduler's
//! settings (`specs/Account-Limits-Dashboard.md` § Refresh scheduler;
//! `specs/Configuration.md`; milestone AL10), and
//! `[credentials.usage-refresh]`, whose `enabled` and `interval-seconds` are
//! read as aliases of `refresh-enabled` and `base-interval`.
//!
//! ```toml
//! [credentials.account-limits]
//! refresh-enabled = false        # unattended refresh by this device's daemon
//! base-interval = "30m"
//! min-interval = "2m"
//! max-interval = "4h"
//! collectors = ["provider_api", "agent_screen", "browser_page"]
//! browser-enabled = false
//! agent-screen-enabled = false   # starts agent processes (milestone AL19)
//! sync-server = ""               # empty = no sync (milestone AL16)
//! ```
//!
//! `ah config <key> <value>` writes every value as a TOML string, so the
//! flags accept `true`/`false` as booleans or as those strings
//! ([`ConfigFlag`]), and the intervals accept the configuration duration
//! syntax (`30m`, `2h`, a bare number of seconds) as a string or an integer
//! ([`ConfigDurationValue`]). [`AccountLimitsSettings::resolve`] turns the two
//! tables into the effective settings the scheduler re-reads on every tick.

use std::time::Duration;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::duration::parse_config_duration;

/// A boolean as TOML writes it, or as the string `ah config` writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(untagged)]
pub enum ConfigFlag {
    /// `true` / `false`.
    Bool(bool),
    /// `"true"` / `"false"`.
    Text(FlagText),
}

/// The two spellings of [`ConfigFlag::Text`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "lowercase")]
pub enum FlagText {
    /// `"true"`.
    True,
    /// `"false"`.
    False,
}

impl ConfigFlag {
    /// The flag's value.
    pub fn value(self) -> bool {
        match self {
            ConfigFlag::Bool(value) => value,
            ConfigFlag::Text(FlagText::True) => true,
            ConfigFlag::Text(FlagText::False) => false,
        }
    }
}

/// An interval: whole seconds, or the configuration duration syntax
/// ([`parse_config_duration`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(untagged)]
pub enum ConfigDurationValue {
    /// Whole seconds.
    Seconds(u64),
    /// `45s`, `30m`, `2h`, `1d`, or a bare number of seconds.
    Text(String),
}

impl ConfigDurationValue {
    /// The duration, or why it is not one.
    pub fn duration(&self) -> Result<Duration, String> {
        match self {
            ConfigDurationValue::Seconds(seconds) => Ok(Duration::from_secs(*seconds)),
            ConfigDurationValue::Text(text) => {
                parse_config_duration(text).map_err(|error| error.to_string())
            }
        }
    }
}

/// A collector class this device may run (`collectors`), cheapest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum AccountLimitsCollectorKind {
    /// Rank 2: the provider usage APIs.
    ProviderApi,
    /// Rank 3: the agents' own usage screens, read from a headless agent
    /// process (also needs `agent-screen-enabled`; milestone AL19).
    AgentScreen,
    /// Rank 4: headless browser pages (also needs `browser-enabled`).
    BrowserPage,
}

/// The `[credentials.account-limits]` table.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct AccountLimitsConfig {
    /// Unattended refresh by this device's daemon. Off by default.
    ///
    /// Key: `credentials.account-limits.refresh-enabled`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_enabled: Option<ConfigFlag>,

    /// The base interval the adaptive rule shortens or lengthens (30m).
    ///
    /// Key: `credentials.account-limits.base-interval`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_interval: Option<ConfigDurationValue>,

    /// The shortest interval (2m).
    ///
    /// Key: `credentials.account-limits.min-interval`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_interval: Option<ConfigDurationValue>,

    /// The longest interval (4h).
    ///
    /// Key: `credentials.account-limits.max-interval`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_interval: Option<ConfigDurationValue>,

    /// The collector classes this device may run, cheapest first.
    ///
    /// Key: `credentials.account-limits.collectors`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collectors: Option<Vec<AccountLimitsCollectorKind>>,

    /// Whether the browser collector may run (it needs authenticated browser
    /// profiles on this device). Off by default.
    ///
    /// Key: `credentials.account-limits.browser-enabled`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_enabled: Option<ConfigFlag>,

    /// Whether the agent-screen collector may run: it starts the agents'
    /// own processes on this device (headless, behind the capture proxy in
    /// collection mode) to read their usage screens. Off by default
    /// (`specs/Account-Limits-Dashboard.md`, Open Question 10).
    ///
    /// Key: `credentials.account-limits.agent-screen-enabled`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_screen_enabled: Option<ConfigFlag>,

    /// The `[servers.<name>]` this device synchronizes with; empty is none.
    ///
    /// Key: `credentials.account-limits.sync-server`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_server: Option<String>,
}

/// The `[credentials.usage-refresh]` table (the browser usage refresh of
/// `ah credentials refresh-usage`), whose keys are aliases of
/// `[credentials.account-limits]` keys.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct UsageRefreshAliasConfig {
    /// Alias of `credentials.account-limits.refresh-enabled`.
    ///
    /// Key: `credentials.usage-refresh.enabled`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<ConfigFlag>,

    /// Alias of `credentials.account-limits.base-interval`, in seconds.
    ///
    /// Key: `credentials.usage-refresh.interval-seconds`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_seconds: Option<ConfigDurationValue>,
}

/// The shortest interval any of the three interval keys may name. A shorter
/// value is refused rather than clamped, so a typo (`30s` for `30m`) is
/// reported instead of polling a provider every few seconds.
pub const MIN_ACCEPTED_INTERVAL: Duration = Duration::from_secs(60);

/// The effective refresh scheduler settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountLimitsSettings {
    /// Unattended refresh is on.
    pub refresh_enabled: bool,
    /// The base interval.
    pub base_interval: Duration,
    /// The shortest interval.
    pub min_interval: Duration,
    /// The longest interval.
    pub max_interval: Duration,
    /// The collector classes this device may run.
    pub collectors: Vec<AccountLimitsCollectorKind>,
    /// The browser collector may run.
    pub browser_enabled: bool,
    /// The agent-screen collector may run.
    pub agent_screen_enabled: bool,
    /// The sync server, if any.
    pub sync_server: Option<String>,
}

impl Default for AccountLimitsSettings {
    /// The spec's defaults: off, 30m within 2m..4h, every collector class
    /// listed, the browser and the agent screens off, no sync.
    fn default() -> Self {
        Self {
            refresh_enabled: false,
            base_interval: Duration::from_secs(30 * 60),
            min_interval: Duration::from_secs(2 * 60),
            max_interval: Duration::from_secs(4 * 60 * 60),
            collectors: vec![
                AccountLimitsCollectorKind::ProviderApi,
                AccountLimitsCollectorKind::AgentScreen,
                AccountLimitsCollectorKind::BrowserPage,
            ],
            browser_enabled: false,
            agent_screen_enabled: false,
            sync_server: None,
        }
    }
}

impl AccountLimitsSettings {
    /// The effective settings of the two tables: each
    /// `[credentials.account-limits]` key, else its
    /// `[credentials.usage-refresh]` alias, else the default. Fails, naming
    /// the key and never echoing anything else, when an interval is not a
    /// duration, is shorter than [`MIN_ACCEPTED_INTERVAL`], or
    /// `min-interval > max-interval`.
    pub fn resolve(
        account_limits: Option<&AccountLimitsConfig>,
        usage_refresh: Option<&UsageRefreshAliasConfig>,
    ) -> Result<Self, String> {
        let defaults = Self::default();
        let table = account_limits.cloned().unwrap_or_default();
        let alias = usage_refresh.cloned().unwrap_or_default();
        let interval = |key: &str, value: Option<&ConfigDurationValue>, default: Duration| {
            let Some(value) = value else {
                return Ok(default);
            };
            let duration = value.duration().map_err(|error| format!("{key}: {error}"))?;
            if duration < MIN_ACCEPTED_INTERVAL {
                return Err(format!("{key}: an interval must be at least 1m"));
            }
            Ok(duration)
        };
        let (base_key, base_value) = match (&table.base_interval, &alias.interval_seconds) {
            (Some(value), _) => ("credentials.account-limits.base-interval", Some(value)),
            (None, Some(value)) => ("credentials.usage-refresh.interval-seconds", Some(value)),
            (None, None) => ("credentials.account-limits.base-interval", None),
        };
        let settings = Self {
            refresh_enabled: table
                .refresh_enabled
                .or(alias.enabled)
                .map_or(defaults.refresh_enabled, ConfigFlag::value),
            base_interval: interval(base_key, base_value, defaults.base_interval)?,
            min_interval: interval(
                "credentials.account-limits.min-interval",
                table.min_interval.as_ref(),
                defaults.min_interval,
            )?,
            max_interval: interval(
                "credentials.account-limits.max-interval",
                table.max_interval.as_ref(),
                defaults.max_interval,
            )?,
            collectors: table.collectors.unwrap_or(defaults.collectors),
            browser_enabled: table.browser_enabled.is_some_and(ConfigFlag::value),
            agent_screen_enabled: table
                .agent_screen_enabled
                .map_or(defaults.agent_screen_enabled, ConfigFlag::value),
            sync_server: table.sync_server.filter(|server| !server.trim().is_empty()),
        };
        if settings.min_interval > settings.max_interval {
            return Err(
                "credentials.account-limits.min-interval: must not exceed max-interval".to_string(),
            );
        }
        Ok(settings)
    }

    /// Whether this device may run the collector class `kind` unattended or
    /// on request: listed in `collectors`, and, for the browser and the agent
    /// screens, enabled by their own key.
    pub fn allows(&self, kind: AccountLimitsCollectorKind) -> bool {
        self.collectors.contains(&kind)
            && match kind {
                AccountLimitsCollectorKind::ProviderApi => true,
                AccountLimitsCollectorKind::AgentScreen => self.agent_screen_enabled,
                AccountLimitsCollectorKind::BrowserPage => self.browser_enabled,
            }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse<T: serde::de::DeserializeOwned>(toml_text: &str) -> T {
        toml::from_str(toml_text).expect("parse")
    }

    #[test]
    fn defaults_are_off_and_thirty_minutes() {
        let settings = AccountLimitsSettings::resolve(None, None).expect("defaults");
        assert_eq!(settings, AccountLimitsSettings::default());
        assert!(!settings.refresh_enabled);
        assert!(settings.allows(AccountLimitsCollectorKind::ProviderApi));
        assert!(!settings.allows(AccountLimitsCollectorKind::BrowserPage));
        assert!(!settings.allows(AccountLimitsCollectorKind::AgentScreen));
    }

    /// Milestone AL19: the agent-screen collector needs both its class in
    /// `collectors` and `agent-screen-enabled`.
    #[test]
    fn agent_screens_need_their_own_switch() {
        let on: AccountLimitsConfig = parse("agent-screen-enabled = \"true\"\n");
        let settings = AccountLimitsSettings::resolve(Some(&on), None).expect("valid");
        assert!(settings.agent_screen_enabled);
        assert!(settings.allows(AccountLimitsCollectorKind::AgentScreen));
        let not_listed: AccountLimitsConfig =
            parse("agent-screen-enabled = true\ncollectors = [\"provider_api\"]\n");
        let settings = AccountLimitsSettings::resolve(Some(&not_listed), None).expect("valid");
        assert!(!settings.allows(AccountLimitsCollectorKind::AgentScreen));
        let only: AccountLimitsConfig = parse("collectors = [\"agent_screen\"]\n");
        let settings = AccountLimitsSettings::resolve(Some(&only), None).expect("valid");
        assert!(
            !settings.allows(AccountLimitsCollectorKind::AgentScreen),
            "off by default"
        );
        assert!(!settings.allows(AccountLimitsCollectorKind::ProviderApi));
        assert!(toml::from_str::<AccountLimitsConfig>("agent-screen-enabled = \"yes\"\n").is_err());
    }

    #[test]
    fn strings_written_by_ah_config_are_accepted() {
        let table: AccountLimitsConfig = parse(
            r#"
refresh-enabled = "true"
base-interval = "10m"
min-interval = 120
max-interval = "2h"
browser-enabled = true
collectors = ["browser_page"]
sync-server = "  "
"#,
        );
        let settings = AccountLimitsSettings::resolve(Some(&table), None).expect("valid");
        assert!(settings.refresh_enabled);
        assert_eq!(settings.base_interval, Duration::from_secs(600));
        assert_eq!(settings.min_interval, Duration::from_secs(120));
        assert_eq!(settings.max_interval, Duration::from_secs(7200));
        assert!(settings.allows(AccountLimitsCollectorKind::BrowserPage));
        assert!(!settings.allows(AccountLimitsCollectorKind::ProviderApi));
        assert_eq!(settings.sync_server, None);
    }

    #[test]
    fn usage_refresh_keys_are_aliases_and_lose_to_the_new_keys() {
        let alias: UsageRefreshAliasConfig = parse("enabled = true\ninterval-seconds = 900\n");
        let settings = AccountLimitsSettings::resolve(None, Some(&alias)).expect("alias");
        assert!(settings.refresh_enabled);
        assert_eq!(settings.base_interval, Duration::from_secs(900));

        let table: AccountLimitsConfig =
            parse("refresh-enabled = false\nbase-interval = \"45m\"\n");
        let settings = AccountLimitsSettings::resolve(Some(&table), Some(&alias)).expect("both");
        assert!(!settings.refresh_enabled);
        assert_eq!(settings.base_interval, Duration::from_secs(45 * 60));
    }

    #[test]
    fn bad_intervals_are_refused_by_key() {
        let short: AccountLimitsConfig = parse("min-interval = \"30s\"\n");
        let error = AccountLimitsSettings::resolve(Some(&short), None).expect_err("too short");
        assert!(
            error.starts_with("credentials.account-limits.min-interval"),
            "{error}"
        );
        let malformed: AccountLimitsConfig = parse("base-interval = \"1h30m\"\n");
        assert!(AccountLimitsSettings::resolve(Some(&malformed), None).is_err());
        let inverted: AccountLimitsConfig = parse("min-interval = \"3h\"\nmax-interval = \"1h\"\n");
        assert!(AccountLimitsSettings::resolve(Some(&inverted), None).is_err());
        assert!(toml::from_str::<AccountLimitsConfig>("refresh-enabled = \"yes\"\n").is_err());
        assert!(toml::from_str::<AccountLimitsConfig>("unknown-key = 1\n").is_err());
    }
}
