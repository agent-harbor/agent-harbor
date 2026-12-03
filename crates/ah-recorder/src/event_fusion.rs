// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Event Fusion Buffer
//!
//! The core correlation engine that fuses events from multiple asynchronous
//! sources (LLM proxy, command trace shim, session watcher) and produces
//! correlated snapshot + session event records for writing to AHR files.
//!
//! # Architecture
//!
//! Events arrive from three sources in unpredictable order:
//!
//! 1. **LLM proxy** — `register_expected_event(tool_use_id, tool_name)` —
//!    earliest signal that a tool call is coming.
//! 2. **Shim / Hook** — `register_snapshot_with_metadata(...)` (or the
//!    metadata-free `register_snapshot(...)` compatibility wrapper) — indicates
//!    a filesystem snapshot was taken.
//! 3. **Session watcher** — `register_session_event(tool_use_id, kind_tag, payload)` —
//!    the observed event content parsed from the agent's session file.
//!
//! When both a snapshot and a session event are available for the same
//! `tool_use_id`, the buffer emits them together as a correlated pair
//! (`RecSnapshot` + `RecAgentEvent`). Non-filesystem events (thinking,
//! messages) are emitted immediately without waiting for snapshots.
//!
//! # Snapshot Trigger Policy
//!
//! - When `hooks_available` is true, only `Hook` triggers create snapshots.
//!   `Shim` triggers are recorded for output capture but do not create snapshots.
//! - When `hooks_available` is false, `Shim` triggers create snapshots.
//!
//! # OpenTelemetry spans
//!
//! The buffer sees every snapshot the recorder registers, so it is where a
//! traced command is bracketed by its CoW snapshots: with a
//! [`RecorderTelemetry`] attached ([`EventFusionBuffer::attach_telemetry`]),
//! each registered snapshot becomes the post-command snapshot of the
//! commands that ended since the previous one (whose `ah.command_exec` spans
//! are then emitted) and the pre-command snapshot of the commands that start
//! after it (`specs/OpenTelemetry-Observability-Export.md` § "Session,
//! Campaign, Command, and Snapshot Spans").

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use tracing::{debug, warn};

use crate::format::{EVENT_TAG_TOOL_EXECUTION, RecAgentEvent, RecSnapshot, Record};
use crate::telemetry::RecorderTelemetry;
use crate::writer::now_ns;

/// Source of a snapshot trigger.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotTriggerSource {
    /// Agent hook called `ah agent fs snapshot` (authoritative for hook-based agents).
    Hook,
    /// Command trace shim detected top-level process exit or file close.
    Shim,
}

/// A pending snapshot waiting for session event correlation.
#[derive(Debug)]
struct PendingSnapshot {
    snapshot_id: u64,
    pty_byte_offset: u64,
    /// Label assigned by the snapshot producer. Protocol ToolResult labels
    /// carry placement semantics used when an AHR is replayed, so fusion must
    /// not replace them with a derived tool name or tool-use ID.
    label: Option<String>,
    /// Expected-event index already resolved by the snapshot producer.
    /// Preserve it across fusion; the proxy registry is only a fallback for
    /// producers that did not supply an explicit association.
    expected_event_idx: Option<u32>,
    #[allow(dead_code)]
    trigger_source: SnapshotTriggerSource,
    received_at: Instant,
}

/// A pending session event waiting for snapshot correlation.
#[derive(Debug)]
struct PendingSessionEvent {
    event_kind_tag: u8,
    payload: Vec<u8>,
    #[allow(dead_code)]
    tool_use_id: Option<String>,
    /// Whether this event is expected to have a corresponding snapshot.
    #[allow(dead_code)]
    expects_snapshot: bool,
    received_at: Instant,
    /// Later events of the same tool call (its result, for one) that arrived
    /// while this one waited. They are written right after it, in arrival
    /// order, so the call is never preceded by its own result (the
    /// monotonic-ordering rule of `specs/AHR-Event-Fusion.md` § "Non-Filesystem
    /// Events").
    followers: Vec<HeldEvent>,
}

/// An event held behind a pending event of the same tool call.
#[derive(Debug)]
struct HeldEvent {
    event_kind_tag: u8,
    payload: Vec<u8>,
}

/// Configuration for the [`EventFusionBuffer`].
#[derive(Debug, Clone)]
pub struct FusionConfig {
    /// Maximum time to wait for the other side of a correlation before
    /// flushing the available side alone.
    pub correlation_timeout: Duration,
    /// Path to the workspace root — only file edits within this path
    /// trigger snapshots.
    pub workspace_root: PathBuf,
    /// Whether hooks are available (if true, shim signals don't trigger snapshots).
    pub hooks_available: bool,
}

impl Default for FusionConfig {
    fn default() -> Self {
        Self {
            correlation_timeout: Duration::from_secs(5),
            workspace_root: PathBuf::from("."),
            hooks_available: false,
        }
    }
}

/// Information about an expected event registered from the LLM proxy.
#[derive(Debug)]
struct ExpectedEventInfo {
    tool_name: String,
    event_index: u32,
    /// When the proxy registered this expected event. Used to apply the
    /// correlation timeout before an unconsumed expected event is emitted as a
    /// synthetic tool-use event.
    received_at: Instant,
    /// Whether a session watcher (or snapshot correlation) produced a
    /// tool-execution record for this `tool_use_id`. When true, the AHR already
    /// carries the tool call, so the proxy's expected event MUST NOT be emitted
    /// again (no double-emit for session-file / ACP agents).
    consumed: bool,
}

/// Output from a flush operation — records to write to AHR.
#[derive(Debug)]
pub struct FusionOutput {
    pub records: Vec<Record>,
}

impl FusionOutput {
    fn empty() -> Self {
        Self {
            records: Vec::new(),
        }
    }

    /// Returns true if this output contains no records.
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }
}

/// Fuses events from multiple asynchronous sources into a correlated
/// AHR event stream.
///
/// # Architecture
///
/// The buffer receives events from three sources:
///
/// 1. LLM proxy -> `register_expected_event(tool_use_id, tool_name)`
/// 2. Shim/Hook -> `register_snapshot_with_metadata(...)` or `register_snapshot(...)`
/// 3. Session watcher -> `register_session_event(tool_use_id, kind_tag, payload)`
///
/// When both a snapshot and session event are available for the same
/// `tool_use_id`, the buffer writes both records to the AHR writer
/// in a single flush. Events without filesystem side effects (thinking,
/// messages) are written immediately.
///
/// # Snapshot Trigger Policy
///
/// - When `hooks_available` is true: only `Hook` triggers create snapshots.
///   `Shim` triggers are recorded for output capture but don't create snapshots.
/// - When `hooks_available` is false: `Shim` triggers create snapshots.
/// - Only file modifications within `workspace_root` trigger snapshots.
///
/// # Ordering
///
/// The snapshot and session event may arrive in either order. The buffer
/// holds whichever arrives first and flushes when the second arrives.
/// A configurable timeout ensures events don't wait indefinitely.
pub struct EventFusionBuffer {
    config: FusionConfig,

    /// Expected events from LLM proxy, keyed by tool_use_id.
    expected_events: HashMap<String, ExpectedEventInfo>,

    /// Pending snapshots waiting for their session event counterpart.
    pending_snapshots: HashMap<String, PendingSnapshot>,

    /// Pending session events waiting for their snapshot counterpart.
    pending_session_events: HashMap<String, PendingSessionEvent>,

    /// Next event index for RecAgentEvent records.
    next_event_idx: u32,

    /// Next snapshot ID for auto-triggered snapshots.
    #[allow(dead_code)]
    next_snapshot_id: u64,

    /// The session's span bridge, when attached: told of every registered
    /// snapshot so command spans carry their pre/post snapshot ids.
    telemetry: Option<RecorderTelemetry>,
}

impl EventFusionBuffer {
    /// Create a new fusion buffer with the given configuration.
    pub fn new(config: FusionConfig) -> Self {
        Self {
            config,
            expected_events: HashMap::new(),
            pending_snapshots: HashMap::new(),
            pending_session_events: HashMap::new(),
            next_event_idx: 0,
            next_snapshot_id: 0,
            telemetry: None,
        }
    }

    /// Attach the session's span bridge: from now on every snapshot this
    /// buffer registers brackets the traced commands
    /// ([`RecorderTelemetry::snapshot_registered`]), and timed-out flushes
    /// also emit commands whose post snapshot never came
    /// ([`RecorderTelemetry::expire_commands`]).
    pub fn attach_telemetry(&mut self, telemetry: RecorderTelemetry) {
        self.telemetry = Some(telemetry);
    }

