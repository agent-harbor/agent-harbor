// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The reach order: whom the `PresenceAware` sink tries, one at a time
//! (`specs/Notification-Routing.md` § Presence-Aware Resolution).
//!
//! A reach order is a list of targets — `screen`, `push`,
//! `push:<device_id>`, `last_seen_channel`, `primary_channel`,
//! `channel:<id>` — each a bare name or `{ "target": …, "timeout_secs": N }`.
//! It comes from, first match wins: the route's `sink_config.reach_order`,
//! the user's preference, the TOML default, [`DEFAULT_REACH_ORDER`].

use crate::model::Urgency;
use crate::presence::PresenceTracker;
use serde_json::{Value, json};
use std::time::Duration;

/// The default reach order.
pub const DEFAULT_REACH_ORDER: [&str; 3] = ["screen", "push", "last_seen_channel"];

/// Per-target timeout when neither the entry nor the route sets one.
pub const DEFAULT_STEP_TIMEOUT_SECS: u32 = 60;

/// Per-target timeout for urgency Critical when the route sets none.
pub const DEFAULT_CRITICAL_STEP_TIMEOUT_SECS: u32 = 20;

/// Default idle limit for "at the screen".
pub const DEFAULT_IDLE_LIMIT_SECS: u64 = 600;

/// The sink id prefix of `CommunicationChannel` sinks: one per channel type,
/// `communication_channel:<type>` (the `SinkKind` wire form).
pub const CHANNEL_SINK_PREFIX: &str = "communication_channel:";

/// The sink id of the `Screen` sink (A.10d).
pub const SCREEN_SINK_ID: &str = "screen";

/// One kind of target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReachTarget {
    Screen,
    Push,
    PushDevice(String),
    LastSeenChannel,
    PrimaryChannel,
    Channel(String),
}

/// One entry of a reach order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReachEntry {
    pub target: ReachTarget,
    pub timeout_secs: Option<u32>,
}

/// Why a reach order was refused.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("invalid reach order: {0}")]
pub struct ReachOrderError(pub String);

fn parse_target(name: &str) -> Result<ReachTarget, ReachOrderError> {
    let valid_id =
        |id: &str| !id.is_empty() && id.len() <= 256 && !id.chars().any(char::is_control);
    match name {
        "screen" => Ok(ReachTarget::Screen),
        "push" => Ok(ReachTarget::Push),
        "last_seen_channel" => Ok(ReachTarget::LastSeenChannel),
        "primary_channel" => Ok(ReachTarget::PrimaryChannel),
        other => {
            if let Some(device) = other.strip_prefix("push:").filter(|d| valid_id(d)) {
                Ok(ReachTarget::PushDevice(device.to_string()))
            } else if let Some(channel) = other.strip_prefix("channel:").filter(|c| valid_id(c)) {
                Ok(ReachTarget::Channel(channel.to_string()))
            } else {
                Err(ReachOrderError(format!("unknown target {other:?}")))
            }
        }
    }
}

/// Parse a reach order from its JSON form.
pub fn parse_reach_order(value: &Value) -> Result<Vec<ReachEntry>, ReachOrderError> {
    let items = value
        .as_array()
        .ok_or_else(|| ReachOrderError("a reach order is a JSON array".to_string()))?;
    if items.is_empty() || items.len() > 16 {
        return Err(ReachOrderError(
            "a reach order has 1 to 16 targets".to_string(),
        ));
    }
    items
        .iter()
        .map(|item| match item {
            Value::String(name) => Ok(ReachEntry {
                target: parse_target(name)?,
                timeout_secs: None,
            }),
            Value::Object(obj) => {
                let name = obj.get("target").and_then(Value::as_str).ok_or_else(|| {
                    ReachOrderError("an entry object needs a string \"target\"".to_string())
                })?;
                let timeout_secs = match obj.get("timeout_secs") {
                    None | Some(Value::Null) => None,
                    Some(v) => Some(
                        v.as_u64()
                            .and_then(|t| u32::try_from(t).ok())
                            .filter(|t| (1..=3600).contains(t))
                            .ok_or_else(|| {
                                ReachOrderError("timeout_secs is 1 to 3600".to_string())
                            })?,
                    ),
                };
                Ok(ReachEntry {
                    target: parse_target(name)?,
                    timeout_secs,
                })
            }
            _ => Err(ReachOrderError(
                "an entry is a target name or an object".to_string(),
            )),
        })
        .collect()
}

