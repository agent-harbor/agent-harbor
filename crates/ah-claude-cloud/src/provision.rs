// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Whether a session's sandbox was provisioned, from its `env_manager_log`
//! events (`specs/3rd-Party-Agents/Claude-Code-Web.md` § "Provisioning and
//! the container limit").
//!
//! Each step the worker runs (`provision`, `clone`, `setup_script`,
//! `start_cc`) is an `env_manager_log` event whose `payload.data.extra`
//! carries `step_id` and `step_status` (`started`, `completed`, `failed`).
//! An account's organization has a limit on sandboxes at once: past it, the
//! `provision` step of a new session, or of a follow-up to an idle one,
//! fails with `provision_limit_category: "org_container_limit"` and the
//! content "Too many tasks at once. Try again in a few minutes." (captured
//! live on 2026-12-10, `~/ah/cloud-ops/captures/2026-12-10-provision-events.json`
//! on m1-mini). The session's list row does not show it: it stays `finished`
//! or `idle`.

use serde_json::Value;

use crate::api::Event;

/// The `provision_limit_category` of the organization's container limit.
pub const ORG_CONTAINER_LIMIT: &str = "org_container_limit";

/// What the newest `provision` step says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProvisionOutcome {
    /// The step started and has not ended yet.
    Pending,
    /// The sandbox was provisioned.
    Provisioned,
    /// The step failed.
    Failed {
        /// The organization's container limit was reached
        /// ([`ORG_CONTAINER_LIMIT`]): a capacity refusal.
        capacity: bool,
        /// `provision_limit_category`, else `provision_error_category`, when
        /// given.
        category: Option<String>,
        /// The event's `content`, fitted to one bounded line.
        detail: String,
    },
}

/// The `payload.data` of an `env_manager_log` event.
fn manager_log(event: &Event) -> Option<&Value> {
    let is_log = event.event_type.as_deref() == Some("env_manager_log")
        || event.payload.get("type").and_then(Value::as_str) == Some("env_manager_log");
    if !is_log {
        return None;
    }
    event.payload.get("data")
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
}

/// The outcome of the newest `provision` step among `events` whose
/// `sequence_num` is above `after_seq` (all of them when `None`); `None` when
/// none of them is a `provision` step.
pub fn provision_outcome(events: &[Event], after_seq: Option<u64>) -> Option<ProvisionOutcome> {
    let newest = events
        .iter()
        .filter(|e| after_seq.is_none_or(|after| e.sequence_num.is_some_and(|n| n > after)))
        .filter_map(|e| manager_log(e).map(|data| (e.sequence_num.unwrap_or(0), data)))
        .filter(|(_, data)| data.get("extra").and_then(|x| text(x, "step_id")) == Some("provision"))
        .max_by_key(|(seq, _)| *seq)?
        .1;
    let extra = newest.get("extra")?;
    Some(match text(extra, "step_status") {
        Some("completed") => ProvisionOutcome::Provisioned,
        Some("failed") => {
            let limit = text(extra, "provision_limit_category");
            ProvisionOutcome::Failed {
                capacity: limit == Some(ORG_CONTAINER_LIMIT),
                category: limit
                    .or_else(|| text(extra, "provision_error_category"))
                    .map(str::to_owned),
                detail: fit(text(newest, "content").unwrap_or("the provision step failed")),
            }
        }
        _ => ProvisionOutcome::Pending,
    })
}

/// One line of at most 300 characters, with no control characters.
fn fit(text: &str) -> String {
    text.chars().map(|c| if c.is_control() { ' ' } else { c }).take(300).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn log(seq: u64, content: &str, extra: Value) -> Event {
        serde_json::from_value(json!({
            "sequence_num": seq,
            "event_type": "env_manager_log",
            "payload": {"type": "env_manager_log", "data": {
                "category": "init", "content": content, "extra": extra, "level": "info"}},
            "source": "worker",
        }))
        .unwrap()
    }

    /// The live shapes of 2026-12-10 (module docs).
    #[test]
    fn the_container_limit_is_a_capacity_failure() {
        let ok = [
            log(
                1,
                "Allocating sandbox",
                json!({"step_id": "provision", "step_status": "started"}),
            ),
            log(
                2,
                "Saving setup for next time",
                json!({"setup_source": "building_checkpoint"}),
            ),
            log(
                3,
                "Environment runner started",
                json!({
                "expected_steps": "provision,clone,setup_script,start_cc",
                "step_id": "provision", "step_status": "completed"}),
            ),
            log(
                4,
                "Claude Code process started",
                json!({"step_id": "start_cc", "step_status": "completed"}),
            ),
        ];
        assert_eq!(
            provision_outcome(&ok, None),
            Some(ProvisionOutcome::Provisioned)
        );
        assert_eq!(
            provision_outcome(&ok[..1], None),
            Some(ProvisionOutcome::Pending)
        );
        assert_eq!(
            provision_outcome(&ok, Some(3)),
            None,
            "no provision step after seq 3"
        );

        let refused = log(
            238,
            "Too many tasks at once. Try again in a few minutes.",
            json!({"provision_error_category": "rate_limited",
                   "provision_limit_category": "org_container_limit",
                   "step_id": "provision", "step_status": "failed"}),
        );
        let mut events = ok.to_vec();
        events.push(refused);
        match provision_outcome(&events, Some(4)) {
            Some(ProvisionOutcome::Failed {
                capacity,
                category,
                detail,
            }) => {
                assert!(capacity);
                assert_eq!(category.as_deref(), Some(ORG_CONTAINER_LIMIT));
                assert!(detail.starts_with("Too many tasks at once"), "{detail}");
            }
            other => panic!("{other:?}"),
        }
        let other_failure = log(
            9,
            "no image",
            json!({
            "provision_error_category": "image_pull", "step_id": "provision", "step_status": "failed"}),
        );
        match provision_outcome(&[other_failure], None) {
            Some(ProvisionOutcome::Failed {
                capacity, category, ..
            }) => {
                assert!(!capacity);
                assert_eq!(category.as_deref(), Some("image_pull"));
            }
            other => panic!("{other:?}"),
        }
    }
}