    /// Allocate the next event index.
    fn allocate_event_idx(&mut self) -> u32 {
        let idx = self.next_event_idx;
        self.next_event_idx += 1;
        idx
    }

    /// Register an expected event from the LLM proxy.
    ///
    /// Called when the proxy intercepts a `tool_use` block in an LLM response.
    /// This is the earliest signal that a tool call is coming and allows us to
    /// pre-allocate an event index for later correlation.
    pub fn register_expected_event(
        &mut self,
        tool_use_id: &str,
        tool_name: &str,
        event_index: u32,
    ) {
        debug!(
            tool_use_id,
            tool_name, event_index, "Registering expected event from LLM proxy"
        );
        self.expected_events.insert(
            tool_use_id.to_owned(),
            ExpectedEventInfo {
                tool_name: tool_name.to_owned(),
                event_index,
                received_at: Instant::now(),
                consumed: false,
            },
        );
    }

    /// Mark the expected event for `tool_use_id` as consumed, if one is
    /// registered. Called whenever a session-watcher (or ACP) event for the same
    /// `tool_use_id` is registered: the AHR already carries the tool call from
    /// that authoritative source, so the proxy's expected event must not be
    /// re-emitted as a synthetic tool-use event at flush time.
    fn mark_expected_consumed(&mut self, tool_use_id: &str) {
        if let Some(info) = self.expected_events.get_mut(tool_use_id) {
            info.consumed = true;
        }
    }

    /// Build the `RecAgentEvent` payload for a proxy-observed tool call.
    ///
    /// The payload is a JSON-serialized `SessionEvent::ToolUse` — byte-identical
    /// in shape to the tool-execution events the session-file watcher feeds
    /// through `register_session_event` — so the recorder's AHR reader
    /// (`reconstruct_session_events`) decodes it as a `ToolUse` event and
    /// `extract_ahr_tool_use_names` reads its `tool_name` the same way.
    fn tool_use_payload(tool_name: &str, tool_use_id: &str) -> Vec<u8> {
        let event = ah_rest_api_contract::SessionEvent::tool_use(
            tool_name.to_owned(),
            "{}".to_owned(),
            tool_use_id.to_owned(),
            ah_rest_api_contract::SessionToolStatus::Started,
            now_ns() / 1_000_000,
        );
        serde_json::to_vec(&event).unwrap_or_else(|_| b"{}".to_vec())
    }

    /// Emit a tool-use `RecAgentEvent` for every expected event that was never
    /// consumed by a session-watcher / ACP tool event.
    ///
    /// This is the proxy → AHR tool-boundary bridge required by
    /// `specs/AHR-Event-Fusion.md`: for a non-ACP agent with no native
    /// session watcher (gemini/qwen/copilot), the LLM proxy is the only observer
    /// of the tool call, and its expected event must become an AHR tool-boundary
    /// event rather than being dropped. Entries are drained in `event_index`
    /// order so the emitted tool sequence preserves the order the proxy observed
    /// the calls. When `only_timed_out` is set, only expected events older than
    /// the correlation timeout are emitted, so a session event that is merely
    /// slow still gets the chance to consume its expected event first.
    fn drain_unconsumed_expected_events(&mut self, only_timed_out: bool) -> Vec<Record> {
        let now = Instant::now();
        let timeout = self.config.correlation_timeout;

        let mut ready: Vec<(String, u32)> = self
            .expected_events
            .iter()
            .filter(|(_, info)| !info.consumed)
            .filter(|(_, info)| !only_timed_out || now.duration_since(info.received_at) >= timeout)
            .map(|(key, info)| (key.clone(), info.event_index))
            .collect();
        ready.sort_by_key(|(_, event_index)| *event_index);

        let mut records = Vec::new();
        for (key, _) in ready {
            if let Some(info) = self.expected_events.remove(&key) {
                debug!(
                    tool_use_id = %key,
                    tool_name = %info.tool_name,
                    "Emitting synthetic tool-use event for unconsumed proxy expected event"
                );
                let observed_idx = self.allocate_event_idx();
                let payload = Self::tool_use_payload(&info.tool_name, &key);
                records.push(Record::AgentEvent(RecAgentEvent::new(
                    now_ns(),
                    observed_idx,
                    EVENT_TAG_TOOL_EXECUTION,
                    payload,
                )));
            }
        }
        records
    }

    /// Register a metadata-free snapshot trigger from a hook or command trace shim.
    ///
    /// Returns [`FusionOutput`] with records to write if correlation completes
    /// (i.e., a pending session event was already waiting for this tool_use_id).
    /// Labels and expected-event indices use the legacy derived fallbacks; use
    /// [`Self::register_snapshot_with_metadata`] when the producer has already
    /// resolved either value.
    pub fn register_snapshot(
        &mut self,
        tool_use_id: &str,
        snapshot_id: u64,
        pty_byte_offset: u64,
        source: SnapshotTriggerSource,
    ) -> FusionOutput {
        self.register_snapshot_with_metadata(
            tool_use_id,
            snapshot_id,
            pty_byte_offset,
            source,
            None,
            None,
        )
    }

    /// Register a snapshot while preserving metadata already resolved by its
    /// producer.
    ///
    /// Snapshot labels are behavioral data: replay uses labels such as
    /// `shim-tool-result-*` to place indicators at protocol tool boundaries.
    /// Likewise, an explicit expected-event index is authoritative. Fusion
    /// retains both values for correlated and orphaned snapshots, deriving a
    /// label or index from its expected-event registry only when the producer
    /// omitted that field.
    pub fn register_snapshot_with_metadata(
        &mut self,
        tool_use_id: &str,
        snapshot_id: u64,
        pty_byte_offset: u64,
        source: SnapshotTriggerSource,
        label: Option<&str>,
        expected_event_idx: Option<u32>,
    ) -> FusionOutput {
        // When hooks are available, shim signals don't create snapshots.
        if self.config.hooks_available && source == SnapshotTriggerSource::Shim {
            debug!(
                tool_use_id,
                ?source,
                "Ignoring shim snapshot trigger (hooks available)"
            );
            return FusionOutput::empty();
        }

        // Snapshot association for the command spans: this snapshot exists
        // now, whichever session event it is later paired with. Id 0 is a
        // pending snapshot whose id is not known yet, and names nothing.
        if snapshot_id != 0 {
            if let Some(telemetry) = &self.telemetry {
                telemetry.snapshot_registered(snapshot_id);
            }
        }

        let snapshot = PendingSnapshot {
            snapshot_id,
            pty_byte_offset,
            label: label.map(ToOwned::to_owned),
            expected_event_idx,
            trigger_source: source,
            received_at: Instant::now(),
        };

        debug!(
            tool_use_id,
            snapshot_id,
            pty_byte_offset,
            ?source,
            "Registering snapshot"
        );

        // Check if a pending session event exists for this tool_use_id.
        if let Some(pending_event) = self.pending_session_events.remove(tool_use_id) {
            debug!(
                tool_use_id,
                "Snapshot arrived — matching pending session event found, flushing correlated pair"
            );
            return self.flush_correlated(tool_use_id, snapshot, pending_event);
        }

        // No matching session event yet — buffer the snapshot.
        self.pending_snapshots.insert(tool_use_id.to_owned(), snapshot);

        FusionOutput::empty()
    }

    /// Whether an event of the tool call `tool_use_id` waits in the buffer, so
    /// a later event registered under that id is held behind it.
    pub fn is_holding(&self, tool_use_id: &str) -> bool {
        self.pending_session_events.contains_key(tool_use_id)
    }

