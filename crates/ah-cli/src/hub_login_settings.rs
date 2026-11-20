// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hub's user-login settings (`specs/Hub-User-Login.md` HUL-AREQ4,
//! HUL-AREQ5), read when `ah server start` starts the REST server.
//!
//! Two keys under `[auth]` of the user configuration:
//!
//! - `device-credentials`: `"legacy"`, `"warn"` (the default) or
//!   `"enrolment-only"`: what a device credential may do outside enrolment.
//!   `ah server start --device-credentials` and the environment variable
//!   `AH_DEVICE_CREDENTIALS` override it.
//! - `user-refresh-lifetime`: how long a user login granted to a host can be
//!   renewed, as seconds or a number with `s`, `m`, `h` or `d` (`"90d"`).
//!   Unset (the default): until it is revoked.
//!
//! An invalid value refuses the start: a typo in `enrolment-only` must not
//! quietly leave the hub accepting device credentials everywhere.

use ah_rest_server::hub_login::{
    DEVICE_CREDENTIALS_ENV, DeviceCredentialsPolicy, HubLoginSettings, parse_lifetime,
};
use anyhow::{Context as _, Result, anyhow};
use serde_json::Value;

/// The settings `ah server start` runs with: `flag` (`--device-credentials`,
/// which also reads `AH_DEVICE_CREDENTIALS`), else that variable, else the
/// configuration.
///
/// Fails closed: a configuration that cannot be read refuses the start, since
/// it may set `auth.device-credentials = "enrolment-only"`. Only a host with
/// no configuration file at all ([`no_configuration_file`]) starts with the
/// defaults when loading fails.
pub fn configured_hub_login(flag: Option<DeviceCredentialsPolicy>) -> Result<HubLoginSettings> {
    let resolved = match crate::config::load_config(None, None, None) {
        Ok(config) => config.resolved_json,
        Err(error) => {
            let paths = config_core::paths::discover_paths(
                config_core::paths::discover_repo_root_from_cwd().as_deref(),
            );
            unreadable_configuration(error, &configuration_files(&paths))?
        }
    };
    let env = std::env::var(DEVICE_CREDENTIALS_ENV)
        .ok()
        .filter(|value| !value.trim().is_empty());
    hub_login_from(flag, env.as_deref(), &resolved)
}

/// The configuration files a host may have: system, user and, in a
/// repository, its two layers.
fn configuration_files(paths: &config_core::paths::Paths) -> Vec<std::path::PathBuf> {
    [
        Some(&paths.system),
        Some(&paths.user),
        paths.repo.as_ref(),
        paths.repo_user.as_ref(),
    ]
    .into_iter()
    .flatten()
    .cloned()
    .collect()
}

/// Whether none of `files` exists (an unreadable entry counts as existing:
/// what cannot be inspected may hold the setting).
fn no_configuration_file(files: &[std::path::PathBuf]) -> bool {
    files.iter().all(|file| matches!(file.try_exists(), Ok(false)))
}

/// What a start does when the configuration failed to load with `error`:
/// refuse, unless no configuration file exists at all (then the defaults
/// apply, as for an empty configuration).
fn unreadable_configuration(error: anyhow::Error, files: &[std::path::PathBuf]) -> Result<Value> {
    if no_configuration_file(files) {
        tracing::debug!(
            error = %format!("{error:#}"),
            "no configuration file exists; the hub-login settings are the defaults"
        );
        return Ok(Value::Null);
    }
    Err(error.context(
        "could not read the configuration that sets auth.device-credentials and \
         auth.user-refresh-lifetime; refusing to start the hub with settings it may not have",
    ))
}

