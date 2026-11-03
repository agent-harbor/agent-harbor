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
//! sync-server = ""               # empty = no sync (milestone AL16); the hub (AL40)
//! hub-timeout = "3s"             # a display read's wait for the hub (AL40)
//! fallback-max-age = "24h"       # the oldest fleet copy the fallback shows (AL40)
//!
//! [credentials.account-limits.fallback-exercise]   # milestone AL23
//! device-class = "production"    # or "development"; never inferred
//! # ratio = 0.0                  # unset: 0.0 production, 0.2 development
//! max-per-day = 12
//! ```
//!
//! `ah config <key> <value>` writes every value as a TOML string, so the
//! flags accept `true`/`false` as booleans or as those strings
//! ([`ConfigFlag`]), and the intervals accept the configuration duration
//! syntax (`30m`, `2h`, a bare number of seconds) as a string or an integer
//! ([`ConfigDurationValue`]). [`AccountLimitsSettings::resolve`] turns the two
//! tables into the effective settings the scheduler re-reads on every tick.
//!
//! `fallback-exercise.device-class` and `fallback-exercise.ratio` are
//! **security-critical** (`crate::policy_floor`): a raised ratio means more
//! unattended provider traffic from the operator's accounts, so a
//! repository's `.agents/config.toml` must not raise it. The merged table
//! cannot tell which scope set a key, so [`resolve_fallback_exercise`] reads
//! the per-layer tables ([`FallbackExerciseLayer`]) through the policy floor,
//! and [`AccountLimitsSettings::with_fallback_exercise`] puts its answer into
//! the settings. [`AccountLimitsSettings::resolve`] alone reads the merged
//! table as one trusted layer, which is right only for a caller that reads a
//! trusted file (the user's own configuration).

use std::collections::BTreeSet;
use std::time::Duration;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::duration::parse_config_duration;
use crate::policy_floor::{
    ConfigScopeTier, Constraint, KeyRequest, ScopeRef, SecurityCriticalKey, SecurityValue,
    SessionPolicy, apply_policy_floor,
};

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

    /// `[credentials.account-limits.fallback-exercise]` (milestone AL23).
    ///
    /// Key: `credentials.account-limits.fallback-exercise`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_exercise: Option<FallbackExerciseConfig>,

    /// Whether a stale reading triggers a refresh through the account's
    /// quota-free active path, whether or not `refresh-enabled` is on
    /// (milestone AL25). On by default: it spends no model quota.
    ///
    /// Key: `credentials.account-limits.auto-refresh`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_refresh: Option<ConfigFlag>,

    /// How old an account's newest window must be before a stale reading
    /// triggers a refresh, and the least time between two tries of one
    /// collector for one account by that trigger (15m).
    ///
    /// Key: `credentials.account-limits.auto-refresh-after`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_refresh_after: Option<ConfigDurationValue>,

    /// `[credentials.account-limits.probe]`: the setup-token probe (milestone
    /// AL25), the one active path that spends model quota.
    ///
    /// Key: `credentials.account-limits.probe`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe: Option<ProbeConfig>,

    /// How long a display read (the daemon's relay, the CLI, the TUI) waits
    /// for the hub before it serves the local copy (3s; milestone AL40).
    /// Chooses no destination, so any configuration scope may set it.
    ///
    /// Key: `credentials.account-limits.hub-timeout`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hub_timeout: Option<ConfigDurationValue>,

    /// The oldest fleet copy the local fallback shows; older, it shows this
    /// device's own rows only (24h; milestone AL40). Any scope.
    ///
    /// Key: `credentials.account-limits.fallback-max-age`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_max_age: Option<ConfigDurationValue>,
}

/// A device's class for the fallback exercise: the only thing that makes a
/// device a development machine (`specs/Account-Limits-Dashboard.md`
/// § Collector health, "Fallback exercise"). Never inferred from the build
/// profile, a source checkout or the environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "lowercase")]
pub enum DeviceClass {
    /// An operator's working device: no exercise unless `ratio` says so.
    #[default]
    Production,
    /// A device where early warning of a broken fallback is wanted.
    Development,
}

impl DeviceClass {
    /// The configuration spelling (`production`, `development`), which is
    /// also the policy floor's ladder rung.
    pub fn as_str(self) -> &'static str {
        match self {
            DeviceClass::Production => "production",
            DeviceClass::Development => "development",
        }
    }

    /// The class of a configuration spelling.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "production" => Some(DeviceClass::Production),
            "development" => Some(DeviceClass::Development),
            _ => None,
        }
    }

    /// The exercise ratio this class implies when `ratio` is unset.
    pub fn default_ratio(self) -> f64 {
        match self {
            DeviceClass::Production => PRODUCTION_EXERCISE_RATIO,
            DeviceClass::Development => DEVELOPMENT_EXERCISE_RATIO,
        }
    }
}

/// The default exercise ratio of a production device.
pub const PRODUCTION_EXERCISE_RATIO: f64 = 0.0;
/// The default exercise ratio of a development device.
pub const DEVELOPMENT_EXERCISE_RATIO: f64 = 0.2;
/// The default `max-per-day`.
pub const DEFAULT_EXERCISES_PER_DAY: u32 = 12;

/// A number as TOML writes it, or as the string `ah config` writes.
///
/// `PartialEq` compares the bits of a float, so a value equals itself (a TOML
/// `nan` included) and `Eq` holds.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(untagged)]
pub enum ConfigNumberValue {
    /// A TOML integer or float.
    Number(f64),
    /// A decimal number as text (`"0.2"`).
    Text(String),
}

impl PartialEq for ConfigNumberValue {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (ConfigNumberValue::Number(a), ConfigNumberValue::Number(b)) => {
                a.to_bits() == b.to_bits()
            }
            (ConfigNumberValue::Text(a), ConfigNumberValue::Text(b)) => a == b,
            _ => false,
        }
    }
}

impl Eq for ConfigNumberValue {}

impl ConfigNumberValue {
    /// The number, or `None` when it is not a finite decimal number.
    pub fn number(&self) -> Option<f64> {
        let value = match self {
            ConfigNumberValue::Number(value) => *value,
            ConfigNumberValue::Text(text) => text.trim().parse().ok()?,
        };
        value.is_finite().then_some(value)
    }

