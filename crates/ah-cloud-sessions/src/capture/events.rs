// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The captured-event vocabulary of cloud session capture
//! (`specs/Cloud-Session-Event-Capture.md` § Single Observer & Attach
//! Registry, § Transport Tier Hierarchy & Fallback, § Cursor &
//! Deduplication).
//!
//! A [`CapturedCloudEvent`] is what a provider adapter (native API, browser
//! observer, PTY follower or coarse poller) yields, before credential
//! scrubbing ([`super::scrub`]) and before normalization into the canonical
//! `SessionEvent` stream ([`super::normalize`]). Every type here is plain
//! data with a stable JSON form, so the Electron automation host's
//! `observeSessionEvents` notifications and the daemon's cursor file speak
//! the same shapes.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::service::ServiceId;

/// How a session's activity is being captured, highest fidelity first
/// (CACP-AREQ4). The order of the variants is the fallback order: a capture
/// that loses a tier steps down to the next one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureTransportTier {
    /// The provider's structured API, gRPC, SSE or JSONL event stream.
    NativeApi,
    /// Network-frame interception or DOM observation of the provider's web
    /// UI through the Electron/CDP automation host.
    BrowserCdp,
    /// Structured diffing of a provider CLI's follow screen.
    PtyScreen,
    /// The `CloudService::poll` summary states only.
    CoarsePoll,
}

impl CaptureTransportTier {
    /// Every tier, highest fidelity first.
    pub const ALL: [CaptureTransportTier; 4] = [
        Self::NativeApi,
        Self::BrowserCdp,
        Self::PtyScreen,
        Self::CoarsePoll,
    ];

    /// The tier as the spec and the wire spell it.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NativeApi => "native_api",
            Self::BrowserCdp => "browser_cdp",
            Self::PtyScreen => "pty_screen",
            Self::CoarsePoll => "coarse_poll",
        }
    }
}

impl fmt::Display for CaptureTransportTier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Why a capture stepped down from one tier to a lower one (CACP-AREQ4,
/// CACP-D4). The names are the spec's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DegradeCause {
    /// The provider login (API token, browser cookies) expired or was
    /// refused (HTTP 401/403, a signed-out page).
    AuthExpired,
    /// The page no longer matches the site adapter's selectors or frame
    /// schema.
    SelectorDrift,
    /// The provider throttled the capture (HTTP 429).
    RateLimited,
    /// The tier's endpoint is unreachable or answered a server error.
    EndpointUnavailable,
    /// Any other failure of the tier.
    Other,
}

impl DegradeCause {
    /// The cause as the wire spells it.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AuthExpired => "auth_expired",
            Self::SelectorDrift => "selector_drift",
            Self::RateLimited => "rate_limited",
            Self::EndpointUnavailable => "endpoint_unavailable",
            Self::Other => "other",
        }
    }
}

/// The remote session's coarse activity state, as a `StatusChanged` event
/// reports it. Finer than [`crate::state`]'s task states only where capture
/// can see more (waiting for input vs. waiting for an approval).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloudActivityStatus {
    /// Accepted by the provider, not yet running.
    Queued,
    /// The remote agent is working.
    Running,
    /// The remote agent finished its turn and waits for a follow-up.
    Idle,
    /// The remote agent waits for a tool approval.
    WaitingApproval,
    /// The remote agent asked a question and waits for an answer.
    WaitingInput,
    /// The remote session completed.
    Completed,
    /// The remote session failed.
    Failed,
    /// The remote session was cancelled.
    Cancelled,
}

impl CloudActivityStatus {
    /// The status as the wire spells it.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Idle => "idle",
            Self::WaitingApproval => "waiting_approval",
            Self::WaitingInput => "waiting_input",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// Whether no further activity follows this status.
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

/// One entry of a captured plan.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapturedPlanEntry {
    /// The step's text.
    pub content: String,
    /// `pending`, `in_progress` or `completed`.
    pub status: String,
    /// `high`, `medium` or `low`; `medium` when the provider names none.
    #[serde(default = "default_priority")]
    pub priority: String,
}

fn default_priority() -> String {
    "medium".to_string()
}

/// Which side of a rate-limit wait a `RateLimit` event reports.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub enum RateLimitPhase {
    /// The remote session waits for a usage limit to reset.
    Waiting {
        /// The reset time, Unix milliseconds.
        reset_at_ms: u64,
        /// The limit window (`5h`, `7d`, …), when the provider names it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit_window: Option<String>,
    },
    /// The wait ended and the remote session resumed.
    Completed,
}

/// The state a pull request attribution reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapturedPullRequestState {
    /// The remote session opened the request.
    Opened,
    /// The remote session updated the request.
    Updated,
    /// The request was merged.
    Merged,
}

