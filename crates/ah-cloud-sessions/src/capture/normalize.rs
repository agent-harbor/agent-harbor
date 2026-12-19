// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `CloudEventNormalizer`: captured cloud events into the canonical
//! `ah_rest_api_contract::SessionEvent` stream
//! (`specs/Cloud-Session-Event-Capture.md` § Canonical `SessionEvent`
//! Mapping, CACP-AREQ1, CACP-AREQ4, CACP-D2).
//!
//! Every captured payload maps onto variants the union already has; this
//! module adds none and reorders none, so every existing `events.ahr` and
//! every older client keeps decoding (wire rule 3 of
//! `specs/Session-Events.md` § Wire compatibility of the SSZ union). Cloud
//! metadata that no variant has a field for (the transport tier, the
//! degraded cause, the provider's fine-grained status) travels in
//! `SessionActivityObservation`, whose payload is an extensible JSON
//! document.
//!
//! Timestamps: the canonical activity events carry Unix milliseconds (as
//! the REST store's own log events do); the badge attribution events carry
//! Unix seconds, as their contract documents.

use ah_rest_api_contract::{
    BadgeForgeKind, BadgePullRequestState, SessionActivityObservationEvent,
    SessionApprovalRequiredEvent, SessionAwaitingInputEvent, SessionDiffEvent, SessionErrorEvent,
    SessionEvent, SessionFileEditEvent, SessionFileReadEvent, SessionGitCommitAttributedEvent,
    SessionLogEvent, SessionLogLevel, SessionLoginRequiredEvent, SessionPlanEntry,
    SessionPlanEvent, SessionPullRequestAttributedEvent, SessionRateLimitWaitCompletedEvent,
    SessionStatus, SessionStatusEvent, SessionThoughtEvent, SessionToolResultEvent,
    SessionToolStatus, SessionToolUseEvent, SessionTurnCompleteEvent, SessionUserInputEvent,
    SessionWaitingForRateLimitResetEvent,
};
use serde_json::json;

use super::events::{
    CaptureTransportTier, CapturedCloudEvent, CapturedPayload, CapturedPullRequestState,
    CloudActivityStatus, DegradeCause, RateLimitPhase,
};

/// `SessionActivityObservation` names this module writes. Stable: the
/// WebUI's degraded-fidelity badge and the tests key off them.
pub mod observation {
    /// The remote session's status changed; payload carries the provider's
    /// fine-grained status and the transport tier.
    pub const STATUS: &str = "cloud.capture.status";
    /// Capture stepped down a tier (CACP-AREQ4, CACP-D4).
    pub const FIDELITY_DEGRADED: &str = "cloud.capture.fidelity_degraded";
    /// Capture promoted back to a higher tier.
    pub const FIDELITY_RESTORED: &str = "cloud.capture.fidelity_restored";
    /// A pending approval was answered.
    pub const APPROVAL_RESOLVED: &str = "cloud.capture.approval_resolved";
    /// The adapter saw an item it cannot classify.
    pub const UNRECOGNIZED: &str = "cloud.capture.unrecognized";
}

/// The `category` of an `ApprovalRequired` a cloud session's tool approval
/// opens.
pub const CLOUD_TOOL_APPROVAL_CATEGORY: &str = "cloud.tool_approval";

/// The `request` id the capture's login request carries:
/// `cloud-login:<service>:<external session id>`.
pub fn login_request_id(event: &CapturedCloudEvent) -> String {
    format!(
        "cloud-login:{}:{}",
        event.service, event.external_session_id
    )
}

/// Maps captured cloud events into canonical session events for one Agent
/// Harbor session.
#[derive(Clone, Debug)]
pub struct CloudEventNormalizer {
    session_id: String,
}

