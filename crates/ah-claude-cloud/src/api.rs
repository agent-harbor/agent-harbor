// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Wire types of the cloud-session API (spec § Verified programmatic surface
//! and § Request shapes read from the 2.1.322 binary).
//!
//! Every type is lenient, because the shapes are binary-verified only:
//!
//! * a missing field takes its default and an unknown field is kept in the
//!   type's `extra` map, so the CLI can still print it;
//! * enum-like values (`status`, `worker_status`, `event_type`, …) stay
//!   strings, so a value never seen before survives parsing and
//!   [`crate::state::derive_state`] classifies it (to `unknown` if unlisted);
//! * a string field that arrives with another JSON type reads as absent
//!   rather than failing the whole answer.

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

/// A cloud session as `GET /v1/code/sessions` and `GET …/sessions/{id}` give
/// it. The single-session read adds `session_url`, `requires_action_details`
/// and `connection_status`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Session {
    /// `session_…` or `cse_…`.
    #[serde(deserialize_with = "lenient_string")]
    pub id: String,
    #[serde(
        deserialize_with = "lenient_opt_string",
        skip_serializing_if = "Option::is_none"
    )]
    pub title: Option<String>,
    /// `active`, `archived`, `paused`, `failed`, …
    #[serde(
        deserialize_with = "lenient_opt_string",
        skip_serializing_if = "Option::is_none"
    )]
    pub status: Option<String>,
    /// `running`, `idle`, `requires_action`, `WORKER_STATUS_UNSPECIFIED`, …
    #[serde(
        deserialize_with = "lenient_opt_string",
        skip_serializing_if = "Option::is_none"
    )]
    pub worker_status: Option<String>,
    /// `working`, `blocked`, `completed`, `failed`, …
    #[serde(
        deserialize_with = "lenient_opt_string",
        skip_serializing_if = "Option::is_none"
    )]
    pub status_bucket: Option<String>,
    /// A one-line summary of the current step.
    #[serde(
        deserialize_with = "lenient_opt_string",
        skip_serializing_if = "Option::is_none"
    )]
    pub status_line: Option<String>,
    /// `disconnected` when the worker lost its connection (single read only).
    #[serde(
        deserialize_with = "lenient_opt_string",
        skip_serializing_if = "Option::is_none"
    )]
    pub connection_status: Option<String>,
    #[serde(
        deserialize_with = "lenient_opt_string",
        skip_serializing_if = "Option::is_none"
    )]
    pub session_url: Option<String>,
    #[serde(
        deserialize_with = "lenient_opt_string",
        skip_serializing_if = "Option::is_none"
    )]
    pub environment_kind: Option<String>,
    /// The environment the session runs in (`env_…`; seen live on
    /// 2026-12-10 in `GET /v1/code/sessions/{id}`).
    #[serde(
        deserialize_with = "lenient_opt_string",
        skip_serializing_if = "Option::is_none"
    )]
    pub environment_id: Option<String>,
    /// RFC 3339; see [`timestamp_ms`].
    #[serde(
        deserialize_with = "lenient_opt_string",
        skip_serializing_if = "Option::is_none"
    )]
    pub created_at: Option<String>,
    #[serde(
        deserialize_with = "lenient_opt_string",
        skip_serializing_if = "Option::is_none"
    )]
    pub updated_at: Option<String>,
    #[serde(
        deserialize_with = "lenient_opt_string",
        skip_serializing_if = "Option::is_none"
    )]
    pub last_event_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_message_count: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unread: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tags: Option<Value>,
    /// `config.sources` (repository and revision) and `config.outcomes`,
    /// kept raw.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config: Option<Value>,
    #[serde(deserialize_with = "lenient_metadata")]
    pub external_metadata: ExternalMetadata,
    /// The pending approval (single read only), kept raw.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requires_action_details: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requires_action_details_list: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub post_turn_summary: Option<Value>,
    /// Every field this type does not name.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `external_metadata` of a session.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExternalMetadata {
    /// The branches the session has pushed, kept raw (see
    /// [`ExternalMetadata::branches`]). Live sessions (2026-11-23) answer an
    /// object whose values are the branches (`{"": "claude/…"}`), and one a
    /// string; a list is accepted too.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_branches: Option<Value>,
    /// `{tool_name, request_id}` of a pending approval.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_action: Option<Value>,
    /// `{status, unifiedWindows, …}`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rate_limit_info: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_usage: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_summary: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_handoff: Option<Value>,
    /// `{status_category, status_detail, …}` as the list answers it (a
    /// single read also has it at the top level), kept raw.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub post_turn_summary: Option<Value>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl ExternalMetadata {
    /// The elements of `current_branches`: the values of an object, the
    /// items of a list, or the string itself (spec § Fields the state mapping
    /// reads). Any other shape has none.
    fn branch_elements(&self) -> Vec<&Value> {
        match &self.current_branches {
            Some(Value::Object(map)) => map.values().collect(),
            Some(Value::Array(items)) => items.iter().collect(),
            Some(v @ Value::String(_)) => vec![v],
            _ => Vec::new(),
        }
    }

    /// The branch names of `current_branches`: string elements, or the
    /// `branch` / `name` / `branch_name` string of object elements. Elements
    /// of any other shape are skipped here but still count for
    /// [`ExternalMetadata::has_branches`].
    pub fn branches(&self) -> Vec<String> {
        self.branch_elements()
            .into_iter()
            .filter_map(|item| match item {
                Value::String(s) if !s.is_empty() => Some(s.clone()),
                Value::Object(o) => ["branch", "name", "branch_name"]
                    .iter()
                    .find_map(|k| o.get(*k).and_then(Value::as_str))
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
                _ => None,
            })
            .collect()
    }

    /// Whether the session has pushed a branch (rule 8 of the state table):
    /// `current_branches` has an element that is neither `null` nor an empty
    /// string, whatever its shape.
    pub fn has_branches(&self) -> bool {
        self.branch_elements()
            .into_iter()
            .any(|v| !v.is_null() && v.as_str() != Some(""))
    }
}