/// What one captured event says. The variants are the spec's payload enum
/// (§ Single Observer & Attach Registry) plus `FidelityRestored` (the tier
/// promotion of § Transport Tier Hierarchy & Fallback) and `Unrecognized`
/// (an item an adapter saw but cannot classify, reported rather than
/// guessed: CACP-AREQ4 forbids fabricated tool calls).
///
/// The JSON form is internally tagged by `kind`; an unknown `kind` is a
/// deserialization error, never a silently chosen variant. Unknown fields of
/// a known kind are ignored, so a newer adapter's additions do not stop an
/// older daemon from capturing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CapturedPayload {
    /// A streamed fragment of the assistant's reply.
    AssistantDelta { text: String },
    /// A complete assistant message.
    AssistantMessage { text: String },
    /// Reasoning / thinking text.
    Thought { text: String },
    /// A tool call started.
    ToolStart {
        tool_call_id: String,
        name: String,
        /// The call's arguments as a JSON document in text.
        #[serde(default)]
        args_json: String,
    },
    /// A tool call finished.
    ToolResult {
        tool_call_id: String,
        name: String,
        #[serde(default)]
        output: String,
        success: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<u32>,
    },
    /// The remote agent read a file.
    FileRead {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start_line: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        end_line: Option<u32>,
    },
    /// The remote agent edited a file.
    FileEdit {
        path: String,
        #[serde(default)]
        lines_added: u64,
        #[serde(default)]
        lines_removed: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
    },
    /// A file's before/after text.
    Diff {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_call_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        old_text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        new_text: Option<String>,
    },
    /// The remote agent's plan, whole.
    Plan {
        entries: Vec<CapturedPlanEntry>,
        #[serde(default)]
        is_update: bool,
    },
    /// The remote agent waits for a tool approval.
    ApprovalRequested {
        request_id: String,
        tool_name: String,
        /// One line saying what approving does.
        summary: String,
    },
    /// A pending approval was answered (here or elsewhere).
    ApprovalResolved { request_id: String, approved: bool },
    /// The remote session's coarse status changed.
    StatusChanged { status: CloudActivityStatus },
    /// A usage-limit wait started or ended.
    RateLimit {
        #[serde(flatten)]
        phase: RateLimitPhase,
        /// The account label the limit applies to (never a credential).
        #[serde(default)]
        account: String,
    },
    /// The remote session created a commit.
    CommitAttributed {
        commit_sha: String,
        #[serde(default)]
        parent_shas: Vec<String>,
        /// RFC 3339.
        #[serde(default)]
        authored_at: String,
        #[serde(default)]
        lines_added: u64,
        #[serde(default)]
        lines_removed: u64,
        /// The blinded repository fingerprint, when the adapter computed it.
        #[serde(default)]
        repo_fingerprint: String,
    },
    /// The remote session opened, updated or merged a pull request.
    PullRequestAttributed {
        pr_number: u64,
        #[serde(default)]
        head_sha: String,
        state: CapturedPullRequestState,
        #[serde(default)]
        repo_fingerprint: String,
    },
    /// A model turn ended.
    TurnComplete {
        stop_reason: String,
        #[serde(default)]
        input_tokens: u64,
        #[serde(default)]
        output_tokens: u64,
    },
    /// A person's message to the remote session.
    UserInput {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        author: Option<String>,
    },
    /// The provider reported an error.
    Error { message: String },
    /// Capture stepped down from `from` to `to` (CACP-AREQ4). `to` is `None`
    /// when no lower tier is left and capture stops.
    FidelityDegraded {
        from: CaptureTransportTier,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to: Option<CaptureTransportTier>,
        cause: DegradeCause,
        /// A short diagnostic (scrubbed like every other payload).
        #[serde(default)]
        detail: String,
    },
    /// Capture promoted back from `from` to the higher tier `to`.
    FidelityRestored {
        from: CaptureTransportTier,
        to: CaptureTransportTier,
    },
    /// An item the adapter saw but cannot classify. Reported as a degraded
    /// observation; never mapped to a tool call.
    Unrecognized {
        /// The provider's own kind name for the item.
        provider_kind: String,
    },
}

