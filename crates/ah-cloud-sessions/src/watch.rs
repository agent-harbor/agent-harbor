// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The pure half of the CLD-M4 watcher (spec
//! `specs/3rd-Party-Agents/Claude-Code-Web.md` § "Design: events and waiting
//! states (CLD-M4)").
//!
//! The watcher keeps, per session, the state it last *published*
//! ([`WatchRow`]) and compares each new observation ([`Observation`]) with
//! it, never with the registry: other commands write the registry too, so
//! the registry's previous state is not the last state anyone was told.
//! [`observe`] is the one place that comparison lives. It decides the
//! `cloud.<state>` and `cloud.silent` events of one session; batch
//! completion ([`batch_completion`]), the limit follow-up's reset time
//! ([`limit_reset_ms`], [`follow_up_due`]) and which events reach
//! fleet-attention ([`routes_to_attention`]) are here too. The module is
//! service-neutral and lives in `ah-cloud-sessions` (CENV-M4);
//! `ah_claude_cloud::watch` re-exports it. Nothing in this
//! module does I/O or reads a clock: the caller passes `now_ms`.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::state::{CloudState, DerivedState, PendingAction};

/// The default `silent-after`: 30 minutes.
pub const DEFAULT_SILENT_AFTER_MS: i64 = 30 * 60 * 1000;
/// How long after a limit's reset time the follow-up waits, so it does not
/// race the server's own clock.
pub const FOLLOW_UP_GRACE_MS: i64 = 60 * 1000;
/// The limit follow-up's text (CLD-AREQ11: `send "resume after the limit"`).
pub const LIMIT_FOLLOW_UP_TEXT: &str =
    "Resume after the limit: the usage limit has reset, so continue the task where you stopped.";
/// A `resetsAt` below this is epoch seconds, at or above it epoch
/// milliseconds (10^11 s is the year 5138; 10^11 ms is 1973).
const EPOCH_MS_THRESHOLD: i64 = 100_000_000_000;

/// The event kinds that are not a state (a state's kind is `cloud.<state>`,
/// [`state_kind`]).
pub const KIND_SILENT: &str = "cloud.silent";
pub const KIND_BATCH_COMPLETE: &str = "cloud.batch-complete";
pub const KIND_LIMIT_FOLLOW_UP: &str = "cloud.limit-follow-up";
pub const KIND_APPROVAL_ANSWERED: &str = "cloud.approval-answered";

/// The kind of the event that publishes `state`: `cloud.<state>`.
pub fn state_kind(state: CloudState) -> String {
    format!("cloud.{}", state.as_str())
}

/// Whether an event of `kind` is delivered to fleet-attention (spec § Events,
/// the routing table). The coordinator receives every event.
pub fn routes_to_attention(kind: &str) -> bool {
    const ATTENTION: [CloudState; 5] = [
        CloudState::WaitingApproval,
        CloudState::WaitingLimit,
        CloudState::WaitingGithub,
        CloudState::Failed,
        CloudState::Unknown,
    ];
    kind == KIND_SILENT
        || kind == KIND_BATCH_COMPLETE
        || ATTENTION.iter().any(|s| state_kind(*s) == kind)
}

/// What the watcher remembers about one session between passes (the
/// `cloud_session_watch` row).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchRow {
    pub session_id: String,
    /// The state last published or recorded as the baseline; `None` before
    /// the first observation.
    pub published_state: Option<CloudState>,
    /// The key of that state ([`state_key`]): for `waiting-approval` and
    /// `waiting-github` the pending request, so a new request is published
    /// again; empty otherwise.
    pub published_key: String,
    /// The newest `last_event_at` the watcher saw.
    pub last_event_at_ms: Option<i64>,
    /// When the watcher first saw the current running stretch; `None` while
    /// the session is not running.
    pub running_seen_ms: Option<i64>,
    /// Whether the current silence was published.
    pub silent_published: bool,
    /// The reset time the last limit follow-up was sent (or given up) for.
    pub follow_up_reset_ms: Option<i64>,
    /// The request id the watcher last answered under an `auto` rule.
    pub auto_answered_request: String,
}