/// One page of `GET /v1/code/sessions`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionListPage {
    pub data: Vec<Session>,
    /// Absent (or empty) on the last page.
    #[serde(
        deserialize_with = "lenient_opt_string",
        skip_serializing_if = "Option::is_none"
    )]
    pub next_cursor: Option<String>,
    #[serde(
        deserialize_with = "lenient_opt_string",
        skip_serializing_if = "Option::is_none"
    )]
    pub resume_token: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// One event of `GET …/sessions/{id}/events`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Event {
    /// Grows by one per event in a session. Absent only on a malformed event.
    #[serde(
        deserialize_with = "lenient_opt_u64",
        skip_serializing_if = "Option::is_none"
    )]
    pub sequence_num: Option<u64>,
    #[serde(
        deserialize_with = "lenient_opt_string",
        skip_serializing_if = "Option::is_none"
    )]
    pub event_type: Option<String>,
    /// The event body (`{"type": "user" | "assistant" | "system" |
    /// "control_request" | "rate_limit_event" | …, …}`), kept raw.
    pub payload: Value,
    #[serde(
        deserialize_with = "lenient_opt_string",
        skip_serializing_if = "Option::is_none"
    )]
    pub created_at: Option<String>,
    #[serde(
        deserialize_with = "lenient_opt_string",
        skip_serializing_if = "Option::is_none"
    )]
    pub source: Option<String>,
    #[serde(
        deserialize_with = "lenient_opt_string",
        skip_serializing_if = "Option::is_none"
    )]
    pub sent_by_account_id: Option<String>,
    #[serde(
        deserialize_with = "lenient_opt_string",
        skip_serializing_if = "Option::is_none"
    )]
    pub event_id: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Event {
    /// The payload's `type`, else the event's `event_type`.
    pub fn kind(&self) -> Option<&str> {
        self.payload.get("type").and_then(Value::as_str).or(self.event_type.as_deref())
    }
}

/// One page of `GET …/sessions/{id}/events`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EventsPage {
    /// The events, in the requested order.
    pub data: Vec<Event>,
    #[serde(
        deserialize_with = "lenient_opt_string",
        skip_serializing_if = "Option::is_none"
    )]
    pub next_cursor: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The answer of `POST …/sessions/{id}/events`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PostEventsAnswer {
    pub results: Vec<PostEventResult>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// One posted event's result.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PostEventResult {
    #[serde(deserialize_with = "lenient_opt_u64")]
    pub sequence_num: Option<u64>,
    /// `true` when the server already held the event's uuid, so a retried send
    /// is safe. Absent means `false`.
    #[serde(deserialize_with = "lenient_bool")]
    pub duplicate: bool,
}

/// Sort order of an events read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortOrder {
    Asc,
    Desc,
}

impl SortOrder {
    /// The `sort_order` query value.
    pub fn as_query(self) -> &'static str {
        match self {
            Self::Asc => "asc",
            Self::Desc => "desc",
        }
    }
}

