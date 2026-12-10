// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `[notifications]` — the agent notification channel's settings
//! (`specs/Configuration.md` § "`[notifications]` Section").
//!
//! ```toml
//! [notifications]
//! slow-threshold = "1h"
//! monitor-rearm-min-interval = "5m"
//! monitor-rearm-max = 200
//!
//! [notifications.slow-threshold-per-command]
//! review = "2h"
//! ```
//!
//! The re-arm keys are typed as a string or a whole number, as `[upgrades]`
//! types its policies as strings: a layer that fails schema validation is
//! dropped whole, so a stricter type would let one malformed duration silently
//! discard every other key of its file. The values are checked where they are
//! read. `slow-threshold` and its per-command table are resolved by
//! `ah_notification_routing::resolve_slow_threshold`. The two re-arm keys'
//! values are parsed by [`MonitorRearmMinInterval`] and [`MonitorRearmMax`],
//! and `ah agent start` resolves them through the configuration provenance,
//! so that a malformed value is reported against the layer that set it and
//! refuses the launch rather than silently restoring the default
//! (`specs/Configuration.md` § "`[notifications]` Section").

pub use ah_domain_types::monitor_bootstrap::{
    DEFAULT_MONITOR_REARM_MAX, DEFAULT_MONITOR_REARM_MIN_INTERVAL, MonitorRearmBounds,
};
use serde::{Deserialize, Serialize};
use std::str::FromStr;
use std::time::Duration;

use crate::duration::parse_config_duration;

/// A value written as a string or as a bare TOML integer: a duration (a bare
/// number is seconds) or a count.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum StringOrInteger {
    /// A whole number.
    Integer(u64),
    /// Text, checked where it is read.
    Text(String),
}

impl StringOrInteger {
    /// The value as text: a number in decimal.
    pub fn as_text(&self) -> String {
        match self {
            Self::Integer(value) => value.to_string(),
            Self::Text(value) => value.clone(),
        }
    }
}

/// `[notifications]` section.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct NotificationsConfig {
    /// The soft threshold after which a running command reports itself as
    /// `session.slow`: a duration applying to every command. Left untyped in
    /// the schema, as it was before this section had one: its resolver
    /// (`ah_notification_routing::resolve_slow_threshold`) reports a bad
    /// value against the layer that set it, without dropping that layer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slow_threshold: Option<serde_json::Value>,

    /// Per command name, overriding `slow-threshold`; untyped for the same
    /// reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slow_threshold_per_command: Option<serde_json::Value>,

    /// The LLM API proxy never re-arms one session's monitor twice within this
    /// duration (default 5 minutes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monitor_rearm_min_interval: Option<StringOrInteger>,

    /// The most re-arms of one session's monitor (default 200).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monitor_rearm_max: Option<StringOrInteger>,

    /// How long a message to a session idle at its prompt waits for a turn
    /// to start before the recorder types it (default 10 seconds; ANC-AREQ7,
    /// "Every channel has an idle backstop").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_backstop: Option<StringOrInteger>,
}

/// The configuration schema of the root `notifications` key.
///
/// The key is shared: the `[notifications]` table is this section, and a
/// boolean or string at the same key is the OS-notification toggle that
/// `ah task --notifications <yes|no>` writes to its flag layer and a file may
/// set (`specs/CLI/task.md`). The schema is the section's own object schema,
/// so a misspelled key in the table is still reported by name, with the
/// scalar types admitted beside `object`: JSON Schema applies the object
/// keywords to objects only. A refused layer is dropped whole, so typing the
/// key as a table alone would make a file that sets the toggle lose every
/// other key it sets.
pub fn notifications_key_schema(
    generator: &mut schemars::r#gen::SchemaGenerator,
) -> schemars::schema::Schema {
    use schemars::JsonSchema as _;
    use schemars::schema::{InstanceType, Schema, SingleOrVec};
    let mut object = NotificationsConfig::json_schema(generator).into_object();
    object.instance_type = Some(SingleOrVec::Vec(vec![
        InstanceType::Object,
        InstanceType::Boolean,
        InstanceType::String,
    ]));
    Schema::Object(object)
}

/// The dotted key of `monitor-rearm-min-interval`.
pub const MONITOR_REARM_MIN_INTERVAL_KEY: &str = "notifications.monitor-rearm-min-interval";

/// The dotted key of `monitor-rearm-max`.
pub const MONITOR_REARM_MAX_KEY: &str = "notifications.monitor-rearm-max";

/// The dotted key of `idle-backstop`.
pub const IDLE_BACKSTOP_KEY: &str = "notifications.idle-backstop";

/// `idle-backstop`'s default (`specs/Configuration.md` § "`[notifications]`
/// Section").
pub const DEFAULT_IDLE_BACKSTOP: Duration = Duration::from_secs(10);