    /// Register a session file event from the session watcher.
    ///
    /// For tool executions (`expects_snapshot=true`), the event is buffered until
    /// a matching snapshot arrives. For non-filesystem events (thinking, messages),
    /// the event is written immediately, unless an earlier event of the same tool
    /// call is still buffered: then it is held and written right after that one.
    ///
    /// Returns [`FusionOutput`] with records to write.
    pub fn register_session_event(
        &mut self,
        tool_use_id: Option<&str>,
        event_kind_tag: u8,
        payload: Vec<u8>,
        expects_snapshot: bool,
    ) -> FusionOutput {
        // An authoritative session-watcher / ACP event for this tool_use_id means
        // the AHR already carries the tool call from that source. Mark the proxy's
        // expected event consumed so it is NOT re-emitted as a synthetic tool-use
        // event at flush time (no double-emit for session-file / ACP agents).
        if let Some(id) = tool_use_id {
            self.mark_expected_consumed(id);
        }

        // A later event of a call that still waits for its snapshot (the call's
        // result, typically: an agent writes it as soon as the tool returns,
        // before the snapshot is registered) must not be written ahead of the
        // call (`specs/AHR-Event-Fusion.md` § "Non-Filesystem Events", the
        // monotonic-ordering rule). Hold it behind the call.
        if let Some(pending) = tool_use_id.and_then(|id| self.pending_session_events.get_mut(id)) {
            debug!(
                ?tool_use_id,
                event_kind_tag, "Holding a session event behind its pending tool call"
            );
            pending.followers.push(HeldEvent {
                event_kind_tag,
                payload,
            });
            return FusionOutput::empty();
        }

        // Non-filesystem events are emitted immediately.
        if !expects_snapshot {
            let event_idx = self.allocate_event_idx();
            debug!(
                ?tool_use_id,
                event_kind_tag, event_idx, "Immediate flush for non-snapshot event"
            );
            let record = Record::AgentEvent(RecAgentEvent::new(
                now_ns(),
                event_idx,
                event_kind_tag,
                payload,
            ));
            return FusionOutput {
                records: vec![record],
            };
        }

        let tool_use_id = match tool_use_id {
            Some(id) => id,
            None => {
                // A snapshot-expecting event without a tool_use_id cannot be
                // correlated. Flush it immediately as best-effort.
                warn!(
                    "Session event expects snapshot but has no tool_use_id; flushing immediately"
                );
                let event_idx = self.allocate_event_idx();
                let record = Record::AgentEvent(RecAgentEvent::new(
                    now_ns(),
                    event_idx,
                    event_kind_tag,
                    payload,
                ));
                return FusionOutput {
                    records: vec![record],
                };
            }
        };

        debug!(
            tool_use_id,
            event_kind_tag, "Registering session event (expects snapshot)"
        );

        // Check if a pending snapshot exists for this tool_use_id.
        if let Some(pending_snap) = self.pending_snapshots.remove(tool_use_id) {
            debug!(
                tool_use_id,
                "Session event arrived — matching pending snapshot found, flushing correlated pair"
            );
            let pending_event = PendingSessionEvent {
                event_kind_tag,
                payload,
                tool_use_id: Some(tool_use_id.to_owned()),
                expects_snapshot: true,
                received_at: Instant::now(),
                followers: Vec::new(),
            };
            return self.flush_correlated(tool_use_id, pending_snap, pending_event);
        }

        // No matching snapshot yet — buffer the session event.
        self.pending_session_events.insert(
            tool_use_id.to_owned(),
            PendingSessionEvent {
                event_kind_tag,
                payload,
                tool_use_id: Some(tool_use_id.to_owned()),
                expects_snapshot: true,
                received_at: Instant::now(),
                followers: Vec::new(),
            },
        );

        FusionOutput::empty()
    }

    /// Check for timed-out pending items and flush them.
    ///
    /// Should be called periodically (e.g., every second). Items that have been
    /// waiting longer than [`FusionConfig::correlation_timeout`] are flushed
    /// alone — a snapshot without its session event, or a session event without
    /// its snapshot.
    pub fn flush_timed_out(&mut self) -> FusionOutput {
        let now = Instant::now();
        let timeout = self.config.correlation_timeout;
        let mut records = Vec::new();

        // Collect timed-out snapshot keys.
        let timed_out_snap_keys: Vec<String> = self
            .pending_snapshots
            .iter()
            .filter(|(_, snap)| now.duration_since(snap.received_at) >= timeout)
            .map(|(k, _)| k.clone())
            .collect();

        for key in timed_out_snap_keys {
            if let Some(snap) = self.pending_snapshots.remove(&key) {
                warn!(
                    tool_use_id = %key,
                    snapshot_id = snap.snapshot_id,
                    "Flushing timed-out snapshot without session event"
                );
                let expected_idx =
                    snap.expected_event_idx.or_else(|| self.lookup_expected_event_idx(&key));
                let observed_idx = self.allocate_event_idx();
                let label = snap.label.unwrap_or_else(|| format!("timeout-orphan-{key}"));
                records.push(Record::Snapshot(RecSnapshot::new(
                    now_ns(),
                    snap.snapshot_id,
                    snap.pty_byte_offset,
                    expected_idx,
                    observed_idx,
                    label,
                )));
            }
        }

        // Collect timed-out session event keys.
        let timed_out_event_keys: Vec<String> = self
            .pending_session_events
            .iter()
            .filter(|(_, ev)| now.duration_since(ev.received_at) >= timeout)
            .map(|(k, _)| k.clone())
            .collect();

        for key in timed_out_event_keys {
            if let Some(ev) = self.pending_session_events.remove(&key) {
                warn!(
                    tool_use_id = %key,
                    event_kind_tag = ev.event_kind_tag,
                    "Flushing timed-out session event without snapshot"
                );
                let event_idx = self.allocate_event_idx();
                records.push(Record::AgentEvent(RecAgentEvent::new(
                    now_ns(),
                    event_idx,
                    ev.event_kind_tag,
                    ev.payload,
                )));
                self.push_held_events(&mut records, ev.followers);
            }
        }

        // Emit a tool-use event for every proxy expected event that has waited
        // past the correlation timeout without a session watcher consuming it.
        records.extend(self.drain_unconsumed_expected_events(true));

        // A command that ended a correlation timeout ago without a snapshot
        // will not get one (hook-driven or snapshot-less launches): emit its
        // span without a post-command snapshot.
        if let Some(telemetry) = &self.telemetry {
            telemetry.expire_commands(timeout);
        }

        FusionOutput { records }
    }

    /// Flush all remaining pending items (called at session end).
    ///
    /// Every buffered snapshot and session event is emitted, regardless of
    /// whether their counterpart arrived.
    pub fn flush_all(&mut self) -> FusionOutput {
        let mut records = Vec::new();

        // Drain all pending snapshots.
        let snap_keys: Vec<String> = self.pending_snapshots.keys().cloned().collect();
        for key in snap_keys {
            if let Some(snap) = self.pending_snapshots.remove(&key) {
                debug!(
                    tool_use_id = %key,
                    snapshot_id = snap.snapshot_id,
                    "Flushing remaining snapshot at session end"
                );
                let expected_idx =
                    snap.expected_event_idx.or_else(|| self.lookup_expected_event_idx(&key));
                let observed_idx = self.allocate_event_idx();
                let label = snap.label.unwrap_or_else(|| format!("session-end-{key}"));
                records.push(Record::Snapshot(RecSnapshot::new(
                    now_ns(),
                    snap.snapshot_id,
                    snap.pty_byte_offset,
                    expected_idx,
                    observed_idx,
                    label,
                )));
            }
        }

        // Drain all pending session events.
        let event_keys: Vec<String> = self.pending_session_events.keys().cloned().collect();
        for key in event_keys {
            if let Some(ev) = self.pending_session_events.remove(&key) {
                debug!(
                    tool_use_id = %key,
                    event_kind_tag = ev.event_kind_tag,
                    "Flushing remaining session event at session end"
                );
                let event_idx = self.allocate_event_idx();
                records.push(Record::AgentEvent(RecAgentEvent::new(
                    now_ns(),
                    event_idx,
                    ev.event_kind_tag,
                    ev.payload,
                )));
                self.push_held_events(&mut records, ev.followers);
            }
        }

        // Emit a tool-use event for every proxy expected event that no session
        // watcher / ACP source ever consumed. For a non-ACP agent without a
        // native session watcher (gemini/qwen/copilot) the proxy is the sole
        // tool-boundary observer, so this is what carries its tool calls into
        // the AHR at session end.
        records.extend(self.drain_unconsumed_expected_events(false));

        FusionOutput { records }
    }

    /// Look up the expected event index for a tool_use_id, if one was registered.
    fn lookup_expected_event_idx(&self, tool_use_id: &str) -> Option<u32> {
        self.expected_events.get(tool_use_id).map(|info| info.event_index)
    }

    /// Produce correlated RecSnapshot + RecAgentEvent records for a matched pair.
    fn flush_correlated(
        &mut self,
        tool_use_id: &str,
        snapshot: PendingSnapshot,
        pending_event: PendingSessionEvent,
    ) -> FusionOutput {
        let ts = now_ns();
        let expected_idx = snapshot
            .expected_event_idx
            .or_else(|| self.lookup_expected_event_idx(tool_use_id));
        let event_idx = self.allocate_event_idx();

        let label = snapshot.label.unwrap_or_else(|| {
            self.expected_events
                .get(tool_use_id)
                .map(|info| info.tool_name.clone())
                .unwrap_or_else(|| tool_use_id.to_owned())
        });

        let snapshot_record = Record::Snapshot(RecSnapshot::new(
            ts,
            snapshot.snapshot_id,
            snapshot.pty_byte_offset,
            expected_idx,
            event_idx,
            label,
        ));

        let event_record = Record::AgentEvent(RecAgentEvent::new(
            ts,
            event_idx,
            pending_event.event_kind_tag,
            pending_event.payload,
        ));

        let mut records = vec![snapshot_record, event_record];
        self.push_held_events(&mut records, pending_event.followers);
        FusionOutput { records }
    }