impl CapturedPayload {
    /// The payload's `kind` as the wire spells it.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::AssistantDelta { .. } => "assistant_delta",
            Self::AssistantMessage { .. } => "assistant_message",
            Self::Thought { .. } => "thought",
            Self::ToolStart { .. } => "tool_start",
            Self::ToolResult { .. } => "tool_result",
            Self::FileRead { .. } => "file_read",
            Self::FileEdit { .. } => "file_edit",
            Self::Diff { .. } => "diff",
            Self::Plan { .. } => "plan",
            Self::ApprovalRequested { .. } => "approval_requested",
            Self::ApprovalResolved { .. } => "approval_resolved",
            Self::StatusChanged { .. } => "status_changed",
            Self::RateLimit { .. } => "rate_limit",
            Self::CommitAttributed { .. } => "commit_attributed",
            Self::PullRequestAttributed { .. } => "pull_request_attributed",
            Self::TurnComplete { .. } => "turn_complete",
            Self::UserInput { .. } => "user_input",
            Self::Error { .. } => "error",
            Self::FidelityDegraded { .. } => "fidelity_degraded",
            Self::FidelityRestored { .. } => "fidelity_restored",
            Self::Unrecognized { .. } => "unrecognized",
        }
    }
}

/// One captured event of one remote session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapturedCloudEvent {
    /// The provider.
    pub service: ServiceId,
    /// The provider's own session id (never a URL: [`super::AttachSpec`]
    /// resolves URLs to ids before capture starts).
    pub external_session_id: String,
    /// The provider's stable id for this event. An adapter whose source has
    /// none synthesizes a deterministic one ([`synthesized_event_id`]).
    pub provider_event_id: String,
    /// The provider's ordering of the event within the session, when it has
    /// one (a page offset, an item index); capture advances its high-water
    /// cursor with it.
    pub seq: u64,
    /// When the provider says the event happened, Unix milliseconds.
    pub timestamp_ms: u64,
    /// The tier that captured it.
    pub transport_tier: CaptureTransportTier,
    /// What it says.
    pub payload: CapturedPayload,
}

impl CapturedCloudEvent {
    /// The idempotence key of CACP-AREQ5:
    /// `(service, external_session_id, provider_event_id)`.
    pub fn dedup_key(&self) -> DedupKey {
        DedupKey {
            service: self.service,
            external_session_id: self.external_session_id.clone(),
            provider_event_id: self.provider_event_id.clone(),
        }
    }
}

/// See [`CapturedCloudEvent::dedup_key`].
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DedupKey {
    pub service: ServiceId,
    pub external_session_id: String,
    pub provider_event_id: String,
}

/// The deterministic id of an event whose source carries none (a DOM-scraped
/// delta): `(turn_index, item_index, event_kind, sha256(payload))`, as the
/// spec's § Cursor & Deduplication defines it. The same item observed twice
/// gets the same id, so a re-attach drops it.
pub fn synthesized_event_id(turn_index: u64, item_index: u64, payload: &CapturedPayload) -> String {
    use sha2::{Digest, Sha256};
    let canonical = serde_json::to_vec(payload).unwrap_or_default();
    let digest = Sha256::digest(&canonical);
    format!(
        "syn:{turn_index}:{item_index}:{}:{}",
        payload.kind(),
        hex::encode(&digest[..12])
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiers_are_ordered_by_fidelity() {
        let mut sorted = CaptureTransportTier::ALL;
        sorted.sort();
        assert_eq!(sorted, CaptureTransportTier::ALL);
        assert_eq!(
            serde_json::to_string(&CaptureTransportTier::BrowserCdp).unwrap(),
            "\"browser_cdp\""
        );
    }

    #[test]
    fn unknown_payload_kind_is_refused() {
        let err = serde_json::from_str::<CapturedPayload>(r#"{"kind":"tool_magic","name":"x"}"#)
            .unwrap_err();
        assert!(err.to_string().contains("tool_magic"), "{err}");
    }

    #[test]
    fn payload_kind_matches_serde_tag() {
        let samples = [
            CapturedPayload::Thought { text: "t".into() },
            CapturedPayload::RateLimit {
                phase: RateLimitPhase::Completed,
                account: "a".into(),
            },
            CapturedPayload::Unrecognized {
                provider_kind: "x".into(),
            },
        ];
        for payload in samples {
            let json = serde_json::to_value(&payload).unwrap();
            assert_eq!(json["kind"], payload.kind());
            let back: CapturedPayload = serde_json::from_value(json).unwrap();
            assert_eq!(back, payload);
        }
    }

    #[test]
    fn synthesized_ids_are_deterministic_and_content_bound() {
        let a = CapturedPayload::AssistantDelta { text: "hi".into() };
        let b = CapturedPayload::AssistantDelta { text: "ho".into() };
        assert_eq!(
            synthesized_event_id(1, 2, &a),
            synthesized_event_id(1, 2, &a)
        );
        assert_ne!(
            synthesized_event_id(1, 2, &a),
            synthesized_event_id(1, 2, &b)
        );
        assert_ne!(
            synthesized_event_id(1, 2, &a),
            synthesized_event_id(1, 3, &a)
        );
    }
}
