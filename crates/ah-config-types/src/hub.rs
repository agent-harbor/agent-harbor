// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `[hub]` configuration section: how a device's daemon rides out its
//! hub's planned stops (`specs/Configuration.md` § "`[hub]` Section";
//! `specs/Durable-Execution-State-and-HA.md` § 10, FHA-AREQ5; plan FHA-M5).
//!
//! ```toml
//! [hub]
//! cutover-buffer = "30m"   # how long a hub stop may last without losing data
//! ```
//!
//! `cutover-buffer` is the longest stop of the hub that a cutover or an
//! upgrade may take, and so how long the daemon keeps retrying what the hub
//! refuses while it comes back: the recording uploader retries `401`, `403`
//! and `404` for this long before a session's upload stops (the hub answers
//! them for a while after a cutover that has not yet brought over the API key
//! or the session row). A deployment sets it from its rehearsal's measured
//! stop-to-healthy time, with a margin.

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// The default `cutover-buffer`: 30 minutes.
pub const DEFAULT_CUTOVER_BUFFER: Duration = Duration::from_secs(30 * 60);

/// The shortest `cutover-buffer` accepted: one minute.
pub const MIN_CUTOVER_BUFFER: Duration = Duration::from_secs(60);

/// The longest `cutover-buffer` accepted: 24 hours.
pub const MAX_CUTOVER_BUFFER: Duration = Duration::from_secs(24 * 60 * 60);

/// The `[hub]` configuration section.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct HubConfig {
    /// How long a hub stop may last without losing data, as a number with a
    /// unit: `90s`, `30m`, `2h`. Default `30m`; 1 minute to 24 hours.
    pub cutover_buffer: Option<String>,
}

impl HubConfig {
    /// The section from the resolved configuration (absent: the defaults).
    ///
    /// # Errors
    ///
    /// A malformed section or `cutover-buffer`.
    pub fn from_resolved(resolved: &serde_json::Value) -> Result<Self, String> {
        let config: Self = match resolved.get("hub") {
            None | Some(serde_json::Value::Null) => return Ok(Self::default()),
            Some(section) => serde_json::from_value(section.clone())
                .map_err(|e| format!("invalid [hub] section: {e}"))?,
        };
        config.cutover_buffer()?;
        Ok(config)
    }

    /// `cutover-buffer`, or its default.
    ///
    /// # Errors
    ///
    /// Not a number with `s`, `m` or `h`, or outside 1 minute to 24 hours.
    pub fn cutover_buffer(&self) -> Result<Duration, String> {
        let Some(text) = self.cutover_buffer.as_deref() else {
            return Ok(DEFAULT_CUTOVER_BUFFER);
        };
        let duration = parse_duration(text).ok_or_else(|| {
            format!(
                "invalid [hub] cutover-buffer `{text}`: write a number with s, m or h, e.g. \"30m\""
            )
        })?;
        if !(MIN_CUTOVER_BUFFER..=MAX_CUTOVER_BUFFER).contains(&duration) {
            return Err(format!(
                "invalid [hub] cutover-buffer `{text}`: it must be between 1 minute and 24 hours"
            ));
        }
        Ok(duration)
    }
}

/// `90s`, `30m`, `2h` (an integer and one unit).
fn parse_duration(text: &str) -> Option<Duration> {
    let text = text.trim();
    let (number, unit) = text.split_at(text.len().checked_sub(1)?);
    let number: u64 = number.trim().parse().ok()?;
    let seconds = match unit {
        "s" => number,
        "m" => number.checked_mul(60)?,
        "h" => number.checked_mul(3600)?,
        _ => return None,
    };
    Some(Duration::from_secs(seconds))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_is_thirty_minutes() {
        assert_eq!(
            HubConfig::from_resolved(&serde_json::json!({}))
                .unwrap()
                .cutover_buffer()
                .unwrap(),
            DEFAULT_CUTOVER_BUFFER
        );
    }

    #[test]
    fn units_parse_and_bounds_are_enforced() {
        let at = |value: &str| {
            HubConfig::from_resolved(&serde_json::json!({ "hub": { "cutover-buffer": value } }))
        };
        assert_eq!(
            at("90s").unwrap().cutover_buffer().unwrap(),
            Duration::from_secs(90)
        );
        assert_eq!(
            at("45m").unwrap().cutover_buffer().unwrap(),
            Duration::from_secs(45 * 60)
        );
        assert_eq!(
            at("2h").unwrap().cutover_buffer().unwrap(),
            Duration::from_secs(7200)
        );
        assert!(at("30").is_err(), "a unit is required");
        assert!(at("30x").is_err());
        assert!(at("10s").is_err(), "under a minute");
        assert!(at("25h").is_err(), "over a day");
        assert!(HubConfig::from_resolved(&serde_json::json!({ "hub": { "other": 1 } })).is_err());
    }
}
