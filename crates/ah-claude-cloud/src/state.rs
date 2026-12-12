// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The CLD-AREQ2 state of a cloud session (spec § States (CLD-AREQ2) and
//! § Fields the state mapping reads).
//!
//! [`derive_state`] is the one place the state table lives; it is pure.
//! [`is_repository_attach_approval`] is the one place the repository-attach
//! rule (rule 3) lives. [`EventFacts::from_events`]
//! extracts, from a list of events, what `status` passes in: the newest
//! `rate_limit_event` and the newest unanswered `can_use_tool`
//! `control_request` (no other `control_request` subtype is an approval).

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::api::{Event, Session};

/// A cloud session's state. Serialised kebab-case (`waiting-approval`, …).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CloudState {
    Running,
    WaitingApproval,
    WaitingLimit,
    WaitingGithub,
    Idle,
    Finished,
    Archived,
    Failed,
    Unknown,
}

impl CloudState {
    /// Every state, in the spec's order.
    pub const ALL: [CloudState; 9] = [
        Self::Running,
        Self::WaitingApproval,
        Self::WaitingLimit,
        Self::WaitingGithub,
        Self::Idle,
        Self::Finished,
        Self::Archived,
        Self::Failed,
        Self::Unknown,
    ];

    /// The kebab-case name, as serialised.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::WaitingApproval => "waiting-approval",
            Self::WaitingLimit => "waiting-limit",
            Self::WaitingGithub => "waiting-github",
            Self::Idle => "idle",
            Self::Finished => "finished",
            Self::Archived => "archived",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
        }
    }

    /// The state the spec table's row `rule` (1 to 11) gives.
    pub fn of_rule(rule: u8) -> Option<Self> {
        Some(match rule {
            1 => Self::Archived,
            2 => Self::Failed,
            3 => Self::WaitingGithub,
            4 => Self::WaitingApproval,
            5 | 6 => Self::Running,
            7 => Self::WaitingLimit,
            8 => Self::Finished,
            9 => Self::Idle,
            10 => Self::Unknown,
            11 => Self::Running,
            _ => return None,
        })
    }
}

impl std::fmt::Display for CloudState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A pending tool approval.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingAction {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// The command, when a `control_request` for a Bash-like tool gives one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Text describing the request (string values of the approval's details
    /// other than the tool input), used only by
    /// [`is_repository_attach_approval`]; not serialised.
    #[serde(skip)]
    pub request_text: String,
    /// The tool's input as the request gives it (`ah cloud approve` echoes
    /// it as `updatedInput`); not serialised, since it may hold anything.
    #[serde(skip)]
    pub input: Option<Value>,
}

/// Why a session is `unknown`: the field and the value that caused it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnknownCause {
    /// The field path, e.g. `worker_status` or
    /// `external_metadata.rate_limit_info.status`.
    pub field: String,
    /// The value, or `None` when the field was absent.
    pub value: Option<String>,
}

/// The output of [`derive_state`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DerivedState {
    pub state: CloudState,
    /// The spec table row (1 to 10) that decided the state.
    pub rule: u8,
    /// The pending approval when the session or a `control_request` names
    /// one, whatever the state (`waiting-github` always has one; a
    /// `requires_action` session without details is `waiting-approval`
    /// without one).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_action: Option<PendingAction>,
    /// Set for `unknown` only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unknown_cause: Option<UnknownCause>,
    /// Set for rule 9 when `status_bucket = blocked` only: the session's
    /// `post_turn_summary.status_category`, else [`NEED_INPUT`]. It is the
    /// registry's `state_detail` of such an `idle` session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state_detail: Option<String>,
}

/// The newest `rate_limit_event` of the events read.
#[derive(Debug, Clone, PartialEq)]
pub struct RateLimitReading {
    pub sequence_num: Option<u64>,
    /// `rate_limit_info.status`, if the event has one.
    pub status: Option<String>,
    /// The whole `rate_limit_info` (`unifiedWindows`, …), for `status`.
    pub info: Value,
}