impl CloudEventNormalizer {
    /// A normalizer for the Agent Harbor session `session_id` (the id the
    /// attribution events carry).
    pub fn new(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
        }
    }

    /// The canonical events one captured event becomes, in emission order.
    /// Never empty: every payload is either mapped or reported as an
    /// observation.
    pub fn normalize(&self, event: &CapturedCloudEvent) -> Vec<SessionEvent> {
        let ts = event.timestamp_ms;
        let ts_secs = ts / 1000;
        let bytes = |s: &str| s.as_bytes().to_vec();
        match &event.payload {
            CapturedPayload::AssistantDelta { text }
            | CapturedPayload::AssistantMessage { text } => {
                vec![SessionEvent::Log(SessionLogEvent {
                    level: SessionLogLevel::Info,
                    message: bytes(text),
                    tool_execution_id: None,
                    timestamp: ts,
                })]
            }
            CapturedPayload::Thought { text } => vec![SessionEvent::Thought(SessionThoughtEvent {
                thought: bytes(text),
                reasoning: None,
                timestamp: ts,
            })],
            CapturedPayload::ToolStart {
                tool_call_id,
                name,
                args_json,
            } => vec![SessionEvent::ToolUse(SessionToolUseEvent {
                tool_name: bytes(name),
                tool_args: bytes(args_json),
                tool_execution_id: bytes(tool_call_id),
                status: SessionToolStatus::Started,
                timestamp: ts,
            })],
            CapturedPayload::ToolResult {
                tool_call_id,
                name,
                output,
                success,
                exit_code,
            } => vec![SessionEvent::ToolResult(SessionToolResultEvent {
                tool_name: bytes(name),
                tool_output: bytes(output),
                tool_execution_id: bytes(tool_call_id),
                status: if *success {
                    SessionToolStatus::Completed
                } else {
                    SessionToolStatus::Failed
                },
                exit_code: exit_code.unwrap_or(u32::MAX),
                output_metrics_json: None,
                pipeline_stages_json: None,
                timestamp: ts,
            })],
            CapturedPayload::FileRead {
                path,
                start_line,
                end_line,
            } => vec![SessionEvent::FileRead(SessionFileReadEvent {
                file_path: bytes(path),
                start_line: *start_line,
                end_line: *end_line,
                timestamp: ts,
            })],
            CapturedPayload::FileEdit {
                path,
                lines_added,
                lines_removed,
                description,
            } => vec![SessionEvent::FileEdit(SessionFileEditEvent {
                file_path: bytes(path),
                lines_added: usize::try_from(*lines_added).unwrap_or(usize::MAX),
                lines_removed: usize::try_from(*lines_removed).unwrap_or(usize::MAX),
                description: description.as_deref().map(bytes),
                timestamp: ts,
            })],
            CapturedPayload::Diff {
                path,
                tool_call_id,
                old_text,
                new_text,
            } => vec![SessionEvent::Diff(SessionDiffEvent {
                path: bytes(path),
                tool_execution_id: tool_call_id.as_deref().map(bytes),
                old_text: old_text.as_deref().map(bytes),
                new_text: new_text.as_deref().map(bytes),
                old_text_head: None,
                old_text_tail: None,
                new_text_head: None,
                new_text_tail: None,
                truncated: false,
                full_diff_url: None,
                timestamp: ts,
            })],
            CapturedPayload::Plan { entries, is_update } => {
                vec![SessionEvent::Plan(SessionPlanEvent {
                    entries: entries
                        .iter()
                        .map(|entry| SessionPlanEntry {
                            content: bytes(&entry.content),
                            priority: bytes(&entry.priority),
                            status: bytes(&entry.status),
                        })
                        .collect(),
                    is_update: *is_update,
                    timestamp: ts,
                })]
            }
            CapturedPayload::ApprovalRequested {
                request_id,
                tool_name,
                summary,
            } => {
                let request = bytes(request_id);
                let summary = if summary.is_empty() {
                    format!("approve {tool_name}")
                } else {
                    summary.clone()
                };
                vec![
                    SessionEvent::ApprovalRequired(SessionApprovalRequiredEvent {
                        request: request.clone(),
                        category: bytes(CLOUD_TOOL_APPROVAL_CATEGORY),
                        summary: bytes(&summary),
                        timestamp: ts,
                    }),
                    SessionEvent::SessionAwaitingInput(SessionAwaitingInputEvent {
                        request,
                        timestamp: ts,
                    }),
                ]
            }
            CapturedPayload::ApprovalResolved {
                request_id,
                approved,
            } => vec![self.observation(
                event,
                observation::APPROVAL_RESOLVED,
                json!({"requestId": request_id, "approved": approved}),
            )],
            CapturedPayload::StatusChanged { status } => vec![
                SessionEvent::Status(SessionStatusEvent {
                    status: session_status_of(*status),
                    timestamp: ts,
                }),
                self.observation(
                    event,
                    observation::STATUS,
                    json!({"status": status.as_str()}),
                ),
            ],
            CapturedPayload::RateLimit { phase, account } => match phase {
                RateLimitPhase::Waiting {
                    reset_at_ms,
                    limit_window,
                } => vec![SessionEvent::SessionWaitingForRateLimitReset(
                    SessionWaitingForRateLimitResetEvent {
                        account: bytes(account),
                        provider: Some(bytes(event.service.as_str())),
                        limit_window: limit_window.as_deref().map(bytes),
                        reset_at_ms: *reset_at_ms,
                        wait_seconds: reset_at_ms.saturating_sub(ts) / 1000,
                        // The remote session waits on its own; nothing here
                        // holds a request in flight.
                        mode: bytes("park_dormant"),
                        timestamp: ts,
                    },
                )],
                RateLimitPhase::Completed => vec![SessionEvent::SessionRateLimitWaitCompleted(
                    SessionRateLimitWaitCompletedEvent {
                        account: bytes(account),
                        outcome: bytes("resumed_same_account"),
                        timestamp: ts,
                    },
                )],
            },
            CapturedPayload::CommitAttributed {
                commit_sha,
                parent_shas,
                authored_at,
                lines_added,
                lines_removed,
                repo_fingerprint,
            } => vec![SessionEvent::SessionGitCommitAttributed(
                SessionGitCommitAttributedEvent {
                    session_id: bytes(&self.session_id),
                    repo_fingerprint: bytes(repo_fingerprint),
                    // A cloud session's project is its repository.
                    project_fingerprint: bytes(repo_fingerprint),
                    commit_sha: bytes(commit_sha),
                    parent_shas: parent_shas.iter().map(|sha| bytes(sha)).collect(),
                    authored_at: bytes(authored_at),
                    lines_added: *lines_added,
                    lines_removed: *lines_removed,
                    doc_lines_delta: 0,
                    timestamp: ts_secs,
                },
            )],
            CapturedPayload::PullRequestAttributed {
                pr_number,
                head_sha,
                state,
                repo_fingerprint,
            } => vec![SessionEvent::SessionPullRequestAttributed(
                SessionPullRequestAttributedEvent {
                    session_id: bytes(&self.session_id),
                    repo_fingerprint: bytes(repo_fingerprint),
                    // Every cloud coding service lands on GitHub.
                    forge_kind: BadgeForgeKind::Github,
                    pr_number: *pr_number,
                    head_sha: bytes(head_sha),
                    state: match state {
                        CapturedPullRequestState::Opened => BadgePullRequestState::Opened,
                        CapturedPullRequestState::Updated => BadgePullRequestState::Updated,
                        CapturedPullRequestState::Merged => BadgePullRequestState::Merged,
                    },
                    observed_at: bytes(&rfc3339_of_ms(ts)),
                    timestamp: ts_secs,
                },
            )],
            CapturedPayload::TurnComplete {
                stop_reason,
                input_tokens,
                output_tokens,
            } => vec![SessionEvent::TurnComplete(SessionTurnCompleteEvent {
                stop_reason: bytes(stop_reason),
                input_tokens: *input_tokens,
                output_tokens: *output_tokens,
                timestamp: ts,
            })],
            CapturedPayload::UserInput { text, author } => {
                vec![SessionEvent::UserInput(SessionUserInputEvent {
                    content: bytes(text),
                    input_type: bytes("text"),
                    user_id: None,
                    user_name: author.as_deref().map(bytes),
                    timestamp: ts,
                })]
            }
            CapturedPayload::Error { message } => vec![SessionEvent::Error(SessionErrorEvent {
                message: bytes(message),
                timestamp: ts,
            })],
            CapturedPayload::FidelityDegraded {
                from,
                to,
                cause,
                detail,
            } => {
                let mut events = vec![self.observation(
                    event,
                    observation::FIDELITY_DEGRADED,
                    json!({
                        "from": from.as_str(),
                        "to": to.map(CaptureTransportTier::as_str),
                        "cause": cause.as_str(),
                        "detail": detail,
                    }),
                )];
                if *cause == DegradeCause::AuthExpired {
                    events.push(SessionEvent::LoginRequired(SessionLoginRequiredEvent {
                        request: bytes(&login_request_id(event)),
                        provider: bytes(event.service.as_str()),
                        surface: Vec::new(),
                        timestamp: ts,
                    }));
                }
                events
            }
            CapturedPayload::FidelityRestored { from, to } => vec![self.observation(
                event,
                observation::FIDELITY_RESTORED,
                json!({"from": from.as_str(), "to": to.as_str()}),
            )],
            CapturedPayload::Unrecognized { provider_kind } => vec![self.observation(
                event,
                observation::UNRECOGNIZED,
                json!({"providerKind": provider_kind, "degraded": true}),
            )],
        }
    }

    /// A `SessionActivityObservation` carrying `fields` plus the capture's
    /// identity: service, external session, provider event id and the
    /// transport tier (CACP-AREQ4: every observation names its tier).
    fn observation(
        &self,
        event: &CapturedCloudEvent,
        name: &str,
        fields: serde_json::Value,
    ) -> SessionEvent {
        let mut payload = json!({
            "service": event.service.as_str(),
            "externalSessionId": event.external_session_id,
            "providerEventId": event.provider_event_id,
            "transportTier": event.transport_tier.as_str(),
        });
        if let (Some(target), serde_json::Value::Object(extra)) = (payload.as_object_mut(), fields)
        {
            target.extend(extra);
        }
        SessionEvent::SessionActivityObservation(SessionActivityObservationEvent {
            name: name.as_bytes().to_vec(),
            payload: payload.to_string().into_bytes(),
            timestamp: event.timestamp_ms,
        })
    }
}

/// The canonical status of a remote activity state. A remote session that
/// waits for a person (idle, an approval, a question) is still alive and
/// keeps its remote execution: it is `Running` here, and the observation
/// beside it carries the finer state.
pub fn session_status_of(status: CloudActivityStatus) -> SessionStatus {
    match status {
        CloudActivityStatus::Queued => SessionStatus::Queued,
        CloudActivityStatus::Running
        | CloudActivityStatus::Idle
        | CloudActivityStatus::WaitingApproval
        | CloudActivityStatus::WaitingInput => SessionStatus::Running,
        CloudActivityStatus::Completed => SessionStatus::Completed,
        CloudActivityStatus::Failed => SessionStatus::Failed,
        CloudActivityStatus::Cancelled => SessionStatus::Cancelled,
    }
}

fn rfc3339_of_ms(ms: u64) -> String {
    i64::try_from(ms)
        .ok()
        .and_then(chrono::DateTime::from_timestamp_millis)
        .map(|at| at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .unwrap_or_default()
}