impl NotificationsConfig {
    /// The `[notifications]` section of a resolved configuration document;
    /// the default section when it has none.
    ///
    /// A scalar at the same key is `ah task --notifications <yes|no>`'s
    /// OS-notification toggle (`specs/CLI/task.md`), not this table, and
    /// leaves the section at its defaults ([`notifications_key_schema`]).
    pub fn from_resolved(resolved: &serde_json::Value) -> Result<Self, String> {
        match resolved.get("notifications") {
            None
            | Some(serde_json::Value::Null)
            | Some(serde_json::Value::Bool(_))
            | Some(serde_json::Value::String(_)) => Ok(Self::default()),
            Some(section) => serde_json::from_value(section.clone())
                .map_err(|e| format!("invalid [notifications] section: {e}")),
        }
    }
}

/// A `monitor-rearm-min-interval` value: a duration in the configuration
/// syntax (a bare number is seconds). `0` is honoured: it leaves only the
/// other bounds (`specs/Configuration.md` § "`[notifications]` Section").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonitorRearmMinInterval(pub Duration);

impl FromStr for MonitorRearmMinInterval {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        parse_config_duration(raw)
            .map(Self)
            .map_err(|error| format!("{raw:?} is not a duration: {error}"))
    }
}

/// An `idle-backstop` value: a duration in the configuration syntax (a bare
/// number is seconds). `0` is honoured: no grace, the backstop types as soon
/// as the session is idle at its prompt and its gate is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdleBackstop(pub Duration);

impl FromStr for IdleBackstop {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        parse_config_duration(raw)
            .map(Self)
            .map_err(|error| format!("{raw:?} is not a duration: {error}"))
    }
}

/// A `monitor-rearm-max` value: a whole number of re-arms, from `0` (re-arm
/// off for the session) to `u32::MAX`, written as a TOML integer or a string
/// of digits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonitorRearmMax(pub u32);

impl FromStr for MonitorRearmMax {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        raw.trim().parse::<u32>().map(Self).map_err(|_| {
            format!(
                "{raw:?} is not a count of re-arms: a whole number from 0 to {}",
                u32::MAX
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_idle_backstop_parses_both_spellings_and_zero() {
        assert_eq!(
            "10s".parse::<IdleBackstop>(),
            Ok(IdleBackstop(Duration::from_secs(10)))
        );
        assert_eq!(
            "3".parse::<IdleBackstop>(),
            Ok(IdleBackstop(Duration::from_secs(3)))
        );
        assert_eq!(
            "0".parse::<IdleBackstop>(),
            Ok(IdleBackstop(Duration::ZERO))
        );
        assert!("soon".parse::<IdleBackstop>().is_err());
        let section = NotificationsConfig::from_resolved(&json!({"notifications": {
            "idle-backstop": "1s"
        }}))
        .expect("parse");
        assert_eq!(
            section.idle_backstop.map(|value| value.as_text()),
            Some("1s".to_string())
        );
    }

    #[test]
    fn the_rearm_values_parse_both_spellings_and_zero() {
        assert_eq!(
            "10m".parse::<MonitorRearmMinInterval>(),
            Ok(MonitorRearmMinInterval(Duration::from_secs(600)))
        );
        assert_eq!(
            " 90 ".parse::<MonitorRearmMinInterval>(),
            Ok(MonitorRearmMinInterval(Duration::from_secs(90)))
        );
        assert_eq!(
            "0".parse::<MonitorRearmMinInterval>(),
            Ok(MonitorRearmMinInterval(Duration::ZERO))
        );
        assert_eq!("12".parse::<MonitorRearmMax>(), Ok(MonitorRearmMax(12)));
        assert_eq!("0".parse::<MonitorRearmMax>(), Ok(MonitorRearmMax(0)));
        let section = NotificationsConfig::from_resolved(&json!({"notifications": {
            "monitor-rearm-min-interval": 90, "monitor-rearm-max": "7"
        }}))
        .expect("parse");
        assert_eq!(
            section.monitor_rearm_min_interval.map(|value| value.as_text()),
            Some("90".to_string()),
            "a bare TOML integer reads as its text"
        );
        assert_eq!(
            section.monitor_rearm_max,
            Some(StringOrInteger::Text("7".to_string()))
        );
    }

    #[test]
    fn a_malformed_rearm_value_is_refused_quoting_it() {
        let interval = "5 minutes".parse::<MonitorRearmMinInterval>().unwrap_err();
        assert!(interval.contains("\"5 minutes\""), "{interval}");
        for raw in ["-1", "many", "4294967296", ""] {
            let max = raw.parse::<MonitorRearmMax>().unwrap_err();
            assert!(max.contains(&format!("{raw:?}")), "{max}");
        }
        assert!(
            NotificationsConfig::from_resolved(&json!({"notifications": {"monitor-rearm": 1}}))
                .is_err(),
            "an unknown key fails the section"
        );
    }
}