/// A `can_use_tool` `control_request` with no later `control_response` (or
/// `control_cancel_request`) of the same `request_id`.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingControlRequest {
    pub sequence_num: Option<u64>,
    pub request_id: Option<String>,
    pub tool_name: Option<String>,
    /// `input.command` when the tool is Bash-like.
    pub command: Option<String>,
    /// String values of the `request` other than `input`.
    pub request_text: String,
    /// The request's `input`.
    pub input: Option<Value>,
}

/// What [`derive_state`] reads from the events, when the caller read some.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EventFacts {
    pub latest_rate_limit: Option<RateLimitReading>,
    pub pending_control_request: Option<PendingControlRequest>,
    /// Background tasks of the session (`system` `task_started`) that no
    /// later `task_notification` of the same `task_id` ended, by their
    /// description (else their task id). Rule 11.
    pub open_background_tasks: Vec<String>,
    /// Whether the newest assistant message of the events read is a final
    /// report (it has text and calls no tool); `None` when the events read
    /// hold no assistant message. Rule 11.
    pub final_report: Option<bool>,
}

const KNOWN_STATUS: [&str; 4] = ["active", "archived", "paused", "failed"];
const KNOWN_WORKER_STATUS: [&str; 4] = [
    "running",
    "idle",
    "requires_action",
    "WORKER_STATUS_UNSPECIFIED",
];
/// The rate-limit field path named in an `unknown` cause.
pub const RATE_LIMIT_STATUS_FIELD: &str = "external_metadata.rate_limit_info.status";
/// The state detail of an idle, blocked session whose `post_turn_summary`
/// names no `status_category` (the value live blocked sessions carry).
pub const NEED_INPUT: &str = "need_input";