/// The default order, parsed.
pub fn default_reach_order() -> Vec<ReachEntry> {
    parse_reach_order(&json!(DEFAULT_REACH_ORDER)).expect("the default reach order is valid")
}

/// Pick the reach order: the route's, else the user's, else the TOML
/// default, else [`DEFAULT_REACH_ORDER`]. An invalid route or preference
/// order is skipped (logged), never fatal: the notification must still go
/// somewhere.
pub fn choose_reach_order(
    sink_config: &Value,
    user_pref: Option<&Value>,
    toml_default: Option<&Value>,
) -> Vec<ReachEntry> {
    for (source, candidate) in [
        ("route", sink_config.get("reach_order")),
        ("user preference", user_pref),
        ("TOML default", toml_default),
    ] {
        if let Some(value) = candidate {
            match parse_reach_order(value) {
                Ok(order) => return order,
                Err(err) => tracing::warn!(%err, source, "ignoring an invalid reach order"),
            }
        }
    }
    default_reach_order()
}

/// The timeout of `entry` for a notification of `urgency` under a route
/// whose `sink_config` and failover timeout are given (§ Presence-Aware
/// Resolution, walking the order, steps 2–3).
pub fn step_timeout(
    entry: &ReachEntry,
    urgency: Urgency,
    sink_config: &Value,
    failover_timeout: Option<u32>,
) -> Duration {
    let u32_field = |name: &str| {
        sink_config
            .get(name)
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
    };
    let secs = if urgency == Urgency::Critical {
        u32_field("critical_step_timeout_secs").unwrap_or(DEFAULT_CRITICAL_STEP_TIMEOUT_SECS)
    } else {
        entry
            .timeout_secs
            .or_else(|| u32_field("step_timeout_secs"))
            .or(failover_timeout)
            .unwrap_or(DEFAULT_STEP_TIMEOUT_SECS)
    };
    Duration::from_secs(u64::from(secs.max(1)))
}

/// The idle limit a route asks for.
pub fn idle_limit(sink_config: &Value) -> Duration {
    Duration::from_secs(
        sink_config
            .get("idle_limit_secs")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_IDLE_LIMIT_SECS),
    )
}

/// A target resolved to a concrete sink.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedTarget {
    pub sink_id: String,
    pub sink_config: Value,
}