/// One read of a session, as the watcher passes it to [`observe`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Observation {
    pub session_id: String,
    pub state: Option<CloudState>,
    /// [`state_key`] of the derived state.
    pub key: String,
    /// The registry's `state_detail` of this read (already fitted).
    pub detail: String,
    pub pending_action: Option<PendingAction>,
    pub last_event_at_ms: Option<i64>,
    /// The session's batch, from its registry record.
    pub batch_id: Option<String>,
    pub account: Option<String>,
    pub connection_status: Option<String>,
    /// The limit's reset time, for `waiting-limit` ([`limit_reset_ms`]).
    pub resets_at_ms: Option<i64>,
    pub title: Option<String>,
    pub url: Option<String>,
}

/// One published event (spec § Events (CLD-AREQ4)). `seq` is set by the
/// event log when it is appended.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CloudEvent {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seq: Option<i64>,
    pub kind: String,
    pub at_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub batch_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<CloudState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<CloudState>,
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_action: Option<PendingAction>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resets_at_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Event-specific facts (an approval's approver and rule, a batch's
    /// member counts, …).
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub facts: Value,
}

impl CloudEvent {
    /// One line naming the event, for the sinks' summary
    /// (`AH_CLOUD_EVENT_SUMMARY`, the fleet-attention line).
    ///
    /// A state change names the pending request it waits on; any other event
    /// (an approval's answer, a follow-up, silence) is named by its detail,
    /// which says what happened (an answer's detail names who answered it).
    pub fn summary(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let (Some(from), Some(to)) = (self.from, self.to) {
            parts.push(format!("{from} -> {to}"));
        } else if let Some(to) = self.to {
            parts.push(format!("now {to}"));
        }
        let state_change = self.kind != KIND_SILENT && self.to.is_some();
        if let Some(pending) = self.pending_action.as_ref().filter(|_| state_change) {
            let tool = pending.tool_name.as_deref().unwrap_or("tool");
            parts.push(match &pending.command {
                Some(command) => format!("pending {tool}: {command}"),
                None => format!("pending {tool}"),
            });
        } else if !self.detail.is_empty() {
            parts.push(self.detail.clone());
        }
        if let Some(title) = self.title.as_deref().filter(|t| !t.is_empty()) {
            parts.push(format!("\"{title}\""));
        }
        if let Some(url) = self.url.as_deref().filter(|u| !u.is_empty()) {
            parts.push(url.to_owned());
        }
        let text = parts.join("; ");
        text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
    }
}

/// The key of a derived state: for an approval (`waiting-approval`,
/// `waiting-github`) its request id, else `tool: command`, else the tool;
/// empty for every other state.
pub fn state_key(derived: &DerivedState) -> String {
    if !matches!(
        derived.state,
        CloudState::WaitingApproval | CloudState::WaitingGithub
    ) {
        return String::new();
    }
    let Some(pending) = &derived.pending_action else {
        return String::new();
    };
    if let Some(id) = pending.request_id.as_deref().filter(|i| !i.is_empty()) {
        return format!("request:{id}");
    }
    let tool = pending.tool_name.as_deref().unwrap_or_default();
    match &pending.command {
        Some(command) => format!("{tool}: {command}"),
        None => tool.to_owned(),
    }
}

/// Whether a first-seen session in `state` is published (spec § The watcher,
/// "Each pass after the first sees only changes"): a state that needs
/// someone, and `finished` for a session Agent Harbor launched (one with a
/// batch).
fn first_sight_publishes(state: CloudState, batch_id: Option<&str>) -> bool {
    match state {
        CloudState::WaitingApproval
        | CloudState::WaitingLimit
        | CloudState::WaitingGithub
        | CloudState::Failed
        | CloudState::Unknown => true,
        CloudState::Finished => batch_id.is_some_and(|b| !b.is_empty()),
        CloudState::Running | CloudState::Idle | CloudState::Archived => false,
    }
}

/// Whether the watcher reads the newest events page for a session (spec § The
/// watcher, step 2): it waits on an approval or a limit, or it is not over
/// and its `last_event_at` moved since `prev` saw it.
pub fn needs_events(
    prev: Option<&WatchRow>,
    state: CloudState,
    last_event_at_ms: Option<i64>,
) -> bool {
    match state {
        CloudState::WaitingApproval | CloudState::WaitingGithub | CloudState::WaitingLimit => true,
        CloudState::Archived | CloudState::Failed => false,
        _ => match prev {
            None => false,
            Some(row) => last_event_at_ms.is_some() && last_event_at_ms > row.last_event_at_ms,
        },
    }
}