/// Maps a session to its state by the spec's ordered table:
///
/// | # | Condition | State |
/// |---|---|---|
/// | 1 | `status = archived` | `archived` |
/// | 2 | `status = failed`, or `status_bucket = failed` while `worker_status` is not `running` | `failed` |
/// | 3 | awaiting approval (below) and the pending action is the repository-attach approval | `waiting-github` |
/// | 4 | awaiting approval: `worker_status = requires_action` (any `status`), or the events hold an unanswered `can_use_tool` `control_request` | `waiting-approval` |
/// | 5 | `worker_status = running` | `running` |
/// | 6 | `worker_status` absent or `WORKER_STATUS_UNSPECIFIED`, with `status` `active` | `running` |
/// | 7 | `worker_status = idle` and the rate-limit `status` is `rejected` | `waiting-limit` |
/// | 8 | `worker_status = idle` and `current_branches` is not empty, or `status_bucket = review_ready` | `finished` |
/// | 9 | `worker_status = idle` (`status` `active` or `paused`); with `status_bucket = blocked` the state detail is `post_turn_summary.status_category`, else `need_input` | `idle` |
/// | 10 | anything else | `unknown` |
///
/// `session` is the session object; `events` holds what the caller read from
/// the events ([`EventFacts`]: the newest `rate_limit_event` and the pending
/// `can_use_tool` `control_request`), or is empty when it read none. The
/// function is pure: no I/O and no clock.
///
/// The rate-limit reading is `events.latest_rate_limit` when the caller has
/// one, else `external_metadata.rate_limit_info`; no reading counts as
/// allowed, and so do `allowed` and `allowed_warning`. Only `rejected` gives
/// rule 7; any other value on an idle worker is `unknown` (rule 10), not
/// `waiting-limit`, and rules 8 and 9 do not apply to it.
///
/// For rule 10 the cause names the first of `status`, `worker_status` and
/// the rate-limit status that explains the fall-through.
///
/// Only an unanswered `can_use_tool` `control_request` is a pending approval
/// ([`EventFacts::from_events`]): `initialize`, `set_permission_mode`,
/// `register_repo_root` and every other subtype never make a session
/// `waiting-approval`. An idle, blocked session with a pushed branch is
/// `finished` (rule 8); without one it is `idle` (rule 9), the state live
/// sessions waiting for the user's next message show.
///
/// The pending action comes from `external_metadata.pending_action`, else
/// `requires_action_details[_list]`, else the pending `control_request`;
/// the `control_request` adds the command (and the request id or tool name
/// when the session lacks them) when it is the same request.
pub fn derive_state(session: &Session, events: &EventFacts) -> DerivedState {
    let status = session.status.as_deref();
    let worker = session.worker_status.as_deref();
    let bucket = session.status_bucket.as_deref();
    let pending = pending_action(session, events.pending_control_request.as_ref());
    let rate_status = rate_limit_status(session, events);

    let decided = |rule: u8, cause: Option<UnknownCause>| DerivedState {
        // `of_rule` covers 1..=11, the only values passed below.
        state: CloudState::of_rule(rule).unwrap_or(CloudState::Unknown),
        rule,
        pending_action: pending.clone(),
        unknown_cause: cause,
        state_detail: None,
    };
    let cause = |field: &str, value: Option<&str>| {
        Some(UnknownCause {
            field: field.to_owned(),
            value: value.map(str::to_owned),
        })
    };

    if status == Some("archived") {
        return decided(1, None);
    }
    if status == Some("failed") || (bucket == Some("failed") && worker != Some("running")) {
        return decided(2, None);
    }
    // Rules 3 and 4: the worker says it awaits an approval, or the events
    // hold a `can_use_tool` request nothing has answered yet.
    if worker == Some("requires_action") || events.pending_control_request.is_some() {
        let attach = pending.as_ref().is_some_and(is_repository_attach_approval);
        return decided(if attach { 3 } else { 4 }, None);
    }
    if worker == Some("running") {
        return decided(5, None);
    }
    if matches!(worker, None | Some("WORKER_STATUS_UNSPECIFIED")) && status == Some("active") {
        return decided(6, None);
    }
    // An idle worker whose rate-limit reading is neither allowed nor
    // `rejected` skips rules 8 and 9 (spec: "Any other rate-limit value on an
    // idle worker is `unknown`").
    let rate_allowed = matches!(rate_status, None | Some("allowed" | "allowed_warning"));
    if worker == Some("idle") {
        if rate_status == Some("rejected") {
            return decided(7, None);
        }
        if rate_allowed {
            // Delivered: a pushed branch, or the session marked its work
            // ready for review (`status_bucket = review_ready`, seen live
            // on 2026-12-10) ...
            if session.external_metadata.has_branches() || bucket == Some("review_ready") {
                // ... unless the events read show it still on its own work
                // (rule 11, live 2026-12-10: `review_ready` while "tests
                // still running"): a background task not ended, or a newest
                // assistant message that calls a tool instead of reporting.
                if let Some(detail) = own_work_detail(events) {
                    return DerivedState {
                        state_detail: Some(detail),
                        ..decided(11, None)
                    };
                }
                return decided(8, None);
            }
            if matches!(status, Some("active" | "paused")) {
                let detail = (bucket == Some("blocked"))
                    .then(|| status_category(session).unwrap_or(NEED_INPUT).to_owned());
                return DerivedState {
                    state_detail: detail,
                    ..decided(9, None)
                };
            }
        }
    }

    // Row 10: name the first of `status`, `worker_status` and the
    // rate-limit status that explains the fall-through.
    let why = if !status.is_some_and(|s| KNOWN_STATUS.contains(&s)) {
        cause("status", status)
    } else if !worker.is_none_or(|w| KNOWN_WORKER_STATUS.contains(&w)) {
        cause("worker_status", worker)
    } else if worker == Some("idle") && !rate_allowed {
        cause(RATE_LIMIT_STATUS_FIELD, rate_status)
    } else {
        // A listed status with an absent or unspecified worker that is not
        // `active` (e.g. `paused`): the worker status explains it.
        cause("worker_status", worker)
    };
    decided(10, why)
}