    /// The value as the policy floor carries it: its text.
    fn floor_value(&self) -> SecurityValue {
        match self {
            ConfigNumberValue::Number(value) => SecurityValue::text(value.to_string()),
            ConfigNumberValue::Text(text) => SecurityValue::text(text.trim()),
        }
    }
}

/// The `[credentials.account-limits.fallback-exercise]` table of one layer
/// (milestone AL23): with a configured probability, a successful scheduled
/// refresh also runs one lower-ranked fallback collector for the same
/// account and compares the two readings.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct FallbackExerciseConfig {
    /// This device's class, `production` (the default) or `development`.
    /// Security-critical: an untrusted scope may only set `production`.
    ///
    /// Key: `credentials.account-limits.fallback-exercise.device-class`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_class: Option<DeviceClass>,

    /// The probability, in `[0, 1]`, that a successful scheduled refresh also
    /// exercises one fallback. Unset: 0 on a production device, 0.2 on a
    /// development device. A value outside `[0, 1]` is a configuration error
    /// and resolves to 0. Security-critical: honoured only from trusted
    /// scopes.
    ///
    /// Key: `credentials.account-limits.fallback-exercise.ratio`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ratio: Option<ConfigNumberValue>,

    /// At most this many exercise runs per device per day (12).
    ///
    /// Key: `credentials.account-limits.fallback-exercise.max-per-day`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_per_day: Option<ConfigNumberValue>,
}

/// The effective fallback exercise settings.
#[derive(Debug, Clone, PartialEq)]
pub struct FallbackExerciseSettings {
    /// The device's class after the policy floor.
    pub device_class: DeviceClass,
    /// The resolved probability, in `[0, 1]`.
    pub ratio: f64,
    /// At most this many exercise runs per device per rolling day.
    pub max_per_day: u32,
    /// What the resolution corrected or ignored, by key and scope, never a
    /// value: an out-of-range ratio, an untrusted scope's ignored ratio, a
    /// clamped device class. The scheduler logs them.
    pub problems: Vec<String>,
}

impl Default for FallbackExerciseSettings {
    /// A production device: ratio 0, 12 a day.
    fn default() -> Self {
        Self {
            device_class: DeviceClass::Production,
            ratio: PRODUCTION_EXERCISE_RATIO,
            max_per_day: DEFAULT_EXERCISES_PER_DAY,
            problems: Vec::new(),
        }
    }
}

/// One configuration layer's `[credentials.account-limits.fallback-exercise]`
/// table and the scope it came from, lowest precedence first in a slice (as
/// `config_core::Resolved::layers` lists them).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FallbackExerciseLayer {
    /// The layer's scope, with the trust tier it was loaded at.
    pub scope: ScopeRef,
    /// What the layer set.
    pub section: FallbackExerciseConfig,
}

/// The table's path in a configuration document.
const FALLBACK_EXERCISE_POINTER: &str = "/credentials/account-limits/fallback-exercise";

/// The dotted name of the table, for pins and diagnostics.
const FALLBACK_EXERCISE_KEY: &str = "credentials.account-limits.fallback-exercise";

impl FallbackExerciseLayer {
    /// The table of a whole layer document (one `config_core::ResolvedLayer`'s
    /// `json`), or `None` when the layer has no such table. A malformed table
    /// is an error, not an absence: a layer that tried to set a key must not
    /// silently fall back to a lower one.
    pub fn from_layer_document(
        scope: ScopeRef,
        document: &serde_json::Value,
    ) -> Result<Option<Self>, serde_json::Error> {
        let Some(section) = document.pointer(FALLBACK_EXERCISE_POINTER) else {
            return Ok(None);
        };
        if section.is_null() {
            return Ok(None);
        }
        let section = FallbackExerciseConfig::deserialize(section)?;
        Ok(Some(Self { scope, section }))
    }
}

/// Resolve the fallback exercise keys from their per-layer values (lowest
/// precedence first) through [`apply_policy_floor`], honouring the
/// administrator's pins (`enforced`, the dotted keys
/// `config_core::Provenance::enforced` lists; a pinned key binds the value
/// of the lowest layer naming it).
///
/// * `device-class` is a ladder (`development` weaker than `production`): an
///   untrusted scope's `development` is clamped to the trusted scopes' value,
///   `production` when none set one, and reported.
/// * `ratio` is honoured only from trusted scopes: an untrusted scope's value
///   is ignored and reported. Unset, the class's default applies (0 on a
///   production device, 0.2 on a development one). A value that is not a
///   number in `[0, 1]` is a configuration error, reported, and resolves to 0
///   rather than to the class default: an operator who wrote a ratio did not
///   ask for the default.
/// * `max-per-day` is an ordinary key: the highest-precedence layer that sets
///   it wins; a value that is not a whole number is reported and the default
///   (12) applies.
pub fn resolve_fallback_exercise(
    layers: &[FallbackExerciseLayer],
    enforced: &BTreeSet<String>,
) -> FallbackExerciseSettings {
    let class_key = SecurityCriticalKey::AccountLimitsFallbackExerciseDeviceClass;
    let ratio_key = SecurityCriticalKey::AccountLimitsFallbackExerciseRatio;
    let request = |key: SecurityCriticalKey| {
        let mut history: Vec<(ScopeRef, SecurityValue)> = layers
            .iter()
            .filter_map(|layer| {
                let value = if key == class_key {
                    layer.section.device_class.map(|class| SecurityValue::text(class.as_str()))
                } else {
                    layer.section.ratio.as_ref().map(ConfigNumberValue::floor_value)
                }?;
                Some((layer.scope.clone(), value))
            })
            .collect();
        if enforced.contains(key.dotted()) || enforced.contains(FALLBACK_EXERCISE_KEY) {
            history.truncate(1);
        }
        KeyRequest { key, history }
    };
    // The grant floor of both keys is `LatticeOnly`: no third-party grant is
    // involved in the operator's own limit collection.
    let floor = apply_policy_floor(
        &[request(class_key), request(ratio_key)],
        SessionPolicy::UNRESTRICTED,
    );
    let mut problems = Vec::new();
    for key in [class_key, ratio_key] {
        let Some(row) = floor.row(key) else { continue };
        match &row.constraint {
            Constraint::Honoured => {}
            Constraint::ClampedToScopeFloor { by_scope, .. } => problems.push(format!(
                "{}: the {by_scope} scope may not relax it; clamped",
                key.dotted()
            )),
            Constraint::UntrustedValueIgnored { by_scope, .. } => problems.push(format!(
                "{}: the {by_scope} scope may not set it; ignored",
                key.dotted()
            )),
            _ => problems.push(format!("{}: refused by the policy floor", key.dotted())),
        }
    }
    let effective = |key: SecurityCriticalKey| floor.row(key).and_then(|row| row.effective.clone());
    // A refused or mis-shaped class reads as the safe `production`.
    let device_class = match effective(class_key) {
        Some(SecurityValue::Text(text)) => DeviceClass::parse(&text).unwrap_or_default(),
        _ => DeviceClass::Production,
    };
    let ratio = match effective(ratio_key) {
        None => device_class.default_ratio(),
        Some(value) => {
            let ratio = match value {
                SecurityValue::Text(text) => ConfigNumberValue::Text(text).number(),
                _ => None,
            };
            match ratio.filter(|ratio| (0.0..=1.0).contains(ratio)) {
                Some(ratio) => ratio,
                None => {
                    problems.push(format!(
                        "{}: must be a number from 0 to 1; resolved to 0",
                        ratio_key.dotted()
                    ));
                    0.0
                }
            }
        }
    };
    let max_per_day =
        match layers.iter().rev().find_map(|layer| layer.section.max_per_day.as_ref()) {
            None => DEFAULT_EXERCISES_PER_DAY,
            Some(value) => match value.number().filter(|count| {
                *count >= 0.0 && count.fract() == 0.0 && *count <= f64::from(u32::MAX)
            }) {
                // A whole number in `u32`'s range, checked above: the cast is exact.
                Some(count) => count as u32,
                None => {
                    problems.push(format!(
                        "{FALLBACK_EXERCISE_KEY}.max-per-day: must be a whole number; the default \
                     applies"
                    ));
                    DEFAULT_EXERCISES_PER_DAY
                }
            },
        };
    FallbackExerciseSettings {
        device_class,
        ratio,
        max_per_day,
        problems,
    }
}

