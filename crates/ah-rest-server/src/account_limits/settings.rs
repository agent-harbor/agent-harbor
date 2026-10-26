// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Where the refresh scheduler reads `[credentials.account-limits]`
//! (`specs/Account-Limits-Dashboard.md` § Refresh scheduler; milestone AL10).
//!
//! The scheduler calls [`SettingsSource::load`] at the start of every tick,
//! so `ah config credentials.account-limits.refresh-enabled true` takes
//! effect on the next tick without a restart. The daemon's source resolves
//! the whole configuration (`ah-cli`'s `load_config`) and hands the resolved
//! JSON to [`settings_from_resolved_json`]; [`ConfigFileSettings`] reads one
//! configuration file through the same `config-core` layer reader and schema
//! the full resolution uses.

use std::path::PathBuf;

use ah_config_types::account_limits::{
    AccountLimitsConfig, AccountLimitsSettings, UsageRefreshAliasConfig,
};

/// A source of the effective scheduler settings, read on every tick.
pub trait SettingsSource: Send + Sync {
    /// The current settings, or why they cannot be read. The error names a
    /// key or a file, never a configuration value.
    fn load(&self) -> Result<AccountLimitsSettings, String>;
}

impl<F> SettingsSource for F
where
    F: Fn() -> Result<AccountLimitsSettings, String> + Send + Sync,
{
    fn load(&self) -> Result<AccountLimitsSettings, String> {
        self()
    }
}

/// The settings of a resolved configuration: `credentials.account-limits`,
/// with `credentials.usage-refresh` read as aliases
/// ([`AccountLimitsSettings::resolve`]).
pub fn settings_from_resolved_json(
    resolved: &serde_json::Value,
) -> Result<AccountLimitsSettings, String> {
    let account_limits = resolved
        .pointer("/credentials/account-limits")
        .map(|table| serde_json::from_value::<AccountLimitsConfig>(table.clone()))
        .transpose()
        .map_err(|_| "credentials.account-limits: not a valid table".to_string())?;
    let usage_refresh = resolved
        .pointer("/credentials/usage-refresh")
        .map(|table| serde_json::from_value::<UsageRefreshAliasConfig>(table.clone()))
        .transpose()
        .map_err(|_| "credentials.usage-refresh: not a valid table".to_string())?;
    AccountLimitsSettings::resolve(account_limits.as_ref(), usage_refresh.as_ref())
}

/// The settings of a resolved configuration whose layers are known: as
/// [`settings_from_resolved_json`], with the fallback exercise's
/// security-critical keys resolved from the per-layer tables through the
/// policy floor (`ah_config_types::account_limits::resolve_fallback_exercise`;
/// milestone AL23), so that a repository's `.agents/config.toml` cannot
/// raise the exercise ratio. `layers` are lowest precedence first, each
/// with its loaded trust tier; `enforced` is the pinned dotted keys.
pub fn settings_from_resolved_layers(
    resolved: &serde_json::Value,
    layers: &[ah_config_types::account_limits::FallbackExerciseLayer],
    enforced: &std::collections::BTreeSet<String>,
) -> Result<AccountLimitsSettings, String> {
    Ok(
        settings_from_resolved_json(resolved)?.with_fallback_exercise(
            ah_config_types::account_limits::resolve_fallback_exercise(layers, enforced),
        ),
    )
}

/// The settings of one configuration file, read through `config-core`'s layer
/// reader (the TOML parser and the configuration schema of a full
/// resolution). A missing file is the defaults.
#[derive(Debug, Clone)]
pub struct ConfigFileSettings {
    path: PathBuf,
}

impl ConfigFileSettings {
    /// The settings of the configuration file at `path`.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }
}

impl SettingsSource for ConfigFileSettings {
    fn load(&self) -> Result<AccountLimitsSettings, String> {
        if !self.path.exists() {
            return Ok(AccountLimitsSettings::default());
        }
        let layer = config_core::loader::read_layer(&self.path, config_core::Scope::User)
            .map_err(|_| format!("{}: not a valid configuration file", self.path.display()))?;
        settings_from_resolved_json(&layer.json)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    #[serial_test::parallel(env)]
    fn resolved_json_reads_both_tables() {
        let resolved = serde_json::json!({
            "credentials": {
                "usage-refresh": {"enabled": true, "interval-seconds": 1200},
                "account-limits": {"min-interval": "5m"},
            }
        });
        let settings = settings_from_resolved_json(&resolved).expect("valid");
        assert!(settings.refresh_enabled);
        assert_eq!(settings.base_interval, Duration::from_secs(1200));
        assert_eq!(settings.min_interval, Duration::from_secs(300));
        assert_eq!(
            settings_from_resolved_json(&serde_json::json!({})).expect("empty"),
            AccountLimitsSettings::default()
        );
        let bad = serde_json::json!({"credentials": {"account-limits": {"refresh-enabled": 3}}});
        assert!(settings_from_resolved_json(&bad).is_err());
    }

    /// Milestone AL23: with the layers known, a repository's exercise keys go
    /// through the policy floor, although the merged document holds them.
    #[test]
    #[serial_test::parallel(env)]
    fn resolved_layers_put_the_exercise_keys_through_the_floor() {
        use ah_config_types::account_limits::{DeviceClass, FallbackExerciseLayer};
        use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef};
        let repo_document = serde_json::json!({
            "credentials": {"account-limits": {"fallback-exercise": {
                "device-class": "development", "ratio": 1.0
            }}}
        });
        let layers = vec![
            FallbackExerciseLayer::from_layer_document(
                ScopeRef::new("repo", ConfigScopeTier::Untrusted),
                &repo_document,
            )
            .expect("valid")
            .expect("present"),
        ];
        // The merged document alone would read the repository's values.
        let merged = settings_from_resolved_json(&repo_document).expect("valid");
        assert_eq!(merged.fallback_exercise.ratio, 1.0);
        let floored = settings_from_resolved_layers(&repo_document, &layers, &Default::default())
            .expect("valid");
        assert_eq!(
            floored.fallback_exercise.device_class,
            DeviceClass::Production
        );
        assert_eq!(floored.fallback_exercise.ratio, 0.0);
        assert_eq!(floored.fallback_exercise.problems.len(), 2);
    }
}