/// Compares one observation with what the watcher last published about the
/// session, and returns the updated row and the events to publish.
///
/// * A state that differs from the published one is a `cloud.<state>` event
///   (from the published state to the new one). On the first observation
///   only a state that needs someone, or `finished` with a batch, is
///   published; any other state is recorded as the baseline silently.
/// * `waiting-approval` and `waiting-github` are published again when their
///   key (the pending request) changes.
/// * A `running` session is `cloud.silent` once
///   `now - max(last_event_at, running_seen) >= silent_after_ms`, once per
///   silence; a newer `last_event_at` or a state change ends the silence.
pub fn observe(
    prev: Option<&WatchRow>,
    obs: &Observation,
    silent_after_ms: i64,
    now_ms: i64,
) -> (WatchRow, Vec<CloudEvent>) {
    let mut row = prev.cloned().unwrap_or_else(|| WatchRow {
        session_id: obs.session_id.clone(),
        ..WatchRow::default()
    });
    let mut events = Vec::new();
    let Some(state) = obs.state else {
        return (row, events);
    };
    let first = row.published_state.is_none();
    let changed = row.published_state != Some(state);
    let rekeyed = matches!(
        state,
        CloudState::WaitingApproval | CloudState::WaitingGithub
    ) && row.published_key != obs.key;

    if changed || rekeyed {
        let publish = !first || first_sight_publishes(state, obs.batch_id.as_deref());
        if publish {
            let mut event = base_event(obs, &state_kind(state), now_ms);
            event.from = row.published_state;
            event.to = Some(state);
            event.pending_action = obs.pending_action.clone().filter(|_| {
                matches!(
                    state,
                    CloudState::WaitingApproval | CloudState::WaitingGithub
                )
            });
            if state == CloudState::WaitingLimit {
                event.resets_at_ms = obs.resets_at_ms;
                if obs.resets_at_ms.is_none() {
                    event.detail = join_detail(&event.detail, "reset time unknown");
                }
            }
            events.push(event);
        }
        row.published_state = Some(state);
        row.published_key = obs.key.clone();
    }

    let activity = obs.last_event_at_ms.is_some() && obs.last_event_at_ms > row.last_event_at_ms;
    if state == CloudState::Running {
        if changed || row.running_seen_ms.is_none() {
            row.running_seen_ms = Some(now_ms);
            row.silent_published = false;
        }
        if activity {
            row.silent_published = false;
        }
        let anchor = obs.last_event_at_ms.max(row.last_event_at_ms).max(row.running_seen_ms);
        let silent = anchor.filter(|a| now_ms.saturating_sub(*a) >= silent_after_ms);
        if let Some(anchor) = silent.filter(|_| !row.silent_published) {
            let mut event = base_event(obs, KIND_SILENT, now_ms);
            event.to = Some(state);
            let minutes = now_ms.saturating_sub(anchor) / 60_000;
            let connection = obs.connection_status.as_deref().unwrap_or("unknown");
            event.detail =
                format!("no new event for {minutes} min; connection_status {connection}");
            events.push(event);
            row.silent_published = true;
        }
    } else {
        row.running_seen_ms = None;
        row.silent_published = false;
    }
    row.last_event_at_ms = obs.last_event_at_ms.max(row.last_event_at_ms);
    (row, events)
}

fn join_detail(detail: &str, more: &str) -> String {
    if detail.is_empty() {
        more.to_owned()
    } else {
        format!("{detail}; {more}")
    }
}

fn base_event(obs: &Observation, kind: &str, now_ms: i64) -> CloudEvent {
    CloudEvent {
        kind: kind.to_owned(),
        at_ms: now_ms,
        session_id: Some(obs.session_id.clone()),
        batch_id: obs.batch_id.clone().filter(|b| !b.is_empty()),
        account: obs.account.clone().filter(|a| !a.is_empty()),
        detail: obs.detail.clone(),
        title: obs.title.clone(),
        url: obs.url.clone(),
        ..CloudEvent::default()
    }
}

/// The member counts of a batch whose every session is `finished`,
/// `archived` or `failed` (CLD-AREQ4); `None` while one is not, or for an
/// empty batch. The counts are keyed by state name.
pub fn batch_completion(states: &[CloudState]) -> Option<serde_json::Map<String, Value>> {
    if states.is_empty() {
        return None;
    }
    let terminal = |s: &CloudState| {
        matches!(
            s,
            CloudState::Finished | CloudState::Archived | CloudState::Failed
        )
    };
    if !states.iter().all(terminal) {
        return None;
    }
    let mut counts = serde_json::Map::new();
    for s in states {
        let entry = counts.entry(s.as_str()).or_insert(Value::from(0u64));
        *entry = Value::from(entry.as_u64().unwrap_or(0) + 1);
    }
    Some(counts)
}