/// The `[credentials.account-limits.probe]` table of one layer (milestone
/// AL25; `specs/Account-Limits-Dashboard.md` § "Staleness-triggered refresh
/// and the setup-token probe"). A Claude account that holds only a setup
/// token has no quota-free usage source, so its one active path is a probe:
/// one minimal inference request whose limit headers are recorded. It
/// spends model quota, so every key bounds it, and none can be raised by a
/// repository's `.agents/config.toml` ([`resolve_probe`]).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ProbeConfig {
    /// Whether the daemon may probe a stale setup-token account unattended.
    /// Unset: `false` on a production device, `true` on a development one
    /// (`fallback-exercise.device-class`). An explicit refresh may probe
    /// either way. Security-critical: a repository may only turn it off.
    ///
    /// Key: `credentials.account-limits.probe.enabled`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<ConfigFlag>,

    /// The least time between two probes of one account, explicit refreshes
    /// included. Unset: 1h production, 15m development. Security-critical
    /// (trusted scopes only): a shorter interval spends more quota.
    ///
    /// Key: `credentials.account-limits.probe.min-interval`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_interval: Option<ConfigDurationValue>,

    /// How old the account's newest window must be (or none at all) before an
    /// unattended probe runs. Unset: 6h production, 1h development.
    /// Security-critical (trusted scopes only).
    ///
    /// Key: `credentials.account-limits.probe.stale-after`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_after: Option<ConfigDurationValue>,

    /// At most this many unattended probes per device per rolling day.
    /// Unset: 4 production, 48 development. Security-critical (trusted
    /// scopes only).
    ///
    /// Key: `credentials.account-limits.probe.max-per-day`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_per_day: Option<ConfigNumberValue>,

    /// Accounts never probed, not even on an explicit refresh: `claude:<name>`
    /// or the bare registry name. Security-critical: a repository may only
    /// add entries.
    ///
    /// Key: `credentials.account-limits.probe.exclude-accounts`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude_accounts: Option<Vec<String>>,
}

/// The default `probe.min-interval` of a production device.
pub const PRODUCTION_PROBE_MIN_INTERVAL: Duration = Duration::from_secs(60 * 60);
/// The default `probe.min-interval` of a development device.
pub const DEVELOPMENT_PROBE_MIN_INTERVAL: Duration = Duration::from_secs(15 * 60);
/// The default `probe.stale-after` of a production device.
pub const PRODUCTION_PROBE_STALE_AFTER: Duration = Duration::from_secs(6 * 60 * 60);
/// The default `probe.stale-after` of a development device.
pub const DEVELOPMENT_PROBE_STALE_AFTER: Duration = Duration::from_secs(60 * 60);
/// The default `probe.max-per-day` of a production device.
pub const PRODUCTION_PROBES_PER_DAY: u32 = 4;
/// The default `probe.max-per-day` of a development device.
pub const DEVELOPMENT_PROBES_PER_DAY: u32 = 48;
/// The default `auto-refresh-after`: the smallest freshness budget
/// (`specs/Account-Limits-Dashboard.md` § Staleness and presumed resets), so
/// that the trigger fires on what a surface shows as "(stale)".
pub const DEFAULT_AUTO_REFRESH_AFTER: Duration = Duration::from_secs(15 * 60);

/// `key`'s duration (`hub-timeout`, `fallback-max-age`; milestone AL40):
/// `default` when unset; at least a second (the syntax counts whole seconds,
/// and zero would never wait for the hub or never show the fleet copy), and
/// at most `max` when there is one. Fails naming the key, never the value.
fn hub_view_duration(
    key: &str,
    value: Option<&ConfigDurationValue>,
    default: Duration,
    max: Option<Duration>,
) -> Result<Duration, String> {
    let Some(value) = value else {
        return Ok(default);
    };
    let duration = value.duration().map_err(|error| format!("{key}: {error}"))?;
    if duration.is_zero() {
        return Err(format!("{key}: must be at least 1s"));
    }
    if let Some(max) = max.filter(|max| duration > *max) {
        return Err(format!("{key}: must be at most {}s", max.as_secs()));
    }
    Ok(duration)
}