    /// Append the events held behind a pending event, in the order they
    /// arrived, right after it was written.
    fn push_held_events(&mut self, records: &mut Vec<Record>, held: Vec<HeldEvent>) {
        for event in held {
            let event_idx = self.allocate_event_idx();
            records.push(Record::AgentEvent(RecAgentEvent::new(
                now_ns(),
                event_idx,
                event.event_kind_tag,
                event.payload,
            )));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::SNAPSHOT_NO_EXPECTED_EVENT;
    use crate::format::{
        EVENT_TAG_AGENT_MESSAGE, EVENT_TAG_TOOL_EXECUTION, EVENT_TAG_USER_MESSAGE,
    };

    fn default_config() -> FusionConfig {
        FusionConfig {
            correlation_timeout: Duration::from_millis(100),
            ..FusionConfig::default()
        }
    }

    /// Decode the tool names carried by tool-execution `RecAgentEvent` records
    /// whose payload is a JSON `SessionEvent::ToolUse` (the shape emitted for
    /// unconsumed proxy expected events). Reads them exactly the way the e2e
    /// agreement test's `extract_ahr_tool_use_names` does after reconstructing
    /// the AHR, so these unit tests assert against the same contract.
    fn tool_use_names(records: &[Record]) -> Vec<String> {
        records
            .iter()
            .filter_map(|record| match record {
                Record::AgentEvent(ev) if ev.event_kind_tag == EVENT_TAG_TOOL_EXECUTION => {
                    match serde_json::from_slice::<ah_rest_api_contract::SessionEvent>(&ev.payload)
                    {
                        Ok(ah_rest_api_contract::SessionEvent::ToolUse(tu)) => {
                            String::from_utf8(tu.tool_name).ok()
                        }
                        _ => None,
                    }
                }
                _ => None,
            })
            .collect()
    }

    /// Non-snapshot events (thinking, messages) are emitted immediately.
    #[test]
    fn test_immediate_flush_for_non_snapshot_events() {
        let mut buf = EventFusionBuffer::new(default_config());

        let output = buf.register_session_event(
            Some("msg-1"),
            EVENT_TAG_AGENT_MESSAGE,
            b"hello".to_vec(),
            false,
        );

        assert_eq!(output.records.len(), 1);
        match &output.records[0] {
            Record::AgentEvent(ev) => {
                assert_eq!(ev.event_kind_tag, EVENT_TAG_AGENT_MESSAGE);
                assert_eq!(ev.payload, b"hello");
                assert_eq!(ev.event_idx, 0);
            }
            other => panic!("Expected AgentEvent, got {:?}", other),
        }

        // Second immediate event gets next index.
        let output2 =
            buf.register_session_event(None, EVENT_TAG_USER_MESSAGE, b"world".to_vec(), false);
        assert_eq!(output2.records.len(), 1);
        match &output2.records[0] {
            Record::AgentEvent(ev) => {
                assert_eq!(ev.event_idx, 1);
            }
            other => panic!("Expected AgentEvent, got {:?}", other),
        }
    }

    /// Producer metadata survives correlation when the snapshot arrives first.
    #[test]
    fn test_correlated_flush_snapshot_first() {
        let mut buf = EventFusionBuffer::new(default_config());

        // Deliberately register conflicting fallback metadata. The producer's
        // protocol label and explicit index are authoritative.
        buf.register_expected_event("tool-1", "derived-bash", 10);

        // Snapshot arrives first — should be buffered.
        let output = buf.register_snapshot_with_metadata(
            "tool-1",
            42,
            1000,
            SnapshotTriggerSource::Hook,
            Some("shim-tool-result-function_call_output:tool-1"),
            Some(41),
        );
        assert!(output.records.is_empty());

        // Session event arrives — should flush both.
        let output = buf.register_session_event(
            Some("tool-1"),
            EVENT_TAG_TOOL_EXECUTION,
            b"ls -la".to_vec(),
            true,
        );

        assert_eq!(output.records.len(), 2);

        // First record should be the snapshot.
        match &output.records[0] {
            Record::Snapshot(snap) => {
                assert_eq!(snap.snapshot_id, 42);
                assert_eq!(snap.anchor_byte, 1000);
                assert_eq!(snap.expected_event_idx, 41);
                assert_eq!(snap.label, "shim-tool-result-function_call_output:tool-1");
            }
            other => panic!("Expected Snapshot, got {:?}", other),
        }

        // Second record should be the agent event.
        match &output.records[1] {
            Record::AgentEvent(ev) => {
                assert_eq!(ev.event_kind_tag, EVENT_TAG_TOOL_EXECUTION);
                assert_eq!(ev.payload, b"ls -la");
            }
            other => panic!("Expected AgentEvent, got {:?}", other),
        }
    }

    /// The payloads of the `RecAgentEvent` records, in written order, with
    /// their event indices.
    fn agent_event_payloads(records: &[Record]) -> Vec<(u32, Vec<u8>)> {
        records
            .iter()
            .filter_map(|record| match record {
                Record::AgentEvent(ev) => Some((ev.event_idx, ev.payload.clone())),
                _ => None,
            })
            .collect()
    }

    /// A tool call's result that arrives while the call waits for its snapshot
    /// is written after the call, never ahead of it, however the call is
    /// released: by its snapshot, by the correlation timeout or at session end
    /// (`specs/AHR-Event-Fusion.md` § "Non-Filesystem Events", the
    /// monotonic-ordering rule). An agent writes the result as soon as the
    /// tool returns, which can be before the recorder registers the snapshot.
    #[test]
    fn test_a_tool_result_is_never_written_ahead_of_its_pending_call() {
        enum Release {
            Snapshot,
            Timeout,
            SessionEnd,
        }
        for release in [Release::Snapshot, Release::Timeout, Release::SessionEnd] {
            let mut buf = EventFusionBuffer::new(FusionConfig {
                correlation_timeout: Duration::from_millis(10),
                ..FusionConfig::default()
            });
            let call = buf.register_session_event(
                Some("call-1"),
                EVENT_TAG_TOOL_EXECUTION,
                b"tool_use".to_vec(),
                true,
            );
            assert!(call.records.is_empty(), "the call waits for its snapshot");
            let result = buf.register_session_event(
                Some("call-1"),
                EVENT_TAG_TOOL_EXECUTION,
                b"tool_result".to_vec(),
                false,
            );
            assert!(
                result.records.is_empty(),
                "the result is held behind its pending call: {:?}",
                result.records
            );
            // An event of another call is not held.
            let other = buf.register_session_event(
                Some("other"),
                EVENT_TAG_AGENT_MESSAGE,
                b"other".to_vec(),
                false,
            );
            assert_eq!(other.records.len(), 1);

            let output = match release {
                Release::Snapshot => {
                    let output =
                        buf.register_snapshot("call-1", 7, 70, SnapshotTriggerSource::Hook);
                    assert!(
                        matches!(&output.records[0], Record::Snapshot(snap) if snap.snapshot_id == 7),
                        "the call is still correlated with its snapshot: {:?}",
                        output.records
                    );
                    output
                }
                Release::Timeout => {
                    std::thread::sleep(Duration::from_millis(20));
                    buf.flush_timed_out()
                }
                Release::SessionEnd => buf.flush_all(),
            };
            let written = agent_event_payloads(&output.records);
            assert_eq!(
                written.iter().map(|(_, payload)| payload.as_slice()).collect::<Vec<_>>(),
                vec![b"tool_use".as_slice(), b"tool_result".as_slice()],
                "the call, then its result"
            );
            assert!(
                written[0].0 < written[1].0,
                "event indices follow the written order: {written:?}"
            );
            assert!(buf.flush_all().records.is_empty(), "nothing is left held");
        }
    }

    /// Producer metadata survives correlation when the session event arrives first.
    #[test]
    fn test_correlated_flush_session_event_first() {
        let mut buf = EventFusionBuffer::new(default_config());

        // Deliberately register conflicting fallback metadata. The producer's
        // protocol label and explicit index are authoritative.
        buf.register_expected_event("tool-2", "derived-write-file", 5);

        // Session event arrives first — should be buffered.
        let output = buf.register_session_event(
            Some("tool-2"),
            EVENT_TAG_TOOL_EXECUTION,
            b"write foo.txt".to_vec(),
            true,
        );
        assert!(output.records.is_empty());

        // Snapshot arrives — should flush both.
        let output = buf.register_snapshot_with_metadata(
            "tool-2",
            99,
            2000,
            SnapshotTriggerSource::Hook,
            Some("shim-tool-result-function_call_output:tool-2"),
            Some(43),
        );

        assert_eq!(output.records.len(), 2);

        match &output.records[0] {
            Record::Snapshot(snap) => {
                assert_eq!(snap.snapshot_id, 99);
                assert_eq!(snap.anchor_byte, 2000);
                assert_eq!(snap.expected_event_idx, 43);
                assert_eq!(snap.label, "shim-tool-result-function_call_output:tool-2");
            }
            other => panic!("Expected Snapshot, got {:?}", other),
        }

        match &output.records[1] {
            Record::AgentEvent(ev) => {
                assert_eq!(ev.event_kind_tag, EVENT_TAG_TOOL_EXECUTION);
                assert_eq!(ev.payload, b"write foo.txt");
            }
            other => panic!("Expected AgentEvent, got {:?}", other),
        }
    }

    /// Fusion derives each metadata field independently when only one is absent.
    #[test]
    fn test_correlated_flush_derives_only_missing_metadata() {
        let mut buf = EventFusionBuffer::new(default_config());

        buf.register_expected_event("label-only", "derived-label-only", 61);
        buf.register_session_event(
            Some("label-only"),
            EVENT_TAG_TOOL_EXECUTION,
            b"label-only-event".to_vec(),
            true,
        );
        let label_only = buf.register_snapshot_with_metadata(
            "label-only",
            101,
            3000,
            SnapshotTriggerSource::Hook,
            Some("shim-tool-result-function_call_output:label-only"),
            None,
        );
        match &label_only.records[0] {
            Record::Snapshot(snapshot) => {
                assert_eq!(snapshot.expected_event_idx, 61);
                assert_eq!(
                    snapshot.label,
                    "shim-tool-result-function_call_output:label-only"
                );
            }
            other => panic!("Expected Snapshot, got {other:?}"),
        }

        buf.register_expected_event("index-only", "derived-index-only", 62);
        buf.register_session_event(
            Some("index-only"),
            EVENT_TAG_TOOL_EXECUTION,
            b"index-only-event".to_vec(),
            true,
        );
        let index_only = buf.register_snapshot_with_metadata(
            "index-only",
            102,
            4000,
            SnapshotTriggerSource::Hook,
            None,
            Some(63),
        );
        match &index_only.records[0] {
            Record::Snapshot(snapshot) => {
                assert_eq!(snapshot.expected_event_idx, 63);
                assert_eq!(snapshot.label, "derived-index-only");
            }
            other => panic!("Expected Snapshot, got {other:?}"),
        }
    }

    #[test]
    fn test_grok_expected_event_ids_correlate_with_session_file_events() {
        let mut buf = EventFusionBuffer::new(default_config());

        buf.register_expected_event("grok-write-strings", "write", 7);
        let output = buf.register_session_event(
            Some("grok-write-strings"),
            EVENT_TAG_TOOL_EXECUTION,
            br#"{"type":"tool_result","tool_call_id":"grok-write-strings"}"#.to_vec(),
            true,
        );
        assert!(output.records.is_empty());

        let output =
            buf.register_snapshot("grok-write-strings", 123, 4096, SnapshotTriggerSource::Shim);

        assert_eq!(output.records.len(), 2);
        match &output.records[0] {
            Record::Snapshot(snap) => {
                assert_eq!(snap.snapshot_id, 123);
                assert_eq!(snap.anchor_byte, 4096);
                assert_eq!(snap.expected_event_idx, 7);
                assert_eq!(snap.label, "write");
            }
            other => panic!("Expected Snapshot, got {:?}", other),
        }
        match &output.records[1] {
            Record::AgentEvent(event) => {
                assert_eq!(event.event_kind_tag, EVENT_TAG_TOOL_EXECUTION);
                assert_eq!(
                    event.payload,
                    br#"{"type":"tool_result","tool_call_id":"grok-write-strings"}"#
                );
            }
            other => panic!("Expected AgentEvent, got {:?}", other),
        }
    }

    /// Timed-out pending items are flushed alone.
    #[test]
    fn test_timeout_flush_orphaned_items() {
        let config = FusionConfig {
            correlation_timeout: Duration::from_millis(10),
            ..FusionConfig::default()
        };
        let mut buf = EventFusionBuffer::new(config);

        // Register a snapshot with no matching session event. Conflicting
        // registry metadata proves the producer values survive timeout.
        buf.register_expected_event("orphan-snap", "derived-orphan", 12);
        let output = buf.register_snapshot_with_metadata(
            "orphan-snap",
            1,
            500,
            SnapshotTriggerSource::Hook,
            Some("shim-tool-result-function_call_output:orphan-snap"),
            Some(53),
        );
        assert!(output.records.is_empty());

        // A producer that supplies no metadata retains the legacy orphan
        // label and derives the expected index from the registry.
        buf.register_expected_event("legacy-orphan-snap", "derived-legacy-orphan", 17);
        let output =
            buf.register_snapshot("legacy-orphan-snap", 2, 600, SnapshotTriggerSource::Hook);
        assert!(output.records.is_empty());

        // Register a session event with no matching snapshot.
        let output = buf.register_session_event(
            Some("orphan-event"),
            EVENT_TAG_TOOL_EXECUTION,
            b"orphan".to_vec(),
            true,
        );
        assert!(output.records.is_empty());

        // Wait for timeout.
        std::thread::sleep(Duration::from_millis(20));

        let output = buf.flush_timed_out();
        // 2 orphaned snapshots + 1 orphaned session event + 2 synthetic tool-use
        // events for the two unconsumed, timed-out proxy expected events.
        assert_eq!(output.records.len(), 5);

        // The two unconsumed expected events are emitted as tool-use events,
        // ordered by their proxy event_index (12 before 17).
        assert_eq!(
            tool_use_names(&output.records),
            vec![
                "derived-orphan".to_string(),
                "derived-legacy-orphan".to_string()
            ]
        );

        // Both snapshots and the agent event are present; HashMap order is not stable.
        let snapshot = output.records.iter().find_map(|record| match record {
            Record::Snapshot(snapshot) if snapshot.snapshot_id == 1 => Some(snapshot),
            _ => None,
        });
        let legacy_snapshot = output.records.iter().find_map(|record| match record {
            Record::Snapshot(snapshot) if snapshot.snapshot_id == 2 => Some(snapshot),
            _ => None,
        });
        let has_event = output.records.iter().any(|r| matches!(r, Record::AgentEvent(_)));
        let snapshot = snapshot.expect("Should contain orphaned snapshot");
        assert_eq!(snapshot.snapshot_id, 1);
        assert_eq!(snapshot.anchor_byte, 500);
        assert_eq!(snapshot.expected_event_idx, 53);
        assert_eq!(
            snapshot.label,
            "shim-tool-result-function_call_output:orphan-snap"
        );
        let legacy_snapshot = legacy_snapshot.expect("Should contain legacy orphaned snapshot");
        assert_eq!(legacy_snapshot.anchor_byte, 600);
        assert_eq!(legacy_snapshot.expected_event_idx, 17);
        assert_eq!(legacy_snapshot.label, "timeout-orphan-legacy-orphan-snap");
        assert!(has_event, "Should contain orphaned session event");
    }

    /// Shim signals are ignored when hooks are available.
    #[test]
    fn test_hook_priority_shim_ignored() {
        let config = FusionConfig {
            hooks_available: true,
            ..default_config()
        };
        let mut buf = EventFusionBuffer::new(config);

        // Shim snapshot should be ignored.
        let output = buf.register_snapshot("tool-3", 10, 100, SnapshotTriggerSource::Shim);
        assert!(output.records.is_empty());

        // Session event should be buffered (no snapshot to match).
        let output = buf.register_session_event(
            Some("tool-3"),
            EVENT_TAG_TOOL_EXECUTION,
            b"data".to_vec(),
            true,
        );
        assert!(output.records.is_empty());

        // Hook snapshot should work.
        let output = buf.register_snapshot("tool-3", 10, 100, SnapshotTriggerSource::Hook);
        assert_eq!(output.records.len(), 2);
    }

    /// Shim signals create snapshots when hooks are NOT available.
    #[test]
    fn test_shim_creates_snapshot_without_hooks() {
        let config = FusionConfig {
            hooks_available: false,
            ..default_config()
        };
        let mut buf = EventFusionBuffer::new(config);

        // Session event first.
        let output = buf.register_session_event(
            Some("tool-4"),
            EVENT_TAG_TOOL_EXECUTION,
            b"cmd".to_vec(),
            true,
        );
        assert!(output.records.is_empty());

        // Shim snapshot should correlate.
        let output = buf.register_snapshot("tool-4", 20, 300, SnapshotTriggerSource::Shim);
        assert_eq!(output.records.len(), 2);
    }

    /// flush_all emits everything remaining at session end.
    #[test]
    fn test_flush_all_at_session_end() {
        let mut buf = EventFusionBuffer::new(default_config());

        // Buffer a snapshot and a session event for different tool_use_ids.
        buf.register_expected_event("snap-only", "derived-session-end", 14);
        buf.register_snapshot_with_metadata(
            "snap-only",
            1,
            100,
            SnapshotTriggerSource::Hook,
            Some("shim-tool-result-function_call_output:snap-only"),
            Some(59),
        );
        // Metadata-free producers retain the legacy session-end fallback.
        buf.register_expected_event("legacy-snap-only", "derived-session-end-legacy", 19);
        buf.register_snapshot("legacy-snap-only", 2, 200, SnapshotTriggerSource::Hook);
        buf.register_session_event(
            Some("event-only"),
            EVENT_TAG_TOOL_EXECUTION,
            b"leftover".to_vec(),
            true,
        );

        let output = buf.flush_all();
        // 2 orphaned snapshots + 1 leftover session event + 2 synthetic tool-use
        // events for the two unconsumed proxy expected events.
        assert_eq!(output.records.len(), 5);

        // The two unconsumed expected events become tool-use events, ordered by
        // their proxy event_index (14 before 19).
        assert_eq!(
            tool_use_names(&output.records),
            vec![
                "derived-session-end".to_string(),
                "derived-session-end-legacy".to_string()
            ]
        );

        let snapshot = output.records.iter().find_map(|record| match record {
            Record::Snapshot(snapshot) if snapshot.snapshot_id == 1 => Some(snapshot),
            _ => None,
        });
        let legacy_snapshot = output.records.iter().find_map(|record| match record {
            Record::Snapshot(snapshot) if snapshot.snapshot_id == 2 => Some(snapshot),
            _ => None,
        });
        let has_event = output.records.iter().any(|r| matches!(r, Record::AgentEvent(_)));
        let snapshot = snapshot.expect("session-end flush should contain snapshot");
        assert_eq!(snapshot.snapshot_id, 1);
        assert_eq!(snapshot.anchor_byte, 100);
        assert_eq!(snapshot.expected_event_idx, 59);
        assert_eq!(
            snapshot.label,
            "shim-tool-result-function_call_output:snap-only"
        );
        let legacy_snapshot = legacy_snapshot.expect("session-end flush should contain fallback");
        assert_eq!(legacy_snapshot.anchor_byte, 200);
        assert_eq!(legacy_snapshot.expected_event_idx, 19);
        assert_eq!(legacy_snapshot.label, "session-end-legacy-snap-only");
        assert!(has_event);

        // After flush_all, buffers should be empty.
        let output2 = buf.flush_all();
        assert!(output2.records.is_empty());
    }

    /// Multiple pending events with different tool_use_ids correlate independently.
    #[test]
    fn test_multiple_independent_correlations() {
        let mut buf = EventFusionBuffer::new(default_config());

        buf.register_expected_event("a", "bash", 0);
        buf.register_expected_event("b", "write_file", 1);
        buf.register_expected_event("c", "read_file", 2);

        // Register snapshots for a and c.
        buf.register_snapshot("a", 10, 100, SnapshotTriggerSource::Hook);
        buf.register_snapshot("c", 30, 300, SnapshotTriggerSource::Hook);

        // Register session event for b.
        buf.register_session_event(Some("b"), EVENT_TAG_TOOL_EXECUTION, b"write".to_vec(), true);

        // Now complete: session event for a (should flush a).
        let output_a = buf.register_session_event(
            Some("a"),
            EVENT_TAG_TOOL_EXECUTION,
            b"bash-cmd".to_vec(),
            true,
        );
        assert_eq!(output_a.records.len(), 2);

        // Complete: snapshot for b (should flush b).
        let output_b = buf.register_snapshot("b", 20, 200, SnapshotTriggerSource::Hook);
        assert_eq!(output_b.records.len(), 2);

        // Complete: session event for c (should flush c).
        let output_c =
            buf.register_session_event(Some("c"), EVENT_TAG_TOOL_EXECUTION, b"read".to_vec(), true);
        assert_eq!(output_c.records.len(), 2);

        // Nothing pending now.
        let final_output = buf.flush_all();
        assert!(final_output.records.is_empty());
    }

    /// Correlated pair without a prior expected event uses tool_use_id as label
    /// and SNAPSHOT_NO_EXPECTED_EVENT as the expected index.
    #[test]
    fn test_correlated_without_expected_event() {
        let mut buf = EventFusionBuffer::new(default_config());

        // No register_expected_event call.
        buf.register_snapshot("unknown-tool", 50, 500, SnapshotTriggerSource::Hook);
        let output = buf.register_session_event(
            Some("unknown-tool"),
            EVENT_TAG_TOOL_EXECUTION,
            b"mystery".to_vec(),
            true,
        );

        assert_eq!(output.records.len(), 2);
        match &output.records[0] {
            Record::Snapshot(snap) => {
                assert_eq!(snap.expected_event_idx, SNAPSHOT_NO_EXPECTED_EVENT);
                assert_eq!(snap.label, "unknown-tool");
            }
            other => panic!("Expected Snapshot, got {:?}", other),
        }
    }

    /// Session event that expects a snapshot but has no tool_use_id is flushed immediately.
    #[test]
    fn test_snapshot_expecting_event_without_tool_use_id() {
        let mut buf = EventFusionBuffer::new(default_config());

        let output =
            buf.register_session_event(None, EVENT_TAG_TOOL_EXECUTION, b"no-id".to_vec(), true);

        assert_eq!(output.records.len(), 1);
        match &output.records[0] {
            Record::AgentEvent(ev) => {
                assert_eq!(ev.payload, b"no-id");
            }
            other => panic!("Expected AgentEvent, got {:?}", other),
        }
    }

    /// Items that have not timed out are not flushed by flush_timed_out.
    #[test]
    fn test_non_timed_out_items_kept() {
        let config = FusionConfig {
            correlation_timeout: Duration::from_secs(60),
            ..FusionConfig::default()
        };
        let mut buf = EventFusionBuffer::new(config);

        buf.register_snapshot("pending", 1, 100, SnapshotTriggerSource::Hook);
        buf.register_session_event(
            Some("pending2"),
            EVENT_TAG_TOOL_EXECUTION,
            b"waiting".to_vec(),
            true,
        );

        let output = buf.flush_timed_out();
        assert!(output.records.is_empty(), "Nothing should have timed out");

        // Items should still be available for correlation.
        let output = buf.register_session_event(
            Some("pending"),
            EVENT_TAG_TOOL_EXECUTION,
            b"matched".to_vec(),
            true,
        );
        assert_eq!(output.records.len(), 2);
    }

    /// Proxy → AHR bridge: an unmatched expected event alone (a non-ACP agent
    /// with no native session watcher, e.g. gemini) becomes exactly one tool-use
    /// `RecAgentEvent` at session end, carrying the proxy-observed tool name.
    #[test]
    fn test_unmatched_expected_event_emits_tool_use_on_flush() {
        let mut buf = EventFusionBuffer::new(default_config());

        // The proxy observed the tool call, but no session watcher / ACP source
        // ever reported it (no register_session_event, no snapshot).
        buf.register_expected_event("gemini-write-1", "write_file", 0);

        let output = buf.flush_all();

        assert_eq!(
            output.records.len(),
            1,
            "an unconsumed expected event must produce one tool-use event"
        );
        match &output.records[0] {
            Record::AgentEvent(ev) => {
                assert_eq!(ev.event_kind_tag, EVENT_TAG_TOOL_EXECUTION);
                let event =
                    serde_json::from_slice::<ah_rest_api_contract::SessionEvent>(&ev.payload)
                        .expect("payload is a JSON SessionEvent");
                match event {
                    ah_rest_api_contract::SessionEvent::ToolUse(tu) => {
                        assert_eq!(String::from_utf8(tu.tool_name).unwrap(), "write_file");
                        assert_eq!(
                            String::from_utf8(tu.tool_execution_id).unwrap(),
                            "gemini-write-1"
                        );
                    }
                    other => panic!("expected ToolUse SessionEvent, got {other:?}"),
                }
            }
            other => panic!("expected AgentEvent, got {other:?}"),
        }

        // Buffers are drained: a second flush emits nothing.
        assert!(buf.flush_all().records.is_empty());
    }

    /// No double-emit guard: an expected event followed by a matching session
    /// watcher event yields exactly ONE tool-use event (from the session
    /// watcher), never a second synthetic one from the proxy expected event.
    /// This is what keeps claude/codex/opencode/goose from double-counting tools.
    #[test]
    fn test_expected_event_consumed_by_session_event_is_not_double_emitted() {
        let mut buf = EventFusionBuffer::new(default_config());

        // Proxy signals the tool call first (earliest signal).
        buf.register_expected_event("toolu_abc", "write_file", 0);

        // The session watcher then reports the same tool call. With no snapshot
        // it buffers (expects_snapshot=true) but marks the expected event
        // consumed.
        let immediate = buf.register_session_event(
            Some("toolu_abc"),
            EVENT_TAG_TOOL_EXECUTION,
            br#"{"type":"tool_use","tool_name":"write_file","tool_args":"{}","tool_execution_id":"toolu_abc","status":"started","timestamp":0}"#.to_vec(),
            true,
        );
        assert!(immediate.records.is_empty(), "buffered awaiting snapshot");

        let output = buf.flush_all();

        // Exactly one tool-execution event: the session watcher's. The proxy's
        // expected event was consumed and MUST NOT be emitted a second time.
        let tool_execution_events = output
            .records
            .iter()
            .filter(|r| matches!(r, Record::AgentEvent(ev) if ev.event_kind_tag == EVENT_TAG_TOOL_EXECUTION))
            .count();
        assert_eq!(
            tool_execution_events, 1,
            "consumed expected event must not produce a second synthetic tool-use event"
        );
    }

    /// Ordering: multiple unconsumed expected events are emitted in the proxy's
    /// observed order (`event_index`), regardless of registration order.
    #[test]
    fn test_unconsumed_expected_events_preserve_event_index_order() {
        let mut buf = EventFusionBuffer::new(default_config());

        // Register out of order; event_index encodes the true observation order.
        buf.register_expected_event("id-c", "run_command", 2);
        buf.register_expected_event("id-a", "read_file", 0);
        buf.register_expected_event("id-b", "write_file", 1);

        let output = buf.flush_all();

        assert_eq!(
            tool_use_names(&output.records),
            vec![
                "read_file".to_string(),
                "write_file".to_string(),
                "run_command".to_string()
            ],
            "synthetic tool-use events must follow proxy event_index order"
        );
    }
}

#[cfg(test)]
mod otel_verification {
    //! OpenTelemetry-Observability-Export M3 verification: the recorder's
    //! `ah.session` → `ah.turn` → `ah.command_exec` trace with its snapshot
    //! association, as an OTLP collector receives it.
    //!
    //! Mocks, and why: the only stand-in is the in-process OTLP/HTTP
    //! collector (`ah_otel::test_support::OtlpHttpReceiver`). The assertions
    //! are about what a collector actually receives — the decoded spans and
    //! the raw request bytes the real exporter sent over a real socket (the
    //! secret's byte sequence must appear zero times there) — and tests have
    //! no network or vendor account. The recorder side is real: the session
    //! events and command-trace events are the types the recorder records
    //! and receives from the shim, the snapshots go through the real
    //! [`EventFusionBuffer`], and the spans through the real scrubbing
    //! emitter and exporter.

    use super::*;
    use crate::format::{EVENT_TAG_AGENT_MESSAGE, EVENT_TAG_TOOL_EXECUTION};
    use crate::telemetry::{RecorderTelemetry, SessionAttributes, recorder_telemetry_shield};
    use crate::trace_context::SessionTrace;
    use ah_otel::test_support::{
        OtlpHttpReceiver, TestLog, span_attribute, span_int_attribute, span_string_attribute,
    };
    use ah_otel::{ContentPolicy, ExportPipeline, TelemetryEmitter};
    use ah_rest_api_contract::{AwaitingInputKind, SessionDeliverer, SessionEvent};

    const SECRET: &str = "ghp_secret123";

    fn emitter(receiver: &OtlpHttpReceiver) -> TelemetryEmitter {
        let config: ah_config_types::telemetry::OtelConfig =
            serde_json::from_value(serde_json::json!({
                "enabled": true,
                "endpoint": receiver.endpoint(),
                "protocol": "otlp-http",
                "scheduled_delay_ms": 50,
                "export_timeout_ms": 5000,
                "include_command_args": true,
            }))
            .expect("valid [telemetry.otel]");
        let settings = ah_otel::ExporterSettings::from_config(&config, |_| None).expect("settings");
        TelemetryEmitter::new(
            ExportPipeline::start(settings).expect("pipeline"),
            recorder_telemetry_shield(),
            ContentPolicy::from_config(&config),
        )
    }

    fn command_start(execution_id: &str, pid: u32) -> ah_domain_types::SessionEvent {
        ah_domain_types::SessionEvent::CommandStart {
            execution_id: execution_id.to_string(),
            executable: "/usr/bin/bash".to_string(),
            args: vec![
                "bash".to_string(),
                "-c".to_string(),
                format!("GITHUB_TOKEN={SECRET} gh pr list"),
            ],
            pid,
            parent_pid: Some(4242),
            cwd: Some("/workspace/repo".to_string()),
            ts: chrono::Utc::now(),
        }
    }

    fn command_end(execution_id: &str, exit_code: i32) -> ah_domain_types::SessionEvent {
        ah_domain_types::SessionEvent::CommandEnd {
            execution_id: execution_id.to_string(),
            exit_code: Some(exit_code),
            signal: None,
            ts: chrono::Utc::now(),
        }
    }

    /// The snapshot service's report reaches `ah.command_exec`: over the
    /// real recorder IPC socket, a `SnapshotTaken` notification carries the
    /// provider's snapshot id and reclaimable bytes; the recorder records it
    /// as a pending snapshot (id 0), so the bridge names it by the provider's
    /// id (`RecorderTelemetry::snapshot_taken`, what the foreground
    /// recorder's IPC handler calls), and the command it closes carries both.
    /// A legacy notification without usage still closes a command, with no
    /// reclaimable bytes rather than an invented zero.
    #[tokio::test]
    async fn snapshot_service_usage_reaches_the_command_span_over_recorder_ipc() {
        use crate::ipc::{IpcClient, IpcCommand, IpcServer, IpcServerConfig, Response};
        use std::sync::Arc;
        use std::sync::atomic::AtomicU64;

        let mut log = TestLog::new("recorder-snapshot-usage-over-ipc");
        let receiver = OtlpHttpReceiver::start().await;
        let ids = ah_otel::SessionTraceIds::derive("root-session", "sess-usage");
        let telemetry = RecorderTelemetry::new(
            Some(emitter(&receiver)),
            SessionTrace::new(ids.session.clone()),
            SessionAttributes::from_recorder(Some("sess-usage"), Some("Claude"), Some("zfs")),
        );
        let tmp = tempfile::tempdir().expect("tempdir");
        let socket = tmp.path().join("recorder.sock");
        let (server, mut commands) = IpcServer::start(
            IpcServerConfig {
                socket_path: socket.clone(),
                daemon_spawner: None,
            },
            Arc::new(AtomicU64::new(0)),
        )
        .await
        .expect("start the recorder IPC server");
        // The recorder's side: each snapshot notification, as the foreground
        // recorder's IPC handler takes it.
        let recorder_side = telemetry.clone();
        let recorder = tokio::spawn(async move {
            while let Some(command) = commands.recv().await {
                if let IpcCommand::Snapshot {
                    snapshot_id,
                    provider_snapshot_id,
                    reclaimable_bytes,
                    response_tx,
                    ..
                } = command
                {
                    recorder_side.snapshot_taken(
                        snapshot_id,
                        provider_snapshot_id.as_deref(),
                        reclaimable_bytes,
                    );
                    let _ = response_tx.send(Response::success(snapshot_id, 0, 0));
                }
            }
        });
        let client = IpcClient::new(socket);

        // The pre snapshot, a command, its post snapshot with usage.
        assert!(
            client
                .notify_snapshot_taken("pre-tool".into(), "tank/ws@ah-6".into(), None)
                .await
                .expect("notify")
                .is_success()
        );
        telemetry.observe_command_event(&command_start("5001", 5001));
        telemetry.observe_command_event(&command_end("5001", 0));
        assert!(
            client
                .notify_snapshot_taken("post-tool".into(), "tank/ws@ah-7".into(), Some(8192))
                .await
                .expect("notify")
                .is_success()
        );
        // A second command, closed by a snapshot reported without usage.
        telemetry.observe_command_event(&command_start("5002", 5002));
        telemetry.observe_command_event(&command_end("5002", 0));
        assert!(
            client
                .notify_snapshot_taken("post-tool".into(), "tank/ws@ah-8".into(), None)
                .await
                .expect("notify")
                .is_success()
        );

        telemetry.finish();
        let pipeline = telemetry.emitter().expect("exporting").pipeline().clone();
        assert!(pipeline.flush(Duration::from_secs(20)).await, "flush");
        server.shutdown().await;
        recorder.abort();

        let spans = receiver.spans();
        log.record("spans", &spans);
        let command = |pid: i64| {
            spans
                .iter()
                .find(|s| {
                    s.name == "ah.command_exec" && span_int_attribute(s, "process.pid") == Some(pid)
                })
                .unwrap_or_else(|| panic!("command {pid}: {spans:?}"))
        };
        let first = command(5001);
        assert_eq!(
            span_string_attribute(first, "ah.snapshot.pre_id"),
            Some("tank/ws@ah-6")
        );
        assert_eq!(
            span_string_attribute(first, "ah.snapshot.post_id"),
            Some("tank/ws@ah-7")
        );
        assert_eq!(
            span_int_attribute(first, "ah.snapshot.reclaimable_bytes"),
            Some(8192)
        );
        let second = command(5002);
        assert_eq!(
            span_string_attribute(second, "ah.snapshot.pre_id"),
            Some("tank/ws@ah-7")
        );
        assert_eq!(
            span_string_attribute(second, "ah.snapshot.post_id"),
            Some("tank/ws@ah-8")
        );
        assert_eq!(
            span_int_attribute(second, "ah.snapshot.reclaimable_bytes"),
            None,
            "no usage reported, none invented"
        );
    }

    #[tokio::test]
    async fn test_recorder_event_fusion_emits_turn_command_and_snapshot_spans() {
        let mut log = TestLog::new("recorder-turn-command-snapshot-spans");
        let receiver = OtlpHttpReceiver::start().await;
        let ids = ah_otel::SessionTraceIds::derive("root-session", "sess-m3");
        let trace = SessionTrace::new(ids.session.clone());
        let telemetry = RecorderTelemetry::new(
            Some(emitter(&receiver)),
            trace.clone(),
            SessionAttributes {
                campaign_id: Some("campaign-42".into()),
                milestone_id: Some("M3".into()),
                role: Some("implementer".into()),
                sandbox_type: Some("linux-sandbox".into()),
                campaign_key: Some("root-session".into()),
                ..SessionAttributes::from_recorder(Some("sess-m3"), Some("Claude"), Some("zfs"))
            },
        );
        let mut fusion = EventFusionBuffer::new(FusionConfig {
            correlation_timeout: Duration::from_secs(60),
            ..FusionConfig::default()
        });
        fusion.attach_telemetry(telemetry.clone());

        // Turn 1: a CoW snapshot, a shell command, the post-command snapshot
        // (correlated with the tool's session event, as fusion does).
        fusion.register_snapshot("tool-before", 101, 10, SnapshotTriggerSource::Hook);
        telemetry.observe_command_event(&command_start("4243", 4243));
        telemetry.observe_command_event(&command_end("4243", 0));
        telemetry.snapshot_usage(102, 8192);
        fusion.register_session_event(
            Some("tool-1"),
            EVENT_TAG_TOOL_EXECUTION,
            b"bash".to_vec(),
            true,
        );
        let correlated = fusion.register_snapshot("tool-1", 102, 20, SnapshotTriggerSource::Hook);
        assert_eq!(
            correlated.records.len(),
            2,
            "fusion still pairs the snapshot"
        );

        // The turn ends awaiting input; a person resumes: turn 2 opens.
        let turn_one = telemetry.current_turn();
        for event in
            SessionEvent::awaiting_input_pair("claude-stop-hook", AwaitingInputKind::TurnEnded, 1)
        {
            telemetry.observe_session_event(&event);
        }
        telemetry.observe_session_event(&SessionEvent::session_resumed(SessionDeliverer::Human, 2));
        let turn_two = telemetry.current_turn();
        assert_eq!(turn_two, trace.turn(2));
        fusion.register_session_event(None, EVENT_TAG_AGENT_MESSAGE, b"hi".to_vec(), false);
        telemetry.finish();
        let pipeline = telemetry.emitter().expect("exporting").pipeline().clone();
        assert!(pipeline.flush(Duration::from_secs(20)).await, "flush");

        // --- What the collector received -----------------------------------
        let spans = receiver.spans();
        log.record("spans", &spans);
        let named = |name: &str| spans.iter().filter(|s| s.name == name).collect::<Vec<_>>();
        let session = named("ah.session");
        let turns = named("ah.turn");
        let commands = named("ah.command_exec");
        assert_eq!(
            (session.len(), turns.len(), commands.len()),
            (1, 2, 1),
            "{spans:?}"
        );
        let (session, command) = (session[0], commands[0]);
        let turn = turns
            .iter()
            .find(|t| span_int_attribute(t, "ah.turn.index") == Some(1))
            .expect("turn 1");

        // Hierarchy: campaign → session → turn → command, one trace.
        let trace_id = ids.session.trace_id.to_bytes().to_vec();
        assert!(spans.iter().all(|s| s.trace_id == trace_id));
        assert_eq!(session.span_id, ids.session.span_id.to_bytes().to_vec());
        assert_eq!(
            session.parent_span_id,
            ids.campaign.span_id.to_bytes().to_vec()
        );
        assert_eq!(turn.span_id, turn_one.span_id.to_bytes().to_vec());
        assert_eq!(turn.parent_span_id, session.span_id);
        assert_eq!(
            command.parent_span_id, turn.span_id,
            "command parented under ah.turn"
        );

        // Vacuity guard: the command span's snapshot, isolation and exit
        // attributes.
        assert_eq!(
            span_string_attribute(command, "ah.snapshot.pre_id"),
            Some("101")
        );
        assert_eq!(
            span_string_attribute(command, "ah.snapshot.post_id"),
            Some("102")
        );
        assert_eq!(
            span_int_attribute(command, "ah.snapshot.reclaimable_bytes"),
            Some(8192)
        );
        assert_eq!(
            span_string_attribute(command, "ah.sandbox_type"),
            Some("linux-sandbox")
        );
        assert_eq!(
            span_string_attribute(command, "ah.snapshot_provider"),
            Some("zfs")
        );
        assert_eq!(span_int_attribute(command, "process.exit_code"), Some(0));
        assert_eq!(
            span_string_attribute(command, "process.executable.name"),
            Some("bash")
        );
        for span in [session, *turn, command] {
            assert_eq!(
                span_string_attribute(span, "ah.campaign_id"),
                Some("campaign-42")
            );
            assert_eq!(span_string_attribute(span, "ah.milestone_id"), Some("M3"));
            assert_eq!(span_string_attribute(span, "ah.role"), Some("implementer"));
            assert_eq!(
                span_string_attribute(span, "ah.session_id"),
                Some("sess-m3")
            );
        }
        assert_eq!(
            span_int_attribute(session, "ah.anti_halting.recoveries"),
            Some(0)
        );

        // Negative control: the argv is exported (`include_command_args`),
        // with the token scrubbed by the shield before it was queued — the
        // secret's bytes appear nowhere in what the collector received.
        let Some(ah_otel::proto::tonic::common::v1::any_value::Value::ArrayValue(argv)) =
            span_attribute(command, ah_otel::shield::ATTR_COMMAND_ARGS)
        else {
            panic!("argv exported as a string array: {command:?}");
        };
        let argv: Vec<String> = argv
            .values
            .iter()
            .filter_map(|v| match &v.value {
                Some(ah_otel::proto::tonic::common::v1::any_value::Value::StringValue(s)) => {
                    Some(s.clone())
                }
                _ => None,
            })
            .collect();
        assert_eq!(argv[2], "GITHUB_TOKEN=[REDACTED] gh pr list");
        assert_eq!(
            span_int_attribute(command, "ah.secret_shield.redactions_applied"),
            Some(1)
        );
        let raw = receiver.raw_trace_bodies().concat();
        assert!(!raw.windows(SECRET.len()).any(|w| w == SECRET.as_bytes()));
    }
}