/// Parses a single-session answer, which comes bare or wrapped as
/// `{"session": {…}}` or `{"response_shape": {…}}`.
pub fn parse_session_answer(body: &Value) -> Result<Session, serde_json::Error> {
    let inner = ["session", "response_shape"]
        .iter()
        .find_map(|key| body.get(*key).filter(|v| v.is_object()))
        .filter(|_| body.get("id").is_none())
        .unwrap_or(body);
    Session::deserialize(inner)
}

/// Milliseconds since the epoch of an RFC 3339 timestamp, or of a number that
/// already is epoch milliseconds (or seconds, below 10^11).
pub fn timestamp_ms(value: &str) -> Option<i64> {
    if let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(value) {
        return Some(parsed.timestamp_millis());
    }
    let number: i64 = value.trim().parse().ok()?;
    Some(if number < 100_000_000_000 {
        number.saturating_mul(1000)
    } else {
        number
    })
}

fn lenient_opt_string<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::String(s) => Some(s),
        _ => None,
    })
}

fn lenient_string<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(lenient_opt_string(d)?.unwrap_or_default())
}

fn lenient_opt_u64<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    })
}

fn lenient_bool<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    Ok(matches!(Value::deserialize(d)?, Value::Bool(true)))
}

fn lenient_metadata<'de, D: Deserializer<'de>>(d: D) -> Result<ExternalMetadata, D::Error> {
    let value = Value::deserialize(d)?;
    Ok(if value.is_object() {
        ExternalMetadata::deserialize(value).unwrap_or_default()
    } else {
        ExternalMetadata::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn unknown_and_mistyped_fields_do_not_fail() {
        let s: Session = serde_json::from_value(json!({
            "id": "session_a",
            "status": "brand_new_status",
            "title": 7,
            "novel": {"x": 1},
            "external_metadata": null
        }))
        .unwrap();
        assert_eq!(s.status.as_deref(), Some("brand_new_status"));
        assert_eq!(s.title, None);
        assert_eq!(s.extra.get("novel"), Some(&json!({"x": 1})));
        assert!(!s.external_metadata.has_branches());
    }

    #[test]
    fn single_session_answer_accepts_three_shapes() {
        let bare = json!({"id": "session_a", "status": "active"});
        let wrapped = json!({"session": bare.clone()});
        let shaped = json!({"response_shape": bare.clone()});
        for body in [bare, wrapped, shaped] {
            let s = parse_session_answer(&body).unwrap();
            assert_eq!(s.id, "session_a");
            assert_eq!(s.status.as_deref(), Some("active"));
        }
    }

    #[test]
    fn branches_read_strings_and_objects() {
        let m: ExternalMetadata = serde_json::from_value(json!({
            "current_branches": ["claude/a-123456", {"branch": "claude/b-654321"}, 3]
        }))
        .unwrap();
        assert_eq!(m.branches(), vec!["claude/a-123456", "claude/b-654321"]);
        assert!(m.has_branches());
    }

    #[test]
    fn current_branches_object_list_or_string() {
        let md = |v: Value| -> ExternalMetadata {
            serde_json::from_value(json!({ "current_branches": v })).unwrap()
        };
        // The live shape: an object whose values are the branches.
        let object = md(json!({"": "claude/a-123456", "repo-b": "claude/b-654321"}));
        assert_eq!(
            object.branches(),
            vec!["claude/a-123456", "claude/b-654321"]
        );
        assert!(object.has_branches());
        let string = md(json!("claude/c-111111"));
        assert_eq!(string.branches(), vec!["claude/c-111111"]);
        assert!(string.has_branches());
        // Empty in each shape, or a shape with no elements, is no branch.
        for empty in [
            json!({}),
            json!({"": ""}),
            json!([]),
            json!([null]),
            json!(""),
            json!(7),
        ] {
            let m = md(empty.clone());
            assert!(m.branches().is_empty(), "{empty}");
            assert!(!m.has_branches(), "{empty}");
        }
        assert!(!ExternalMetadata::default().has_branches());
    }

    #[test]
    fn timestamps_parse() {
        assert_eq!(timestamp_ms("1970-01-01T00:00:01Z"), Some(1000));
        assert_eq!(timestamp_ms("1700000000"), Some(1_700_000_000_000));
        assert_eq!(timestamp_ms("1700000000123"), Some(1_700_000_000_123));
        assert_eq!(timestamp_ms("yesterday"), None);
    }
}