/// `hub-timeout` when unset (milestone AL40).
pub const DEFAULT_HUB_TIMEOUT: Duration = Duration::from_secs(3);

/// The longest `hub-timeout` accepted: a display read that waits longer
/// is a hang, not a timeout (milestone AL40).
pub const MAX_HUB_TIMEOUT: Duration = Duration::from_secs(60);

/// `fallback-max-age` when unset (milestone AL40).
pub const DEFAULT_FALLBACK_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// The effective setup-token probe settings (milestone AL25).
#[derive(Debug, Clone, PartialEq)]
pub struct ProbeSettings {
    /// Unattended probes may run.
    pub enabled: bool,
    /// The least time between two probes of one account.
    pub min_interval: Duration,
    /// The newest window's age from which an unattended probe may run.
    pub stale_after: Duration,
    /// Unattended probes per device per rolling day.
    pub max_per_day: u32,
    /// Accounts never probed (`claude:<name>` or bare names).
    pub exclude_accounts: Vec<String>,
    /// What the resolution corrected or ignored, by key and scope, never a
    /// value. The scheduler logs them.
    pub problems: Vec<String>,
}

impl ProbeSettings {
    /// The defaults of a device of `class`.
    pub fn for_class(class: DeviceClass) -> Self {
        let development = class == DeviceClass::Development;
        Self {
            enabled: development,
            min_interval: if development {
                DEVELOPMENT_PROBE_MIN_INTERVAL
            } else {
                PRODUCTION_PROBE_MIN_INTERVAL
            },
            stale_after: if development {
                DEVELOPMENT_PROBE_STALE_AFTER
            } else {
                PRODUCTION_PROBE_STALE_AFTER
            },
            max_per_day: if development {
                DEVELOPMENT_PROBES_PER_DAY
            } else {
                PRODUCTION_PROBES_PER_DAY
            },
            exclude_accounts: Vec::new(),
            problems: Vec::new(),
        }
    }

    /// Whether the account `account_id` (`<agent>:<name>`) is excluded from
    /// every probe: listed by its id or, for a Claude account, by its bare
    /// name (the probe serves Claude accounts only).
    pub fn excludes(&self, account_id: &str) -> bool {
        let bare = account_id.strip_prefix("claude:");
        self.exclude_accounts.iter().map(|entry| entry.trim()).any(|entry| {
            !entry.is_empty() && (entry == account_id || bare.is_some_and(|name| entry == name))
        })
    }
}

impl Default for ProbeSettings {
    /// A production device's probe: unattended probes off.
    fn default() -> Self {
        Self::for_class(DeviceClass::Production)
    }
}

/// One configuration layer's `[credentials.account-limits.probe]` table and
/// the scope it came from, lowest precedence first in a slice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeLayer {
    /// The layer's scope, with the trust tier it was loaded at.
    pub scope: ScopeRef,
    /// What the layer set.
    pub section: ProbeConfig,
}

/// The probe table's path in a configuration document.
const PROBE_POINTER: &str = "/credentials/account-limits/probe";

/// The dotted name of the probe table, for pins and diagnostics.
const PROBE_KEY: &str = "credentials.account-limits.probe";

impl ProbeLayer {
    /// The table of a whole layer document, or `None` when the layer has
    /// none. A malformed table is an error, not an absence (as
    /// [`FallbackExerciseLayer::from_layer_document`]).
    pub fn from_layer_document(
        scope: ScopeRef,
        document: &serde_json::Value,
    ) -> Result<Option<Self>, serde_json::Error> {
        let Some(section) = document.pointer(PROBE_POINTER) else {
            return Ok(None);
        };
        if section.is_null() {
            return Ok(None);
        }
        let section = ProbeConfig::deserialize(section)?;
        Ok(Some(Self { scope, section }))
    }
}

/// A duration as the policy floor carries it: its text.
fn duration_floor_value(value: &ConfigDurationValue) -> SecurityValue {
    match value {
        ConfigDurationValue::Seconds(seconds) => SecurityValue::text(seconds.to_string()),
        ConfigDurationValue::Text(text) => SecurityValue::text(text.trim()),
    }
}

