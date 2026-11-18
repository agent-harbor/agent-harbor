// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon's `[areq-ledger]` and Manager-conversation settings, read
//! through the standard precedence chain (`specs/Configuration.md`
//! § `[areq-ledger]` Section and § `[manager]` Section, conversation keys):
//! the `--config` file, the environment, then the repo-user, repo, user and
//! system files. The daemon serves every repository on the host, so it reads
//! the host's own layers ([`crate::config::load_host_config`]).
//!
//! A malformed or zero value is logged naming its layer and the default
//! applies; it never keeps the daemon from starting.

use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

use tracing::warn;

use crate::layered_setting::LayeredSetting;

const WORKSPACE_ROOT: LayeredSetting = LayeredSetting {
    env_var: "AH_AREQ_LEDGER_WORKSPACE_ROOT",
    env_key: "areq-ledger-workspace-root",
    env_label: "AREQ ledger workspace root",
    file_key: "areq-ledger.workspace-root",
    file_label: "[areq-ledger] workspace-root",
    expected: "an absolute path",
};

const STUCK_AFTER: LayeredSetting = LayeredSetting {
    env_var: "AH_AREQ_LEDGER_STUCK_AFTER",
    env_key: "areq-ledger-stuck-after",
    env_label: "AREQ ledger stuck delay",
    file_key: "areq-ledger.stuck-after",
    file_label: "[areq-ledger] stuck-after",
    expected: "a duration above zero such as 3d",
};

const REFRESH_INTERVAL: LayeredSetting = LayeredSetting {
    env_var: "AH_AREQ_LEDGER_REFRESH_INTERVAL",
    env_key: "areq-ledger-refresh-interval",
    env_label: "AREQ ledger refresh interval",
    file_key: "areq-ledger.refresh-interval",
    file_label: "[areq-ledger] refresh-interval",
    expected: "a duration above zero such as 5m",
};

const HIDE_SETTLED_AFTER: LayeredSetting = LayeredSetting {
    env_var: "AH_MANAGER_CONVERSATION_HIDE_SETTLED_AFTER",
    env_key: "manager-conversation-hide-settled-after",
    env_label: "Manager conversation hide delay",
    file_key: "manager.conversation-hide-settled-after",
    file_label: "[manager] conversation-hide-settled-after",
    expected: "a duration above zero such as 3d",
};

/// A duration above zero in the configuration syntax.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Positive(Duration);

impl FromStr for Positive {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match ah_config_types::duration::parse_config_duration(raw) {
            Ok(value) if value.is_zero() => Err("must be above zero".to_string()),
            Ok(value) => Ok(Self(value)),
            Err(error) => Err(format!("{raw:?} is not a duration: {error}")),
        }
    }
}

/// An absolute path.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Absolute(PathBuf);

impl FromStr for Absolute {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        let path = PathBuf::from(raw.trim());
        if path.is_absolute() {
            Ok(Self(path))
        } else {
            Err(format!("{raw:?} is not an absolute path"))
        }
    }
}

/// One setting's effective value, or `None` (logged) when it is unset or
/// invalid.
fn read<T>(setting: &LayeredSetting, provenance: &config_core::provenance::Provenance) -> Option<T>
where
    T: FromStr,
    T::Err: std::fmt::Display,
{
    match setting.effective::<T>(provenance) {
        Ok(found) => found.map(|(_, value)| value),
        Err(error) => {
            warn!(setting = setting.file_key, error = %format!("{error:#}"), "ignored; the default applies");
            None
        }
    }
}

/// The AREQ ledger's settings: the environment's, with what the
/// configuration layers set on top.
pub fn configured_areq_ledger() -> ah_rest_server::areq_ledger::AreqLedgerSettings {
    let mut settings = ah_rest_server::areq_ledger::AreqLedgerSettings::from_env();
    let config = match crate::config::load_host_config() {
        Ok(config) => config,
        Err(error) => {
            warn!(error = %format!("{error:#}"), "could not load configuration; [areq-ledger] uses the environment");
            return settings;
        }
    };
    if let Some(Absolute(root)) = read(&WORKSPACE_ROOT, &config.provenance) {
        settings.workspace_root = Some(root);
    }
    if let Some(Positive(value)) = read(&STUCK_AFTER, &config.provenance) {
        settings.stuck_after = value;
    }
    if let Some(Positive(value)) = read(&REFRESH_INTERVAL, &config.provenance) {
        settings.refresh_interval = value;
    }
    settings
}

/// The Manager conversation registry's settings, kept in `dir`.
pub fn configured_conversations(
    dir: PathBuf,
) -> ah_rest_server::manager_conversations::ConversationSettings {
    let mut settings =
        ah_rest_server::manager_conversations::ConversationSettings::from_env(Some(dir));
    match crate::config::load_host_config() {
        Ok(config) => {
            if let Some(Positive(value)) = read(&HIDE_SETTLED_AFTER, &config.provenance) {
                settings.hide_settled_after = value;
            }
        }
        Err(error) => {
            warn!(error = %format!("{error:#}"), "could not load configuration; conversations use the environment");
        }
    }
    settings
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_validated_as_their_keys_expect() {
        assert_eq!(
            "3d".parse::<Positive>().unwrap().0,
            Duration::from_secs(3 * 24 * 3600)
        );
        assert!("0s".parse::<Positive>().is_err());
        assert!("soon".parse::<Positive>().is_err());
        assert!("/home/u/ah".parse::<Absolute>().is_ok());
        assert!("ah".parse::<Absolute>().is_err());
    }
}