/// The state detail of rule 11, when the events read show the session still
/// on its own work.
fn own_work_detail(events: &EventFacts) -> Option<String> {
    if !events.open_background_tasks.is_empty() {
        let n = events.open_background_tasks.len();
        return Some(format!(
            "{OWN_WORK}: {n} background task{} running ({})",
            if n == 1 { "" } else { "s" },
            events.open_background_tasks.join("; ")
        ));
    }
    (events.final_report == Some(false)).then(|| format!("{OWN_WORK}: no final report yet"))
}

/// The state-detail prefix of rule 11.
pub const OWN_WORK: &str = "waiting-on-own-work";

/// The tool whose approval attaches a further repository to a session,
/// captured live on 2026-12-10 (spec § States, rule 3).
pub const ADD_REPO_TOOL: &str = "mcp__claude-code-remote__add_repo";

/// Whether a pending approval is the repository-attach approval (rule 3):
/// the [`ADD_REPO_TOOL`] approval, as captured live (any MCP server prefix:
/// a tool named `…__add_repo`); otherwise, for a wording not captured yet,
/// an approval whose tool name or request text mentions attaching a
/// repository or push access. This function is the one place that rule
/// lives.
pub fn is_repository_attach_approval(pending: &PendingAction) -> bool {
    let tool = pending.tool_name.as_deref().unwrap_or_default();
    if tool == ADD_REPO_TOOL || tool.ends_with("__add_repo") {
        return true;
    }
    let text = format!(
        "{} {}",
        pending.tool_name.as_deref().unwrap_or_default(),
        pending.request_text
    )
    .to_lowercase();
    let mentions_attach = (text.contains("attach") && text.contains("repo"))
        || text.contains("attach_repo")
        || text.contains("attachrepo");
    mentions_attach || text.contains("push access") || text.contains("push_access")
}

impl EventFacts {
    /// The newest `rate_limit_event` (highest `sequence_num`, else the last
    /// in the list) and the newest `can_use_tool` `control_request` that no
    /// later `control_response` or `control_cancel_request` with the same
    /// `request_id` answers. Other `control_request` subtypes (`initialize`,
    /// `set_permission_mode`, `register_repo_root`, …) are not approvals and
    /// are ignored, as are the answers to them.
    pub fn from_events(events: &[Event]) -> Self {
        // Sequence order when every event has one (a `desc` page reads
        // newest first); otherwise the list order as given.
        let mut ordered: Vec<&Event> = events.iter().collect();
        if ordered.iter().all(|e| e.sequence_num.is_some()) {
            ordered.sort_by_key(|e| e.sequence_num);
        }

        let mut facts = EventFacts::default();
        // task_id -> description, in start order.
        let mut tasks: Vec<(String, String)> = Vec::new();
        // Every unanswered `can_use_tool` request, oldest first, so answering
        // the newest one exposes an older one still open.
        let mut open: Vec<PendingControlRequest> = Vec::new();
        for event in ordered {
            match event.kind() {
                Some("rate_limit_event") => {
                    let info = event.payload.get("rate_limit_info").cloned().unwrap_or(Value::Null);
                    let status = info.get("status").and_then(Value::as_str).map(str::to_owned);
                    facts.latest_rate_limit = Some(RateLimitReading {
                        sequence_num: event.sequence_num,
                        status,
                        info,
                    });
                }
                Some("control_request") => {
                    let request = event.payload.get("request").unwrap_or(&Value::Null);
                    if request.get("subtype").and_then(Value::as_str) == Some("can_use_tool") {
                        open.push(control_request(event, request));
                    }
                }
                Some("system") => {
                    let payload = &event.payload;
                    let task = payload.get("task_id").and_then(Value::as_str);
                    match (payload.get("subtype").and_then(Value::as_str), task) {
                        (Some("task_started"), Some(task)) => {
                            let label = payload
                                .get("description")
                                .and_then(Value::as_str)
                                .filter(|d| !d.is_empty())
                                .unwrap_or(task);
                            tasks.push((task.to_owned(), label.to_owned()));
                        }
                        (Some("task_notification"), Some(task)) => {
                            tasks.retain(|(id, _)| id != task);
                        }
                        _ => {}
                    }
                }
                Some("assistant") => {
                    let blocks =
                        event.payload.pointer("/message/content").and_then(Value::as_array);
                    if let Some(blocks) = blocks {
                        let kind = |k: &str| {
                            blocks.iter().any(|b| b.get("type").and_then(Value::as_str) == Some(k))
                        };
                        if kind("tool_use") {
                            facts.final_report = Some(false);
                        } else if kind("text") {
                            facts.final_report = Some(true);
                        }
                    }
                }
                Some("control_response" | "control_cancel_request") => {
                    // A request without an id cannot be answered, so it
                    // stays open.
                    if let Some(answered) = answered_request_id(&event.payload) {
                        open.retain(|p| p.request_id.as_deref() != Some(answered));
                    }
                }
                _ => {}
            }
        }
        facts.pending_control_request = open.pop();
        facts.open_background_tasks = tasks.into_iter().map(|(_, label)| label).collect();
        facts
    }
}

