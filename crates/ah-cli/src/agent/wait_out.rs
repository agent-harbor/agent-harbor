// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The rate/usage-limit wait-out threshold of a launch (`RAR-AREQ8`, milestone
//! `RAR5`): `wait-out-session-limit-up-to`, resolved in the standard precedence
//! (`specs/Configuration.md` § Mapping Rules):
//!
//! 1. `--wait-out-session-limit-up-to <DURATION>`;
//! 2. `AH_CREDENTIALS_WAIT_OUT_SESSION_LIMIT_UP_TO`;
//! 3. `[credentials.switching] wait-out-session-limit-up-to` from the merged
//!    configuration layers;
//! 4. the default, 15 minutes.
//!
//! The flag and the variable accept what the configuration key accepts: integer
//! minutes (`15`) or a duration of `h`/`m`/`s` groups (`"15m"`, `"1h30m"`,
//! `"90s"`, `"0m"`). The resolved value travels to the LLM API proxy in
//! `/prepare-session` (`rate_limit_wait_out`), where the automated credential
//! switcher applies it.

use std::time::Duration;

use ah_config_types::llm_policy::WaitOutThreshold;
use anyhow::{Context, Result};

/// The environment variable of `credentials.switching.wait-out-session-limit-up-to`.
/// It is mapped explicitly: the generic `AH_*` overlay cannot tell the nested
/// `credentials.switching` table apart from a dashed top-level key.
pub const WAIT_OUT_ENV: &str = "AH_CREDENTIALS_WAIT_OUT_SESSION_LIMIT_UP_TO";

/// The configuration key, as a path into the merged configuration document.
pub const WAIT_OUT_CONFIG_PATH: [&str; 3] =
    ["credentials", "switching", "wait-out-session-limit-up-to"];

/// The default threshold.
pub const DEFAULT_WAIT_OUT: Duration =
    llm_api_proxy::rate_limit_wait::DEFAULT_WAIT_OUT_SESSION_LIMIT_UP_TO;

/// Where the resolved threshold came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitOutSource {
    /// `--wait-out-session-limit-up-to`.
    Flag,
    /// `AH_CREDENTIALS_WAIT_OUT_SESSION_LIMIT_UP_TO`.
    Environment,
    /// `[credentials.switching] wait-out-session-limit-up-to`.
    Config,
    /// No layer set it.
    Default,
}

/// The resolved threshold and its origin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedWaitOut {
    /// $N$.
    pub threshold: Duration,
    /// Where it came from.
    pub source: WaitOutSource,
}

/// Resolve the threshold from the flag, the environment value and the merged
/// configuration value (each `None` when unset). A malformed flag or variable
/// is an error naming its origin; so is a configured value of the wrong shape.
pub fn resolve_wait_out_threshold(
    flag: Option<&str>,
    env: Option<&str>,
    config: Option<&serde_json::Value>,
) -> Result<ResolvedWaitOut> {
    if let Some(raw) = flag {
        let threshold = WaitOutThreshold::parse(raw)
            .map_err(|error| anyhow::anyhow!("--wait-out-session-limit-up-to: {error}"))?;
        return Ok(ResolvedWaitOut {
            threshold: threshold.duration(),
            source: WaitOutSource::Flag,
        });
    }
    if let Some(raw) = env.filter(|raw| !raw.trim().is_empty()) {
        let threshold = WaitOutThreshold::parse(raw)
            .map_err(|error| anyhow::anyhow!("{WAIT_OUT_ENV}: {error}"))?;
        return Ok(ResolvedWaitOut {
            threshold: threshold.duration(),
            source: WaitOutSource::Environment,
        });
    }
    if let Some(value) = config.filter(|value| !value.is_null()) {
        let threshold: WaitOutThreshold = serde_json::from_value(value.clone())
            .context("credentials.switching.wait-out-session-limit-up-to")?;
        return Ok(ResolvedWaitOut {
            threshold: threshold.duration(),
            source: WaitOutSource::Config,
        });
    }
    Ok(ResolvedWaitOut {
        threshold: DEFAULT_WAIT_OUT,
        source: WaitOutSource::Default,
    })
}

/// The configured value in a merged configuration document.
pub fn configured_wait_out(document: &serde_json::Value) -> Option<&serde_json::Value> {
    WAIT_OUT_CONFIG_PATH.iter().try_fold(document, |value, key| value.get(*key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn precedence_is_flag_then_environment_then_config_then_default() {
        let config = serde_json::json!({
            "credentials": { "switching": { "wait-out-session-limit-up-to": "20m" } }
        });
        let configured = configured_wait_out(&config);
        assert_eq!(
            resolve_wait_out_threshold(Some("5m"), Some("10"), configured).unwrap(),
            ResolvedWaitOut {
                threshold: Duration::from_secs(300),
                source: WaitOutSource::Flag
            }
        );
        assert_eq!(
            resolve_wait_out_threshold(None, Some("10"), configured).unwrap(),
            ResolvedWaitOut {
                threshold: Duration::from_secs(600),
                source: WaitOutSource::Environment
            }
        );
        assert_eq!(
            resolve_wait_out_threshold(None, None, configured).unwrap(),
            ResolvedWaitOut {
                threshold: Duration::from_secs(1200),
                source: WaitOutSource::Config
            }
        );
        // Integer minutes in TOML arrive as a JSON number.
        let minutes = serde_json::json!(45);
        assert_eq!(
            resolve_wait_out_threshold(None, None, Some(&minutes)).unwrap().threshold,
            Duration::from_secs(45 * 60)
        );
        assert_eq!(
            resolve_wait_out_threshold(None, None, None).unwrap(),
            ResolvedWaitOut {
                threshold: Duration::from_secs(15 * 60),
                source: WaitOutSource::Default
            }
        );
        // `0m` is a real value (always switch), not "unset".
        assert_eq!(
            resolve_wait_out_threshold(Some("0m"), None, configured).unwrap().threshold,
            Duration::ZERO
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn malformed_values_name_their_origin() {
        let flag = resolve_wait_out_threshold(Some("soon"), None, None).unwrap_err();
        assert!(
            flag.to_string().contains("--wait-out-session-limit-up-to"),
            "{flag}"
        );
        let env = resolve_wait_out_threshold(None, Some("5x"), None).unwrap_err();
        assert!(env.to_string().contains(WAIT_OUT_ENV), "{env}");
        let config = serde_json::json!(-3);
        assert!(resolve_wait_out_threshold(None, None, Some(&config)).is_err());
    }
}