/// Resolve the probe keys from their per-layer values (lowest precedence
/// first) through [`apply_policy_floor`], with the administrator's pins
/// (`enforced`), for a device of class `device_class` (the floored
/// `fallback-exercise.device-class`, which sets every unset key's default).
///
/// * `enabled` is `BoolSafe(false)`: an untrusted scope may turn probes off;
///   its `true` is reported and ignored (the trusted value, else the class
///   default, stands).
/// * `min-interval`, `stale-after` and `max-per-day` are honoured only from
///   trusted scopes: a shorter interval, a lower threshold or a higher count
///   all spend more quota. A value that does not parse (a duration under a
///   minute, a count that is not a whole number) is reported and the class
///   default applies.
/// * `exclude-accounts` grows tighter: an untrusted scope may only add.
pub fn resolve_probe(
    layers: &[ProbeLayer],
    enforced: &BTreeSet<String>,
    device_class: DeviceClass,
) -> ProbeSettings {
    use SecurityCriticalKey as K;
    let keys = [
        K::AccountLimitsProbeEnabled,
        K::AccountLimitsProbeMinInterval,
        K::AccountLimitsProbeStaleAfter,
        K::AccountLimitsProbeMaxPerDay,
        K::AccountLimitsProbeExcludeAccounts,
    ];
    let value_of = |key: K, section: &ProbeConfig| -> Option<SecurityValue> {
        match key {
            K::AccountLimitsProbeEnabled => {
                section.enabled.map(|flag| SecurityValue::Bool(flag.value()))
            }
            K::AccountLimitsProbeMinInterval => {
                section.min_interval.as_ref().map(duration_floor_value)
            }
            K::AccountLimitsProbeStaleAfter => {
                section.stale_after.as_ref().map(duration_floor_value)
            }
            K::AccountLimitsProbeMaxPerDay => {
                section.max_per_day.as_ref().map(ConfigNumberValue::floor_value)
            }
            K::AccountLimitsProbeExcludeAccounts => section
                .exclude_accounts
                .as_ref()
                .map(|accounts| SecurityValue::list(accounts.iter().map(|a| a.trim()))),
            _ => None,
        }
    };
    let request = |key: K| {
        let mut history: Vec<(ScopeRef, SecurityValue)> = layers
            .iter()
            .filter_map(|layer| Some((layer.scope.clone(), value_of(key, &layer.section)?)))
            .collect();
        if enforced.contains(key.dotted()) || enforced.contains(PROBE_KEY) {
            history.truncate(1);
        }
        KeyRequest { key, history }
    };
    let requests: Vec<KeyRequest> = keys.iter().map(|key| request(*key)).collect();
    // No third-party grant is involved in the operator's own limit
    // collection: the lattice is the whole rule.
    let floor = apply_policy_floor(&requests, SessionPolicy::UNRESTRICTED);
    let defaults = ProbeSettings::for_class(device_class);
    let mut problems = Vec::new();
    let trusted_set = |key: K| {
        layers.iter().any(|layer| {
            layer.scope.tier != ConfigScopeTier::Untrusted
                && value_of(key, &layer.section).is_some()
        })
    };
    let effective = |key: K| floor.row(key).and_then(|row| row.effective.clone());

    // `enabled`: an untrusted `true` clamped to the safe `false` with no
    // trusted value means "ignored", so the class default stands rather than
    // the clamp (a development device stays on; a production one off).
    let enabled_overridden = note_floor(&floor, K::AccountLimitsProbeEnabled, &mut problems);
    let enabled = match effective(K::AccountLimitsProbeEnabled) {
        Some(SecurityValue::Bool(_))
            if enabled_overridden && !trusted_set(K::AccountLimitsProbeEnabled) =>
        {
            defaults.enabled
        }
        Some(SecurityValue::Bool(value)) => value,
        Some(_) => false,
        None => defaults.enabled,
    };

    let duration = |key: K, default: Duration, problems: &mut Vec<String>| -> Duration {
        note_floor(&floor, key, problems);
        let Some(value) = effective(key) else {
            return default;
        };
        let parsed = match value {
            SecurityValue::Text(text) => ConfigDurationValue::Text(text).duration().ok(),
            _ => None,
        };
        match parsed.filter(|duration| *duration >= MIN_ACCEPTED_INTERVAL) {
            Some(duration) => duration,
            None => {
                problems.push(format!(
                    "{}: must be a duration of at least 1m; the default applies",
                    key.dotted()
                ));
                default
            }
        }
    };
    let min_interval = duration(
        K::AccountLimitsProbeMinInterval,
        defaults.min_interval,
        &mut problems,
    );
    let stale_after = duration(
        K::AccountLimitsProbeStaleAfter,
        defaults.stale_after,
        &mut problems,
    );

    note_floor(&floor, K::AccountLimitsProbeMaxPerDay, &mut problems);
    let max_per_day = match effective(K::AccountLimitsProbeMaxPerDay) {
        None => defaults.max_per_day,
        Some(value) => {
            let count = match value {
                SecurityValue::Text(text) => ConfigNumberValue::Text(text).number(),
                _ => None,
            };
            match count.filter(|count| {
                *count >= 0.0 && count.fract() == 0.0 && *count <= f64::from(u32::MAX)
            }) {
                // A whole number in `u32`'s range, checked above: exact.
                Some(count) => count as u32,
                None => {
                    problems.push(format!(
                        "{PROBE_KEY}.max-per-day: must be a whole number; the default applies"
                    ));
                    defaults.max_per_day
                }
            }
        }
    };

    note_floor(&floor, K::AccountLimitsProbeExcludeAccounts, &mut problems);
    let exclude_accounts = match effective(K::AccountLimitsProbeExcludeAccounts) {
        Some(SecurityValue::List(accounts)) => {
            accounts.into_iter().filter(|account| !account.trim().is_empty()).collect()
        }
        _ => Vec::new(),
    };

    ProbeSettings {
        enabled,
        min_interval,
        stale_after,
        max_per_day,
        exclude_accounts,
        problems,
    }
}

/// Record in `problems` what the policy floor did to `key`'s winning value,
/// by key and scope only; whether it took a value other than the winner's.
fn note_floor(
    floor: &crate::policy_floor::PolicyFloorReport,
    key: SecurityCriticalKey,
    problems: &mut Vec<String>,
) -> bool {
    let Some(row) = floor.row(key) else {
        return false;
    };
    match &row.constraint {
        Constraint::Honoured => false,
        Constraint::ClampedToScopeFloor { by_scope, .. } => {
            problems.push(format!(
                "{}: the {by_scope} scope may not relax it; clamped",
                key.dotted()
            ));
            true
        }
        Constraint::UntrustedValueIgnored { by_scope, .. } => {
            problems.push(format!(
                "{}: the {by_scope} scope may not set it; ignored",
                key.dotted()
            ));
            true
        }
        _ => {
            problems.push(format!("{}: refused by the policy floor", key.dotted()));
            true
        }
    }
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
#[derive(Debug, Clone, PartialEq)]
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
    /// The fallback exercise (milestone AL23).
    pub fallback_exercise: FallbackExerciseSettings,
    /// A stale reading triggers a quota-free refresh (milestone AL25).
    pub auto_refresh: bool,
    /// The age from which a stale reading triggers it, and the least time
    /// between two of its tries of one collector for one account.
    pub auto_refresh_after: Duration,
    /// The setup-token probe (milestone AL25).
    pub probe: ProbeSettings,
    /// How long a display read waits for the hub (milestone AL40).
    pub hub_timeout: Duration,
    /// The oldest fleet copy the local fallback shows (milestone AL40).
    pub fallback_max_age: Duration,
}