/// The `cloud.batch-complete` event of `batch_id` with `counts`
/// ([`batch_completion`]).
pub fn batch_complete_event(
    batch_id: &str,
    counts: serde_json::Map<String, Value>,
    now_ms: i64,
) -> CloudEvent {
    let members: u64 = counts.values().filter_map(Value::as_u64).sum();
    let detail = counts
        .iter()
        .map(|(state, n)| format!("{n} {state}"))
        .collect::<Vec<_>>()
        .join(", ");
    CloudEvent {
        kind: KIND_BATCH_COMPLETE.to_owned(),
        at_ms: now_ms,
        batch_id: Some(batch_id.to_owned()),
        detail: format!("{members} sessions: {detail}"),
        facts: serde_json::json!({"members": members, "states": counts}),
        ..CloudEvent::default()
    }
}

/// The key that makes a batch's completion published once per batch and
/// member count.
pub fn batch_complete_dedupe_key(batch_id: &str, members: usize) -> String {
    format!("{KIND_BATCH_COMPLETE}:{batch_id}:{members}")
}

/// Epoch milliseconds of a `resetsAt` value (a number or a digit string; a
/// value below 10^11 is seconds).
pub fn epoch_ms(value: &Value) -> Option<i64> {
    let n = match value {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64))?,
        Value::String(s) => s.trim().parse::<i64>().ok()?,
        _ => return None,
    };
    if n <= 0 {
        return None;
    }
    Some(if n < EPOCH_MS_THRESHOLD {
        n.saturating_mul(1000)
    } else {
        n
    })
}

/// The reset time of a rate-limit reading (`rate_limit_info`), in epoch ms
/// (spec § Limit follow-up): the `resetsAt` of the `unifiedWindows` entry
/// `rateLimitType` names, else the reading's own `resetsAt`, else the latest
/// `resetsAt` among the windows whose `status` is `rejected`.
pub fn limit_reset_ms(info: &Value) -> Option<i64> {
    let windows = info.get("unifiedWindows").and_then(Value::as_object);
    let named = info
        .get("rateLimitType")
        .and_then(Value::as_str)
        .and_then(|kind| windows?.get(kind))
        .and_then(|w| w.get("resetsAt"))
        .and_then(epoch_ms);
    named.or_else(|| info.get("resetsAt").and_then(epoch_ms)).or_else(|| {
        windows?
            .values()
            .filter(|w| w.get("status").and_then(Value::as_str) == Some("rejected"))
            .filter_map(|w| w.get("resetsAt").and_then(epoch_ms))
            .max()
    })
}

