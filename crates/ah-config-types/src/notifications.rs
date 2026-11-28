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
//! read, by an error that starts with the key. `slow-threshold` and its per-command table are
//! resolved by `ah_notification_routing::resolve_slow_threshold`; the two
//! re-arm keys by [`NotificationsConfig::monitor_rearm_bounds`].

pub use ah_domain_types::monitor_bootstrap::{
    DEFAULT_MONITOR_REARM_MAX, DEFAULT_MONITOR_REARM_MIN_INTERVAL, MonitorRearmBounds,
};
use serde::{Deserialize, Serialize};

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

    /// The proxy's re-arm bounds (`specs/Agent-Notification-Channel.md`
    /// § "Keeping the monitor armed: proxy re-arm after expiry"), with the
    /// defaults for the keys no layer sets. A value that is not in its syntax
    /// keeps that key's default and is returned among the errors, each naming
    /// its key, so a typo never turns re-arm off.
    pub fn monitor_rearm_bounds(&self) -> (MonitorRearmBounds, Vec<String>) {
        let mut bounds = MonitorRearmBounds::default();
        let mut errors = Vec::new();
        if let Some(value) = &self.monitor_rearm_min_interval {
            match parse_config_duration(&value.as_text()) {
                Ok(interval) => bounds.min_interval_secs = interval.as_secs(),
                Err(error) => errors.push(format!("{MONITOR_REARM_MIN_INTERVAL_KEY}: {error}")),
            }
        }
        if let Some(value) = &self.monitor_rearm_max {
            match value.as_text().trim().parse::<u32>() {
                Ok(max) => bounds.max = max,
                Err(_) => errors.push(format!(
                    "{MONITOR_REARM_MAX_KEY}: a count of re-arms is a whole number from 0 to {}",
                    u32::MAX
                )),
            }
        }
        (bounds, errors)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_rearm_bounds_default_and_parse_both_spellings() {
        let (bounds, errors) = NotificationsConfig::default().monitor_rearm_bounds();
        assert_eq!(
            (bounds, errors),
            (
                MonitorRearmBounds {
                    min_interval_secs: 300,
                    max: 200
                },
                vec![]
            )
        );
        let section = NotificationsConfig::from_resolved(&json!({"notifications": {
            "monitor-rearm-min-interval": "10m", "monitor-rearm-max": 12
        }}))
        .expect("parse");
        assert_eq!(
            section.monitor_rearm_bounds(),
            (
                MonitorRearmBounds {
                    min_interval_secs: 600,
                    max: 12
                },
                vec![]
            )
        );
        let bare = NotificationsConfig::from_resolved(&json!({"notifications": {
            "monitor-rearm-min-interval": 90, "monitor-rearm-max": "0"
        }}))
        .expect("parse");
        assert_eq!(
            bare.monitor_rearm_bounds().0,
            MonitorRearmBounds {
                min_interval_secs: 90,
                max: 0
            }
        );
    }

    #[test]
    fn a_malformed_rearm_value_keeps_its_default_and_names_its_key() {
        let section = NotificationsConfig::from_resolved(&json!({"notifications": {
            "monitor-rearm-min-interval": "5 minutes", "monitor-rearm-max": "-1"
        }}))
        .expect("parse");
        let (bounds, errors) = section.monitor_rearm_bounds();
        assert_eq!(bounds, MonitorRearmBounds::default());
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert!(
            errors[0].starts_with(MONITOR_REARM_MIN_INTERVAL_KEY),
            "{errors:?}"
        );
        assert!(errors[1].starts_with(MONITOR_REARM_MAX_KEY), "{errors:?}");
        assert!(
            NotificationsConfig::from_resolved(&json!({"notifications": {"monitor-rearm": 1}}))
                .is_err(),
            "an unknown key fails the section"
        );
    }
}