/// Resolve one target for `user_id`, or `None` when there is nothing to
/// resolve it to (no screen, no push device, no channel binding). Whether
/// the resulting sink is registered and available is the caller's check.
pub async fn resolve_target(
    entry: &ReachEntry,
    tracker: &dyn PresenceTracker,
    org_id: &str,
    user_id: &str,
    route_config: &Value,
    timeout: Duration,
) -> Option<ResolvedTarget> {
    let ttl = timeout.as_secs();
    let push = |device: String| ResolvedTarget {
        sink_id: crate::sinks::push::PUSH_SINK_ID.to_string(),
        sink_config: json!({ "device_id": device, "ttl_secs": ttl, "url_template": route_config.get("url_template") }),
    };
    let channel = |id: String| ResolvedTarget {
        sink_id: format!("{CHANNEL_SINK_PREFIX}{id}"),
        sink_config: json!({}),
    };
    match &entry.target {
        ReachTarget::Screen => {
            let screen = tracker
                .present_screens(org_id, user_id, idle_limit(route_config))
                .await
                .into_iter()
                .next()?;
            Some(ResolvedTarget {
                sink_id: SCREEN_SINK_ID.to_string(),
                sink_config: json!({ "client_id": screen.client_id, "device_id": screen.device_id, "ring_secs": ttl }),
            })
        }
        ReachTarget::Push => {
            tracker.push_devices(org_id, user_id).await.into_iter().next().map(push)
        }
        ReachTarget::PushDevice(device) => tracker
            .push_devices(org_id, user_id)
            .await
            .into_iter()
            .find(|d| d == device)
            .map(push),
        ReachTarget::LastSeenChannel => {
            tracker.last_seen_channel(org_id, user_id).await.map(channel)
        }
        ReachTarget::PrimaryChannel => tracker.primary_channel(org_id, user_id).await.map(channel),
        ReachTarget::Channel(id) => Some(channel(id.clone())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_names_objects_and_refuses_junk() {
        let order = parse_reach_order(&json!([
            "screen",
            { "target": "push:phone-1", "timeout_secs": 30 },
            "channel:telegram",
            "last_seen_channel"
        ]))
        .unwrap();
        assert_eq!(order[0].target, ReachTarget::Screen);
        assert_eq!(order[1].target, ReachTarget::PushDevice("phone-1".into()));
        assert_eq!(order[1].timeout_secs, Some(30));
        assert_eq!(order[2].target, ReachTarget::Channel("telegram".into()));
        assert!(parse_reach_order(&json!(["fax"])).is_err());
        assert!(parse_reach_order(&json!([])).is_err());
        assert!(parse_reach_order(&json!([{ "target": "push", "timeout_secs": 0 }])).is_err());
        assert!(parse_reach_order(&json!("screen")).is_err());
    }

    #[test]
    fn route_beats_preference_beats_toml_beats_default_and_invalid_is_skipped() {
        let pref = json!(["channel:slack"]);
        let toml = json!(["channel:telegram"]);
        let route = json!({ "reach_order": ["push"] });
        assert_eq!(
            choose_reach_order(&route, Some(&pref), Some(&toml))[0].target,
            ReachTarget::Push
        );
        assert_eq!(
            choose_reach_order(&json!({}), Some(&pref), Some(&toml))[0].target,
            ReachTarget::Channel("slack".into())
        );
        assert_eq!(
            choose_reach_order(&json!({ "reach_order": ["fax"] }), None, Some(&toml))[0].target,
            ReachTarget::Channel("telegram".into())
        );
        assert_eq!(
            choose_reach_order(&json!({}), None, None),
            default_reach_order()
        );
    }

    #[test]
    fn step_timeouts_follow_entry_route_failover_and_critical() {
        let entry = ReachEntry {
            target: ReachTarget::Push,
            timeout_secs: Some(30),
        };
        let bare = ReachEntry {
            target: ReachTarget::Push,
            timeout_secs: None,
        };
        let cfg = json!({ "step_timeout_secs": 45, "critical_step_timeout_secs": 15 });
        assert_eq!(
            step_timeout(&entry, Urgency::High, &cfg, Some(90)),
            Duration::from_secs(30)
        );
        assert_eq!(
            step_timeout(&bare, Urgency::High, &cfg, Some(90)),
            Duration::from_secs(45)
        );
        assert_eq!(
            step_timeout(&bare, Urgency::High, &json!({}), Some(90)),
            Duration::from_secs(90)
        );
        assert_eq!(
            step_timeout(&bare, Urgency::Low, &json!({}), None),
            Duration::from_secs(60)
        );
        assert_eq!(
            step_timeout(&entry, Urgency::Critical, &cfg, None),
            Duration::from_secs(15)
        );
        assert_eq!(
            step_timeout(&entry, Urgency::Critical, &json!({}), None),
            Duration::from_secs(20)
        );
    }
}