/// Whether the limit follow-up is due: the session is `waiting-limit`, its
/// reset time is known and at least [`FOLLOW_UP_GRACE_MS`] in the past, and
/// no follow-up was sent (or given up) for that reset time.
pub fn follow_up_due(
    row: &WatchRow,
    state: CloudState,
    reset_ms: Option<i64>,
    now_ms: i64,
) -> bool {
    let Some(reset) = reset_ms else {
        return false;
    };
    state == CloudState::WaitingLimit
        && now_ms >= reset.saturating_add(FOLLOW_UP_GRACE_MS)
        && row.follow_up_reset_ms != Some(reset)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const MIN: i64 = 60_000;

    fn obs(state: CloudState) -> Observation {
        Observation {
            session_id: "session_w1".into(),
            state: Some(state),
            ..Observation::default()
        }
    }

    fn approval(request: &str, command: &str) -> Observation {
        Observation {
            key: format!("request:{request}"),
            detail: format!("Bash: {command}"),
            pending_action: Some(PendingAction {
                tool_name: Some("Bash".into()),
                request_id: Some(request.into()),
                command: Some(command.into()),
                ..PendingAction::default()
            }),
            ..obs(CloudState::WaitingApproval)
        }
    }

    #[test]
    fn first_sight_publishes_only_states_that_need_someone() {
        for state in CloudState::ALL {
            let (row, events) = observe(None, &obs(state), DEFAULT_SILENT_AFTER_MS, 0);
            assert_eq!(row.published_state, Some(state));
            let expected = matches!(
                state,
                CloudState::WaitingApproval
                    | CloudState::WaitingLimit
                    | CloudState::WaitingGithub
                    | CloudState::Failed
                    | CloudState::Unknown
            );
            assert_eq!(events.len(), usize::from(expected), "{state}");
            if expected {
                assert_eq!(events[0].kind, state_kind(state));
                assert_eq!(events[0].from, None);
                assert_eq!(events[0].to, Some(state));
            }
        }
        // A launched session (with a batch) is published when first seen
        // finished; an old one without a batch is not.
        let launched = Observation {
            batch_id: Some("b1".into()),
            ..obs(CloudState::Finished)
        };
        assert_eq!(
            observe(None, &launched, DEFAULT_SILENT_AFTER_MS, 0).1.len(),
            1
        );
    }

    #[test]
    fn every_later_change_is_published_once_with_from_and_to() {
        let (row, _) = observe(None, &obs(CloudState::Running), DEFAULT_SILENT_AFTER_MS, 0);
        let (row, events) = observe(
            Some(&row),
            &approval("req_1", "cargo test"),
            DEFAULT_SILENT_AFTER_MS,
            MIN,
        );
        assert_eq!(events.len(), 1);
        let e = &events[0];
        assert_eq!(e.kind, "cloud.waiting-approval");
        assert_eq!(
            (e.from, e.to),
            (Some(CloudState::Running), Some(CloudState::WaitingApproval))
        );
        assert_eq!(
            e.pending_action.as_ref().and_then(|p| p.command.as_deref()),
            Some("cargo test")
        );
        assert!(
            e.summary().contains("pending Bash: cargo test"),
            "{}",
            e.summary()
        );
        assert!(routes_to_attention(&e.kind));
        // An answer is summarized by its detail (who answered what), not
        // as a pending request.
        let answered = CloudEvent {
            kind: KIND_APPROVAL_ANSWERED.into(),
            detail: "allow by operator under rule 1 (github.com/o/r): Bash: cargo test".into(),
            pending_action: e.pending_action.clone(),
            ..CloudEvent::default()
        };
        assert_eq!(
            answered.summary(),
            "allow by operator under rule 1 (github.com/o/r): Bash: cargo test"
        );
        // The same request again: nothing.
        let (row, events) = observe(
            Some(&row),
            &approval("req_1", "cargo test"),
            DEFAULT_SILENT_AFTER_MS,
            2 * MIN,
        );
        assert!(events.is_empty());
        // A new request while still waiting: published again.
        let (row, events) = observe(
            Some(&row),
            &approval("req_2", "git push"),
            DEFAULT_SILENT_AFTER_MS,
            3 * MIN,
        );
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].from, Some(CloudState::WaitingApproval));
        let (_, events) = observe(
            Some(&row),
            &obs(CloudState::Finished),
            DEFAULT_SILENT_AFTER_MS,
            4 * MIN,
        );
        assert_eq!(events[0].kind, "cloud.finished");
        assert!(!routes_to_attention(&events[0].kind));
    }

    #[test]
    fn a_running_session_is_silent_once_per_silence() {
        let after = 30 * MIN;
        let running = |last: i64| Observation {
            last_event_at_ms: Some(last),
            connection_status: Some("disconnected".into()),
            ..obs(CloudState::Running)
        };
        // First seen running with an hour-old last event: the silence counts
        // from when the watcher first saw it, not from the old event.
        let t0 = 10 * 60 * MIN;
        let (row, events) = observe(None, &running(t0 - 60 * MIN), after, t0);
        assert!(events.is_empty());
        let (row, events) = observe(Some(&row), &running(t0 - 60 * MIN), after, t0 + after - 1);
        assert!(events.is_empty());
        let (row, events) = observe(Some(&row), &running(t0 - 60 * MIN), after, t0 + after);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, KIND_SILENT);
        assert!(
            events[0].detail.contains("disconnected"),
            "{}",
            events[0].detail
        );
        assert!(routes_to_attention(KIND_SILENT));
        // Once per silence.
        let (row, events) = observe(Some(&row), &running(t0 - 60 * MIN), after, t0 + 2 * after);
        assert!(events.is_empty());
        // A new event ends the silence; a new one is counted from it.
        let t1 = t0 + 2 * after;
        let (row, events) = observe(Some(&row), &running(t1), after, t1 + MIN);
        assert!(events.is_empty());
        let (_, events) = observe(Some(&row), &running(t1), after, t1 + after);
        assert_eq!(events.len(), 1);
        // A waiting session is never silent.
        let (row, _) = observe(None, &approval("r", "ls"), after, 0);
        let (_, events) = observe(Some(&row), &approval("r", "ls"), after, 10 * after);
        assert!(events.is_empty());
    }

    #[test]
    fn reset_time_prefers_the_named_window_and_reads_seconds_or_ms() {
        let info = json!({
            "status": "rejected",
            "rateLimitType": "five_hour",
            "resetsAt": 1_700_000_999,
            "unifiedWindows": {
                "five_hour": {"status": "rejected", "resetsAt": 1_700_000_000, "utilization": 1.0},
                "seven_day": {"status": "allowed", "resetsAt": 1_800_000_000},
            }
        });
        assert_eq!(limit_reset_ms(&info), Some(1_700_000_000_000));
        let own = json!({"status": "rejected", "resetsAt": 1_700_000_999_000_i64});
        assert_eq!(limit_reset_ms(&own), Some(1_700_000_999_000));
        let rejected_windows = json!({"status": "rejected", "unifiedWindows": {
            "a": {"status": "rejected", "resetsAt": "1700000100"},
            "b": {"status": "rejected", "resetsAt": 1_700_000_200},
            "c": {"status": "allowed", "resetsAt": 1_900_000_000},
        }});
        assert_eq!(limit_reset_ms(&rejected_windows), Some(1_700_000_200_000));
        assert_eq!(limit_reset_ms(&json!({"status": "rejected"})), None);
    }

    #[test]
    fn follow_up_is_due_once_per_reset_after_the_grace() {
        let reset = 1_700_000_000_000;
        let row = WatchRow::default();
        let limit = CloudState::WaitingLimit;
        assert!(!follow_up_due(&row, limit, Some(reset), reset));
        assert!(!follow_up_due(
            &row,
            limit,
            Some(reset),
            reset + FOLLOW_UP_GRACE_MS - 1
        ));
        assert!(follow_up_due(
            &row,
            limit,
            Some(reset),
            reset + FOLLOW_UP_GRACE_MS
        ));
        assert!(!follow_up_due(&row, limit, None, i64::MAX));
        assert!(!follow_up_due(
            &row,
            CloudState::Idle,
            Some(reset),
            i64::MAX
        ));
        let sent = WatchRow {
            follow_up_reset_ms: Some(reset),
            ..WatchRow::default()
        };
        assert!(!follow_up_due(&sent, limit, Some(reset), i64::MAX));
        // A later limit (a new reset time) is due again.
        assert!(follow_up_due(&sent, limit, Some(reset + 1), i64::MAX));
    }

    #[test]
    fn a_waiting_limit_event_carries_the_reset_or_says_it_is_unknown() {
        let known = Observation {
            resets_at_ms: Some(5),
            ..obs(CloudState::WaitingLimit)
        };
        let (_, events) = observe(None, &known, DEFAULT_SILENT_AFTER_MS, 0);
        assert_eq!(events[0].resets_at_ms, Some(5));
        let (_, events) = observe(
            None,
            &obs(CloudState::WaitingLimit),
            DEFAULT_SILENT_AFTER_MS,
            0,
        );
        assert!(events[0].detail.contains("reset time unknown"));
    }

    #[test]
    fn batches_complete_only_when_every_member_is_over() {
        use CloudState::*;
        assert!(batch_completion(&[]).is_none());
        assert!(batch_completion(&[Finished, Running]).is_none());
        assert!(batch_completion(&[Finished, WaitingApproval]).is_none());
        let counts = batch_completion(&[Finished, Failed, Archived, Finished]).unwrap();
        assert_eq!(counts["finished"], json!(2));
        let event = batch_complete_event("b1", counts, 7);
        assert_eq!(event.kind, KIND_BATCH_COMPLETE);
        assert_eq!(event.facts["members"], json!(4));
        assert!(event.detail.starts_with("4 sessions"), "{}", event.detail);
        assert!(routes_to_attention(&event.kind));
        assert_ne!(
            batch_complete_dedupe_key("b1", 4),
            batch_complete_dedupe_key("b1", 5)
        );
    }

    #[test]
    fn events_are_read_for_waiting_sessions_and_moved_ones() {
        let row = WatchRow {
            last_event_at_ms: Some(10),
            ..WatchRow::default()
        };
        assert!(needs_events(None, CloudState::WaitingLimit, None));
        assert!(!needs_events(None, CloudState::Running, Some(10)));
        assert!(!needs_events(Some(&row), CloudState::Running, Some(10)));
        assert!(needs_events(Some(&row), CloudState::Idle, Some(11)));
        assert!(!needs_events(Some(&row), CloudState::Failed, Some(11)));
    }
}