/// [`configured_hub_login`] over explicit inputs.
pub fn hub_login_from(
    flag: Option<DeviceCredentialsPolicy>,
    env: Option<&str>,
    resolved: &Value,
) -> Result<HubLoginSettings> {
    let device_credentials = match (flag, env) {
        (Some(policy), _) => policy,
        (None, Some(value)) => value
            .parse()
            .map_err(|message: String| anyhow!(message))
            .with_context(|| format!("reading {DEVICE_CREDENTIALS_ENV}"))?,
        (None, None) => match resolved.pointer("/auth/device-credentials") {
            None | Some(Value::Null) => DeviceCredentialsPolicy::default(),
            Some(Value::String(value)) => {
                value.parse().map_err(|message: String| anyhow!(message))?
            }
            Some(other) => {
                return Err(anyhow!(
                    "auth.device-credentials must be a string (legacy, warn, enrolment-only); got {other}"
                ));
            }
        },
    };
    let user_refresh_lifetime = match resolved.pointer("/auth/user-refresh-lifetime") {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) => Some(
            parse_lifetime(value)
                .map_err(|message| anyhow!("auth.user-refresh-lifetime: {message}"))?,
        ),
        Some(Value::Number(secs)) => Some(
            secs.as_u64()
                .filter(|secs| *secs > 0)
                .map(std::time::Duration::from_secs)
                .ok_or_else(|| {
                    anyhow!("auth.user-refresh-lifetime must be a positive number of seconds")
                })?,
        ),
        Some(other) => {
            return Err(anyhow!(
                "auth.user-refresh-lifetime must be a lifetime such as \"90d\"; got {other}"
            ));
        }
    };
    Ok(HubLoginSettings {
        device_credentials,
        user_refresh_lifetime,
        ..HubLoginSettings::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::Duration;

    #[test]
    fn the_default_is_warn_without_expiry() {
        let settings = hub_login_from(None, None, &Value::Null).unwrap();
        assert_eq!(settings, HubLoginSettings::default());
        assert_eq!(settings.device_credentials, DeviceCredentialsPolicy::Warn);
        assert_eq!(settings.user_refresh_lifetime, None);
    }

    #[test]
    fn flag_beats_environment_beats_configuration() {
        let config =
            json!({"auth": {"device-credentials": "legacy", "user-refresh-lifetime": "30d"}});
        let from_config = hub_login_from(None, None, &config).unwrap();
        assert_eq!(
            from_config.device_credentials,
            DeviceCredentialsPolicy::Legacy
        );
        assert_eq!(
            from_config.user_refresh_lifetime,
            Some(Duration::from_secs(30 * 86_400))
        );
        assert_eq!(
            hub_login_from(None, Some("enrolment-only"), &config)
                .unwrap()
                .device_credentials,
            DeviceCredentialsPolicy::EnrolmentOnly
        );
        assert_eq!(
            hub_login_from(
                Some(DeviceCredentialsPolicy::Warn),
                Some("enrolment-only"),
                &config
            )
            .unwrap()
            .device_credentials,
            DeviceCredentialsPolicy::Warn
        );
    }

    /// A configuration that exists but cannot be loaded refuses the start
    /// (fail closed); with no configuration file at all, the defaults apply.
    #[test]
    fn an_unreadable_configuration_refuses_the_start_unless_none_exists() {
        let dir = tempfile::tempdir().unwrap();
        let missing = vec![dir.path().join("system.toml"), dir.path().join("user.toml")];
        assert_eq!(
            unreadable_configuration(anyhow!("parse error"), &missing).unwrap(),
            Value::Null
        );
        std::fs::write(&missing[1], "auth = [").unwrap();
        let refused = unreadable_configuration(anyhow!("parse error"), &missing)
            .expect_err("an existing configuration that failed to load refuses the start");
        assert!(
            format!("{refused:#}").contains("auth.device-credentials"),
            "{refused:#}"
        );
    }

    #[test]
    fn invalid_values_refuse_the_start() {
        assert!(hub_login_from(None, Some("enrollment-only"), &Value::Null).is_err());
        assert!(
            hub_login_from(
                None,
                None,
                &json!({"auth": {"device-credentials": "strict"}})
            )
            .is_err()
        );
        assert!(
            hub_login_from(None, None, &json!({"auth": {"device-credentials": true}})).is_err()
        );
        assert!(
            hub_login_from(None, None, &json!({"auth": {"user-refresh-lifetime": "0"}})).is_err()
        );
        assert_eq!(
            hub_login_from(
                None,
                None,
                &json!({"auth": {"user-refresh-lifetime": 3600}})
            )
            .unwrap()
            .user_refresh_lifetime,
            Some(Duration::from_secs(3600))
        );
    }
}