impl Default for AccountLimitsSettings {
    /// The spec's defaults: off, 30m within 2m..4h, every collector class
    /// listed, the browser and the agent screens off, no sync; the
    /// staleness trigger on after 15m, the probe as on a production device.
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
            fallback_exercise: FallbackExerciseSettings::default(),
            auto_refresh: true,
            auto_refresh_after: DEFAULT_AUTO_REFRESH_AFTER,
            probe: ProbeSettings::default(),
            hub_timeout: DEFAULT_HUB_TIMEOUT,
            fallback_max_age: DEFAULT_FALLBACK_MAX_AGE,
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
        // The merged table read as one trusted layer; a caller that has the
        // layers replaces both (`with_fallback_exercise`, `with_probe`).
        let fallback_exercise = resolve_fallback_exercise(
            &table
                .fallback_exercise
                .clone()
                .map(|section| FallbackExerciseLayer {
                    scope: ScopeRef::new("merged", ConfigScopeTier::Configured),
                    section,
                })
                .into_iter()
                .collect::<Vec<_>>(),
            &BTreeSet::new(),
        );
        let probe = resolve_probe(
            &table
                .probe
                .clone()
                .map(|section| ProbeLayer {
                    scope: ScopeRef::new("merged", ConfigScopeTier::Configured),
                    section,
                })
                .into_iter()
                .collect::<Vec<_>>(),
            &BTreeSet::new(),
            fallback_exercise.device_class,
        );
        let settings = Self {
            auto_refresh: table.auto_refresh.map_or(defaults.auto_refresh, ConfigFlag::value),
            auto_refresh_after: interval(
                "credentials.account-limits.auto-refresh-after",
                table.auto_refresh_after.as_ref(),
                defaults.auto_refresh_after,
            )?,
            probe,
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
            sync_server: table.sync_server.clone().filter(|server| !server.trim().is_empty()),
            fallback_exercise,
            hub_timeout: hub_view_duration(
                "credentials.account-limits.hub-timeout",
                table.hub_timeout.as_ref(),
                defaults.hub_timeout,
                Some(MAX_HUB_TIMEOUT),
            )?,
            fallback_max_age: hub_view_duration(
                "credentials.account-limits.fallback-max-age",
                table.fallback_max_age.as_ref(),
                defaults.fallback_max_age,
                None,
            )?,
        };
        if settings.min_interval > settings.max_interval {
            return Err(
                "credentials.account-limits.min-interval: must not exceed max-interval".to_string(),
            );
        }
        Ok(settings)
    }

    /// These settings with the fallback exercise resolved from the per-layer
    /// tables through the policy floor ([`resolve_fallback_exercise`]), as
    /// the device daemon reads them.
    #[must_use]
    pub fn with_fallback_exercise(mut self, fallback_exercise: FallbackExerciseSettings) -> Self {
        self.fallback_exercise = fallback_exercise;
        self
    }

    /// These settings with the probe resolved from the per-layer tables
    /// through the policy floor ([`resolve_probe`]), as the device daemon
    /// reads them. Call it after [`Self::with_fallback_exercise`] with that
    /// answer's device class.
    #[must_use]
    pub fn with_probe(mut self, probe: ProbeSettings) -> Self {
        self.probe = probe;
        self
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

    /// Milestone AL40: the hub view's two durations, their defaults and their
    /// bounds; an error names the key and never the value.
    #[test]
    fn the_hub_view_durations_default_and_are_bounded() {
        let defaults = AccountLimitsSettings::resolve(None, None).expect("defaults");
        assert_eq!(defaults.hub_timeout, Duration::from_secs(3));
        assert_eq!(defaults.fallback_max_age, Duration::from_secs(24 * 3600));
        let set: AccountLimitsConfig = parse("hub-timeout = \"5s\"\nfallback-max-age = 1\n");
        let settings = AccountLimitsSettings::resolve(Some(&set), None).expect("valid");
        assert_eq!(settings.hub_timeout, Duration::from_secs(5));
        assert_eq!(settings.fallback_max_age, Duration::from_secs(1));
        for (text, key) in [
            ("hub-timeout = \"0s\"\n", "hub-timeout"),
            ("hub-timeout = \"2m\"\n", "hub-timeout"),
            ("hub-timeout = \"soon-xyzzy\"\n", "hub-timeout"),
            ("fallback-max-age = 0\n", "fallback-max-age"),
        ] {
            let table: AccountLimitsConfig = parse(text);
            let error = AccountLimitsSettings::resolve(Some(&table), None).expect_err(text);
            assert!(error.contains(key), "{error}");
            assert!(!error.contains("xyzzy"), "{error}");
        }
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

    /// A layer of `scope` (trusted `user`, untrusted `repo`) holding the
    /// `[credentials.account-limits.fallback-exercise]` table `toml_text`,
    /// read through the layer reader from a whole document.
    fn exercise_layer(scope: &str, toml_text: &str) -> FallbackExerciseLayer {
        let tier = match scope {
            "repo" => ConfigScopeTier::Untrusted,
            _ => ConfigScopeTier::Configured,
        };
        let table: toml::Table = toml::from_str(toml_text).expect("toml");
        let document = serde_json::json!({
            "credentials": {"account-limits": {"fallback-exercise": table}}
        });
        FallbackExerciseLayer::from_layer_document(ScopeRef::new(scope, tier), &document)
            .expect("a valid table")
            .expect("present")
    }

    fn exercise(layers: &[FallbackExerciseLayer]) -> FallbackExerciseSettings {
        resolve_fallback_exercise(layers, &BTreeSet::new())
    }

    /// Milestone AL23 (spec § Collector health, "Fallback exercise"): the
    /// ratio follows the explicit device class, an explicit ratio overrides
    /// it, a ratio outside `[0, 1]` is an error that resolves to 0, and a
    /// repository scope can raise neither key.
    #[test]
    fn test_fallback_exercise_ratio_resolves_from_the_device_class() {
        // Unset keys: a production device, ratio 0, 12 a day.
        let unset = exercise(&[]);
        assert_eq!(unset, FallbackExerciseSettings::default());
        assert_eq!(unset.device_class, DeviceClass::Production);
        assert_eq!(unset.ratio, 0.0);
        assert_eq!(unset.max_per_day, 12);
        let defaults = AccountLimitsSettings::resolve(None, None).expect("defaults");
        assert_eq!(defaults.fallback_exercise.ratio, 0.0);

        // The development class: 0.2.
        let development = exercise(&[exercise_layer("user", "device-class = \"development\"")]);
        assert_eq!(development.device_class, DeviceClass::Development);
        assert_eq!(development.ratio, 0.2);
        assert!(
            development.problems.is_empty(),
            "{:?}",
            development.problems
        );

        // An explicit ratio overrides the class, as a number or as the string
        // `ah config` writes; `max-per-day` is read the same way.
        let explicit = exercise(&[exercise_layer(
            "user",
            "device-class = \"development\"\nratio = \"0.5\"\nmax-per-day = \"3\"",
        )]);
        assert_eq!(explicit.ratio, 0.5);
        assert_eq!(explicit.max_per_day, 3);
        let production_raised = exercise(&[exercise_layer("user", "ratio = 1")]);
        assert_eq!(production_raised.device_class, DeviceClass::Production);
        assert_eq!(production_raised.ratio, 1.0);
        let lowered = exercise(&[exercise_layer(
            "user",
            "device-class = \"development\"\nratio = 0.0",
        )]);
        assert_eq!(lowered.ratio, 0.0);

        // Outside [0, 1], or not a number: an error, resolved to 0 (not to
        // the class default), and reported by key, never by value.
        for bad in [
            "ratio = 1.5",
            "ratio = -0.1",
            "ratio = \"often\"",
            "ratio = \"inf\"",
        ] {
            let resolved = exercise(&[exercise_layer(
                "user",
                &format!("device-class = \"development\"\n{bad}"),
            )]);
            assert_eq!(resolved.ratio, 0.0, "{bad}");
            assert_eq!(resolved.problems.len(), 1, "{bad}: {:?}", resolved.problems);
            assert!(
                resolved.problems[0]
                    .starts_with("credentials.account-limits.fallback-exercise.ratio:"),
                "{:?}",
                resolved.problems
            );
            assert!(
                !resolved.problems[0].contains("1.5"),
                "{:?}",
                resolved.problems
            );
        }

        // A repository's ratio is ignored and reported, with or without a
        // trusted one.
        let repo_ratio = exercise(&[exercise_layer("repo", "ratio = 1")]);
        assert_eq!(repo_ratio.ratio, 0.0);
        assert!(
            repo_ratio
                .problems
                .iter()
                .any(|problem| problem.contains("ratio: the repo scope may not set it")),
            "{:?}",
            repo_ratio.problems
        );
        let over_user = exercise(&[
            exercise_layer("user", "ratio = 0.1"),
            exercise_layer("repo", "ratio = 0.9"),
        ]);
        assert_eq!(over_user.ratio, 0.1);
        assert_eq!(over_user.problems.len(), 1, "{:?}", over_user.problems);

        // A repository's `development` is clamped to the trusted scopes'
        // class: `production` when the user said so, and when nobody did.
        for user in [Some("device-class = \"production\""), None] {
            let mut layers: Vec<FallbackExerciseLayer> =
                user.map(|text| exercise_layer("user", text)).into_iter().collect();
            layers.push(exercise_layer("repo", "device-class = \"development\""));
            let clamped = exercise(&layers);
            assert_eq!(clamped.device_class, DeviceClass::Production, "{user:?}");
            assert_eq!(clamped.ratio, 0.0, "{user:?}");
            assert!(
                clamped
                    .problems
                    .iter()
                    .any(|problem| problem.contains("device-class: the repo scope may not relax")),
                "{:?}",
                clamped.problems
            );
        }
        // Positive controls: a repository may make a development device
        // production, and repeating the user's own class changes nothing.
        let narrowed = exercise(&[
            exercise_layer("user", "device-class = \"development\""),
            exercise_layer("repo", "device-class = \"production\""),
        ]);
        assert_eq!(narrowed.device_class, DeviceClass::Production);
        assert_eq!(narrowed.ratio, 0.0);
        assert!(narrowed.problems.is_empty(), "{:?}", narrowed.problems);
        let repeated = exercise(&[
            exercise_layer("user", "device-class = \"development\""),
            exercise_layer("repo", "device-class = \"development\""),
        ]);
        assert_eq!(repeated.ratio, 0.2);

        // The resolved settings carry the floor's answer.
        let settings = AccountLimitsSettings::default().with_fallback_exercise(development);
        assert_eq!(settings.fallback_exercise.ratio, 0.2);
        // The merged table alone is read as one trusted layer.
        let merged: AccountLimitsConfig =
            parse("[fallback-exercise]\ndevice-class = \"development\"\n");
        let settings = AccountLimitsSettings::resolve(Some(&merged), None).expect("valid");
        assert_eq!(settings.fallback_exercise.ratio, 0.2);
        // An unknown key or class is a schema error of the table.
        assert!(toml::from_str::<AccountLimitsConfig>("[fallback-exercise]\nratoi = 1\n").is_err());
        assert!(
            toml::from_str::<AccountLimitsConfig>(
                "[fallback-exercise]\ndevice-class = \"laptop\"\n"
            )
            .is_err()
        );
    }

    /// A layer of `scope` (trusted `user`, untrusted `repo`) holding the
    /// `[credentials.account-limits.probe]` table `toml_text`.
    fn probe_layer(scope: &str, toml_text: &str) -> ProbeLayer {
        let tier = match scope {
            "repo" => ConfigScopeTier::Untrusted,
            _ => ConfigScopeTier::Configured,
        };
        let table: toml::Table = toml::from_str(toml_text).expect("toml");
        let document = serde_json::json!({
            "credentials": {"account-limits": {"probe": table}}
        });
        ProbeLayer::from_layer_document(ScopeRef::new(scope, tier), &document)
            .expect("a valid table")
            .expect("present")
    }

    fn probe(layers: &[ProbeLayer], class: DeviceClass) -> ProbeSettings {
        resolve_probe(layers, &BTreeSet::new(), class)
    }

    /// Milestone AL25 (spec § "Staleness-triggered refresh and the
    /// setup-token probe"): the probe's bounds default by device class
    /// (production minimal and off, development on and hourly), an explicit
    /// trusted value overrides each, and a repository scope can raise no
    /// spending: it cannot turn probes on, shorten the interval, lower the
    /// threshold, raise the daily bound or drop an exclusion, though it may
    /// turn probes off and add an exclusion.
    #[test]
    fn test_probe_settings_resolve_from_the_device_class_and_the_floor() {
        let hour = Duration::from_secs(3600);
        // Unset: a production device. The staleness trigger is on.
        let defaults = AccountLimitsSettings::resolve(None, None).expect("defaults");
        assert!(defaults.auto_refresh);
        assert_eq!(defaults.auto_refresh_after, Duration::from_secs(15 * 60));
        assert_eq!(
            defaults.probe,
            ProbeSettings::for_class(DeviceClass::Production)
        );
        let production = probe(&[], DeviceClass::Production);
        assert!(!production.enabled, "off unattended in production");
        assert_eq!(production.min_interval, hour);
        assert_eq!(production.stale_after, 6 * hour);
        assert_eq!(production.max_per_day, 4);
        assert!(production.exclude_accounts.is_empty());
        // A development device: on, every 15 minutes at most, after an hour.
        let development = probe(&[], DeviceClass::Development);
        assert!(development.enabled);
        assert_eq!(development.min_interval, Duration::from_secs(15 * 60));
        assert_eq!(development.stale_after, hour);
        assert_eq!(development.max_per_day, 48);
        // The merged table's device class drives the probe's defaults.
        let merged: AccountLimitsConfig =
            parse("[fallback-exercise]\ndevice-class = \"development\"\n");
        let settings = AccountLimitsSettings::resolve(Some(&merged), None).expect("valid");
        assert!(settings.probe.enabled);

        // Trusted overrides, as numbers or the strings `ah config` writes.
        let user = probe(
            &[probe_layer(
                "user",
                "enabled = \"true\"\nmin-interval = \"30m\"\nstale-after = 7200\n\
                 max-per-day = \"10\"\nexclude-accounts = [\"claude:ci\", \"solo\"]",
            )],
            DeviceClass::Production,
        );
        assert!(user.enabled);
        assert_eq!(user.min_interval, Duration::from_secs(30 * 60));
        assert_eq!(user.stale_after, 2 * hour);
        assert_eq!(user.max_per_day, 10);
        assert!(user.problems.is_empty(), "{:?}", user.problems);
        assert!(user.excludes("claude:ci"));
        assert!(
            user.excludes("claude:solo"),
            "a bare name names the Claude account"
        );
        assert!(!user.excludes("codex:solo"));
        assert!(!user.excludes("claude:work-a"));

        // A repository raises nothing: every spending key is ignored and
        // reported by key, never by value.
        let raised = probe(
            &[probe_layer(
                "repo",
                "enabled = true\nmin-interval = \"1m\"\nstale-after = \"1m\"\nmax-per-day = 1000",
            )],
            DeviceClass::Production,
        );
        assert_eq!(raised.enabled, production.enabled);
        assert_eq!(raised.min_interval, production.min_interval);
        assert_eq!(raised.stale_after, production.stale_after);
        assert_eq!(raised.max_per_day, production.max_per_day);
        assert_eq!(raised.problems.len(), 4, "{:?}", raised.problems);
        for problem in &raised.problems {
            assert!(
                problem.starts_with("credentials.account-limits.probe."),
                "{problem}"
            );
            assert!(problem.contains("repo"), "{problem}");
            assert!(!problem.contains("1000"), "{problem}");
        }
        // Over the user's own values, too.
        let over_user = probe(
            &[
                probe_layer("user", "enabled = true\nmax-per-day = 6"),
                probe_layer("repo", "max-per-day = 600\nmin-interval = \"2m\""),
            ],
            DeviceClass::Production,
        );
        assert!(over_user.enabled);
        assert_eq!(over_user.max_per_day, 6);
        assert_eq!(over_user.min_interval, hour);
        // A repository's `true` on a development device leaves the class
        // default (on), and is still reported.
        let restated = probe(
            &[probe_layer("repo", "enabled = true")],
            DeviceClass::Development,
        );
        assert!(restated.enabled);
        assert_eq!(restated.problems.len(), 1, "{:?}", restated.problems);

        // Positive controls: a repository may turn probes off and add an
        // exclusion, but not drop the user's.
        let off = probe(
            &[
                probe_layer("user", "enabled = true"),
                probe_layer("repo", "enabled = false"),
            ],
            DeviceClass::Development,
        );
        assert!(!off.enabled);
        assert!(off.problems.is_empty(), "{:?}", off.problems);
        let added = probe(
            &[
                probe_layer("user", "exclude-accounts = [\"claude:ci\"]"),
                probe_layer(
                    "repo",
                    "exclude-accounts = [\"claude:ci\", \"claude:shared\"]",
                ),
            ],
            DeviceClass::Development,
        );
        assert!(added.excludes("claude:ci") && added.excludes("claude:shared"));
        let dropped = probe(
            &[
                probe_layer("user", "exclude-accounts = [\"claude:ci\"]"),
                probe_layer("repo", "exclude-accounts = []"),
            ],
            DeviceClass::Development,
        );
        assert!(dropped.excludes("claude:ci"), "{:?}", dropped.problems);

        // Malformed values: reported, the class default applies.
        let malformed = probe(
            &[probe_layer(
                "user",
                "min-interval = \"30s\"\nstale-after = \"soon\"\nmax-per-day = 2.5",
            )],
            DeviceClass::Development,
        );
        assert_eq!(malformed.min_interval, development.min_interval);
        assert_eq!(malformed.stale_after, development.stale_after);
        assert_eq!(malformed.max_per_day, development.max_per_day);
        assert_eq!(malformed.problems.len(), 3, "{:?}", malformed.problems);

        // The staleness trigger's own keys are ordinary and checked.
        let trigger: AccountLimitsConfig =
            parse("auto-refresh = \"false\"\nauto-refresh-after = \"1h\"\n");
        let settings = AccountLimitsSettings::resolve(Some(&trigger), None).expect("valid");
        assert!(!settings.auto_refresh);
        assert_eq!(settings.auto_refresh_after, hour);
        let short: AccountLimitsConfig = parse("auto-refresh-after = \"30s\"\n");
        let error = AccountLimitsSettings::resolve(Some(&short), None).expect_err("too short");
        assert!(
            error.starts_with("credentials.account-limits.auto-refresh-after"),
            "{error}"
        );
        assert!(toml::from_str::<AccountLimitsConfig>("[probe]\nenable = true\n").is_err());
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