/// Whether a tool runs a shell command (so its `input.command` is shown, and
/// an approval policy matches that command).
pub fn is_bash_like(tool: &str) -> bool {
    let lower = tool.to_ascii_lowercase();
    lower.contains("bash") || lower.contains("shell") || lower == "powershell"
}

fn control_request(event: &Event, request: &Value) -> PendingControlRequest {
    let tool_name = request.get("tool_name").and_then(Value::as_str).map(str::to_owned);
    let command = tool_name
        .as_deref()
        .filter(|t| is_bash_like(t))
        .and_then(|_| request.pointer("/input/command"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let request_id = event
        .payload
        .get("request_id")
        .or_else(|| request.get("request_id"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    PendingControlRequest {
        sequence_num: event.sequence_num,
        request_id,
        tool_name,
        command,
        request_text: text_outside_input(request),
        input: request.get("input").filter(|v| !v.is_null()).cloned(),
    }
}

fn answered_request_id(payload: &Value) -> Option<&str> {
    payload
        .pointer("/response/request_id")
        .or_else(|| payload.get("request_id"))
        .and_then(Value::as_str)
}

/// The string values of `value`, joined, skipping any `input` member (a
/// tool's input may mention anything).
fn text_outside_input(value: &Value) -> String {
    fn walk(value: &Value, out: &mut Vec<String>) {
        match value {
            Value::String(s) => out.push(s.clone()),
            Value::Array(items) => items.iter().for_each(|v| walk(v, out)),
            Value::Object(map) => map
                .iter()
                .filter(|(k, _)| k.as_str() != "input")
                .for_each(|(_, v)| walk(v, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(value, &mut out);
    out.join(" ")
}

fn pending_action(
    session: &Session,
    control: Option<&PendingControlRequest>,
) -> Option<PendingAction> {
    let details = session
        .external_metadata
        .pending_action
        .as_ref()
        .filter(|v| v.is_object())
        .or_else(|| session.requires_action_details.as_ref().filter(|v| v.is_object()))
        .or_else(|| {
            session
                .requires_action_details_list
                .as_ref()
                .and_then(|l| l.as_array())
                .and_then(|l| l.iter().find(|v| v.is_object()))
        });
    let field = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);

    let mut action = match details {
        Some(d) => PendingAction {
            tool_name: field(d, "tool_name"),
            request_id: field(d, "request_id"),
            command: d
                .pointer("/input/command")
                .and_then(Value::as_str)
                .filter(|_| field(d, "tool_name").is_some_and(|t| is_bash_like(&t)))
                .map(str::to_owned),
            request_text: text_outside_input(d),
            input: d.get("input").filter(|v| !v.is_null()).cloned(),
        },
        None => {
            let c = control?;
            return Some(PendingAction {
                tool_name: c.tool_name.clone(),
                request_id: c.request_id.clone(),
                command: c.command.clone(),
                request_text: c.request_text.clone(),
                input: c.input.clone(),
            });
        }
    };
    if let Some(c) = control {
        let same = match (&action.request_id, &c.request_id) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        };
        if same {
            action.request_id = action.request_id.or_else(|| c.request_id.clone());
            action.tool_name = action.tool_name.or_else(|| c.tool_name.clone());
            action.command = action.command.or_else(|| c.command.clone());
            action.input = action.input.or_else(|| c.input.clone());
            if !c.request_text.is_empty() {
                action.request_text = format!("{} {}", action.request_text, c.request_text);
            }
        }
    }
    Some(action)
}

/// `post_turn_summary.status_category`: the top-level summary of a single
/// read, else the one in `external_metadata` (the list's place for it).
fn status_category(session: &Session) -> Option<&str> {
    [
        session.post_turn_summary.as_ref(),
        session.external_metadata.post_turn_summary.as_ref(),
    ]
    .into_iter()
    .flatten()
    .find_map(|summary| {
        summary.get("status_category").and_then(Value::as_str).filter(|c| !c.is_empty())
    })
}

fn rate_limit_status<'a>(session: &'a Session, events: &'a EventFacts) -> Option<&'a str> {
    events.latest_rate_limit.as_ref().and_then(|r| r.status.as_deref()).or_else(|| {
        session
            .external_metadata
            .rate_limit_info
            .as_ref()
            .and_then(|i| i.get("status"))
            .and_then(Value::as_str)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_rule_has_a_state_and_states_serialise_kebab_case() {
        for rule in 1..=11 {
            assert!(CloudState::of_rule(rule).is_some());
        }
        assert_eq!(CloudState::of_rule(0), None);
        assert_eq!(CloudState::of_rule(12), None);
        for s in CloudState::ALL {
            assert_eq!(
                serde_json::to_value(s).unwrap(),
                Value::String(s.as_str().into())
            );
        }
    }

    #[test]
    fn repository_attach_classifier() {
        let p = |tool: &str, text: &str| PendingAction {
            tool_name: Some(tool.into()),
            request_text: text.into(),
            ..PendingAction::default()
        };
        assert!(is_repository_attach_approval(&p("AttachRepository", "")));
        assert!(is_repository_attach_approval(&p(
            "x",
            "Attach the repository with push access"
        )));
        assert!(is_repository_attach_approval(&p("x", "needs push access")));
        assert!(!is_repository_attach_approval(&p("Bash", "Run tests")));
        assert!(!is_repository_attach_approval(&p("Edit", "repo file")));
    }

    /// The attach approval as captured live (2026-12-10): a tool approval of
    /// `mcp__claude-code-remote__add_repo`, which makes the session
    /// `waiting-github`; `…__get_environment` is an ordinary approval.
    #[test]
    fn add_repo_tool_approval_is_waiting_github() {
        let p = |tool: &str| PendingAction {
            tool_name: Some(tool.into()),
            request_id: Some("req_1".into()),
            ..PendingAction::default()
        };
        assert!(is_repository_attach_approval(&p(ADD_REPO_TOOL)));
        assert!(is_repository_attach_approval(&p("mcp__other__add_repo")));
        assert!(!is_repository_attach_approval(&p(
            "mcp__claude-code-remote__get_environment"
        )));
        let session: Session = serde_json::from_value(serde_json::json!({
            "id": "session_01X", "status": "active", "worker_status": "requires_action",
            "external_metadata": {"pending_action": {"tool_name": ADD_REPO_TOOL, "request_id": "req_1"}}
        }))
        .unwrap();
        let derived = derive_state(&session, &EventFacts::default());
        assert_eq!(derived.state, CloudState::WaitingGithub);
        assert_eq!(
            derived.pending_action.unwrap().request_id.as_deref(),
            Some("req_1")
        );
    }
}
