// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The recorder's OpenTelemetry span bridge: `ah.session`, `ah.turn` and
//! `ah.command_exec` spans, and the hand-off of the current turn to the
//! request capture (OpenTelemetry-Observability-Export milestone M3).
//!
//! Spec: `specs/OpenTelemetry-Observability-Export.md` § "Architecture &
//! Distributed Trace Hierarchy", § "Session, Campaign, Command, and Snapshot
//! Spans" and § "W3C Trace Context Propagation Across Process Boundaries".
//!
//! [`RecorderTelemetry`] is a cheap, cloneable handle on one recorded
//! session's span state. The recorder feeds it what it already observes:
//!
//! - every [`SessionEvent`] it records ([`RecorderTelemetry::observe_session_event`]):
//!   the lifecycle events drive the turn model of
//!   `specs/Session-Analytics.md` § "Session Activity Model" (a turn opens at
//!   session start and when the session takes up input after it went idle,
//!   and closes when it awaits user action that a human — not the Manager —
//!   then gives), and the prevented-halt events feed the analytics bridge
//!   (`ah_analytics::SessionMetricsBridge`), whose deduplicated count becomes
//!   the session span's `ah.anti_halting.recoveries`;
//! - the command trace's `CommandStart` / `CommandEnd` events
//!   ([`RecorderTelemetry::observe_command_event`]);
//! - every snapshot it registers, through the event fusion buffer
//!   ([`crate::event_fusion::EventFusionBuffer::attach_telemetry`]), which is
//!   what brackets each command with its pre- and post-command snapshot.
//!
//! **Never blocking.** Every call takes one short mutex and, when a span is
//! finished, hands it to the [`TelemetryEmitter`], whose queue is a bounded
//! drop-oldest buffer filled without I/O. Nothing here waits on a collector,
//! so neither the PTY loop nor the recorder IPC can.
//!
//! **Without an exporter** (no emitter: the recorder process was handed no
//! enabled `[telemetry.otel]` table) no span is built and no command is
//! tracked; only the turn model runs, because the current turn is still
//! delivered to the capture ([`RecorderTelemetry::subscribe_turns`],
//! [`deliver_turns`]) so its spans name the turn the recorder's spans would.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_analytics::{SessionContext, SessionMetricLabels, SessionMetricsBridge};
use ah_otel::span::now_unix_nanos;
use ah_otel::{SpanId, SpanKind, SpanRecord, TelemetryEmitter, TraceContext, TraceId};
use ah_rest_api_contract::{SessionDeliverer, SessionEvent};
use tokio::sync::watch;

use crate::command_exec::CommandExecution;
use crate::trace_context::SessionTrace;

/// Span name of a recorded session.
pub const SESSION_SPAN: &str = "ah.session";
/// Span name of a native turn.
pub const TURN_SPAN: &str = "ah.turn";
/// `ah.turn` attribute: the turn's 1-based index in the session.
pub const ATTR_TURN_INDEX: &str = "ah.turn.index";
/// Turn span event: a prevented halt was counted during the turn.
pub const EVENT_RECOVERY_CONFIRMED: &str = "ah.anti_halting.recovery_confirmed";

/// Bound on commands tracked at once (started and not yet emitted). A
/// command past it is not traced: a runaway process tree must not grow the
/// recorder's memory.
const MAX_TRACKED_COMMANDS: usize = 1024;

/// Bound on reclaimable-byte reports kept for snapshots not yet registered.
const MAX_PENDING_SNAPSHOT_USAGE: usize = 64;

/// The session dimensions every recorder span carries
/// (`specs/OpenTelemetry-Observability-Export.md`, the session context
/// attribute table). Each is omitted when unknown — never invented — and
/// [`Self::from_recorder`] fills only what the recorder itself knows; the
/// rest comes from whoever hands the recorder its exporter (the launcher
/// that knows the session record).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionAttributes {
    /// `ah.session_id`.
    pub session_id: Option<String>,
    /// `ah.parent_session_id` (sub-sessions).
    pub parent_session_id: Option<String>,
    /// `ah.org_id`.
    pub org_id: Option<String>,
    /// `ah.team_id`.
    pub team_id: Option<String>,
    /// `ah.campaign_id`.
    pub campaign_id: Option<String>,
    /// `ah.milestone_id`, only inside a milestone campaign.
    pub milestone_id: Option<String>,
    /// `ah.role`.
    pub role: Option<String>,
    /// `ah.agent.harness`.
    pub agent_harness: Option<String>,
    /// `ah.sandbox_type`.
    pub sandbox_type: Option<String>,
    /// `ah.snapshot_provider`.
    pub snapshot_provider: Option<String>,
    /// The campaign key of the trace (the root session of the spawn DAG, the
    /// key `ah_otel::SessionTraceIds::derive` was given). Not an attribute:
    /// it names the `ah.campaign` span the session span parents under, and is
    /// used only when it derives the session's own trace id.
    pub campaign_key: Option<String>,
}

impl SessionAttributes {
    /// What the recorder knows by itself: its session id, the agent it
    /// runs, and the snapshot provider when the `--fs-snapshots` selector
    /// names one (`disable` → `none`; `auto` names none, so it is omitted).
    pub fn from_recorder(
        session_id: Option<&str>,
        agent_software: Option<&str>,
        fs_snapshots: Option<&str>,
    ) -> Self {
        let snapshot_provider = fs_snapshots.map(str::trim).and_then(|selector| match selector {
            "" | "auto" => None,
            "disable" | "disabled" | "none" => Some("none".to_string()),
            provider => Some(provider.to_ascii_lowercase()),
        });
        Self {
            session_id: session_id.filter(|s| !s.is_empty()).map(str::to_string),
            agent_harness: agent_software.filter(|s| !s.is_empty()).map(str::to_ascii_lowercase),
            snapshot_provider,
            ..Self::default()
        }
    }

    fn apply(&self, span: &mut SpanRecord) {
        for (key, value) in [
            ("ah.session_id", &self.session_id),
            ("ah.parent_session_id", &self.parent_session_id),
            ("ah.org_id", &self.org_id),
            ("ah.team_id", &self.team_id),
            ("ah.campaign_id", &self.campaign_id),
            ("ah.milestone_id", &self.milestone_id),
            ("ah.role", &self.role),
            ("ah.agent.harness", &self.agent_harness),
            ("ah.sandbox_type", &self.sandbox_type),
            ("ah.snapshot_provider", &self.snapshot_provider),
        ] {
            if let Some(value) = value {
                span.set_attribute(key, value.as_str());
            }
        }
    }
}

/// What a launcher hands the recorder (`ah agent record`) so it exports its
/// spans and metrics: the exporter's emitter, built with
/// [`recorder_telemetry_shield`], and the session dimensions only the
/// launcher knows. The launchers install it from layered configuration
/// (`ah_cli::telemetry::recorder_otel_setup`).
#[derive(Debug, Clone)]
pub struct RecorderOtelSetup {
    /// The session's emitter.
    pub emitter: TelemetryEmitter,
    /// Launcher-known session attributes; the recorder fills in what it
    /// knows itself where these leave a field unset.
    pub attributes: SessionAttributes,
}

impl SessionAttributes {
    /// The dimensions a launcher handed over in `AH_TELEMETRY_SESSION`
    /// ([`ah_otel::LaunchSessionAttributes`]); the recorder's own
    /// (`session_id`, `agent_harness`, `snapshot_provider`) stay unset, for
    /// [`Self::or`] to fill from [`Self::from_recorder`].
    pub fn from_launcher(launch: &ah_otel::LaunchSessionAttributes) -> Self {
        let clean = |value: &Option<String>| {
            value.as_deref().map(str::trim).filter(|v| !v.is_empty()).map(str::to_string)
        };
        Self {
            org_id: clean(&launch.org_id),
            team_id: clean(&launch.team_id),
            campaign_id: clean(&launch.campaign_id),
            milestone_id: clean(&launch.milestone_id),
            role: clean(&launch.role),
            parent_session_id: clean(&launch.parent_session_id),
            sandbox_type: clean(&launch.sandbox_type),
            campaign_key: clean(&launch.campaign_key),
            ..Self::default()
        }
    }

    /// `self`, with every unset field taken from `fallback`.
    pub fn or(self, fallback: SessionAttributes) -> Self {
        Self {
            session_id: self.session_id.or(fallback.session_id),
            parent_session_id: self.parent_session_id.or(fallback.parent_session_id),
            org_id: self.org_id.or(fallback.org_id),
            team_id: self.team_id.or(fallback.team_id),
            campaign_id: self.campaign_id.or(fallback.campaign_id),
            milestone_id: self.milestone_id.or(fallback.milestone_id),
            role: self.role.or(fallback.role),
            agent_harness: self.agent_harness.or(fallback.agent_harness),
            sandbox_type: self.sandbox_type.or(fallback.sandbox_type),
            snapshot_provider: self.snapshot_provider.or(fallback.snapshot_provider),
            campaign_key: self.campaign_key.or(fallback.campaign_key),
        }
    }
}

/// The recorder's telemetry shield: the shared credential detectors of
/// `ah_credentials::secret_patterns` (signatures, high-entropy tokens and
/// secret-naming assignments such as `password=…`), plus the
/// environment-variable assignments a command line exports
/// (`GITHUB_TOKEN=…`, [`env_secret_assignment_spans`]), each value replaced by
/// `[REDACTED]`, ahead of the built-in URL credential stripper. The recorder
/// holds no session secret values (the request capture does), so pattern
/// detection is its whole known-secret coverage; it is what scrubs command
/// argv, cwd and environment names.
///
/// The environment-variable match lives here, not in the shared detector:
/// the shared one also masks conversation history, captured traffic and
/// agent activity, where a qualified key such as `next_token=` or
/// `max_token:` is ordinary text, while a command line's upper-case
/// `NAME_TOKEN=value` is how a secret most often reaches a command trace.
pub fn recorder_telemetry_shield() -> ah_otel::TelemetryShield {
    ah_otel::TelemetryShield::ready(vec![Arc::new(CommandSecretScanner)])
}

/// See [`recorder_telemetry_shield`].
#[derive(Debug)]
struct CommandSecretScanner;

impl ah_otel::SecretScanner for CommandSecretScanner {
    fn scrub(&self, text: &str) -> Option<(String, usize)> {
        let mut spans: Vec<std::ops::Range<usize>> =
            ah_credentials::secret_patterns::find_assigned_secret_spans(text)
                .into_iter()
                .map(|span| span.start..span.end)
                .chain(env_secret_assignment_spans(text))
                .collect();
        if spans.is_empty() {
            return None;
        }
        // The two detectors can match the same value; replace each byte once.
        spans.sort_by_key(|span| (span.start, span.end));
        let mut merged: Vec<std::ops::Range<usize>> = Vec::with_capacity(spans.len());
        for span in spans {
            match merged.last_mut() {
                Some(last) if span.start <= last.end => last.end = last.end.max(span.end),
                _ => merged.push(span),
            }
        }
        let mut out = String::with_capacity(text.len());
        let mut last = 0;
        for span in &merged {
            out.push_str(&text[last..span.start]);
            out.push_str(ah_otel::shield::REDACTED);
            last = span.end;
        }
        out.push_str(&text[last..]);
        Some((out, merged.len()))
    }
}

/// The secret words an environment variable's name ends with (after a `_`)
/// when it holds a credential: the shared assignment detector's vocabulary,
/// upper-cased (`_SECRET` also covers `_CLIENT_SECRET`, `_TOKEN` covers
/// `_ACCESS_TOKEN` / `_AUTH_TOKEN`).
const ENV_SECRET_SUFFIXES: &[&str] = &[
    "PASSWORD",
    "PASSWD",
    "PASSPHRASE",
    "PWD",
    "SECRET",
    "TOKEN",
    "API_KEY",
    "APIKEY",
];

/// The shortest value treated as a secret, as in the shared detector.
const ENV_SECRET_MIN_LEN: usize = 4;

/// The byte ranges of the values of `NAME_TOKEN=value`-shaped environment
/// assignments in `text` (a POSIX shell assignment: an upper-case
/// `[A-Z][A-Z0-9_]*` name with at least one qualifier before a secret word
/// from [`ENV_SECRET_SUFFIXES`], `=` directly after it, an optional opening
/// quote). Not a secret, so left alone: a value shorter than four bytes, a
/// number, `true` / `false`, and a `$` expansion (it names where the secret
/// is, not the secret).
fn env_secret_assignment_spans(text: &str) -> Vec<std::ops::Range<usize>> {
    let bytes = text.as_bytes();
    let is_name_byte = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut spans = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        // A name starts at an upper-case letter that no name byte precedes.
        if !bytes[at].is_ascii_uppercase() || (at > 0 && is_name_byte(bytes[at - 1])) {
            at += 1;
            continue;
        }
        let name_start = at;
        while at < bytes.len() && is_name_byte(bytes[at]) {
            at += 1;
        }
        let name = &text[name_start..at];
        if bytes.get(at) != Some(&b'=') || !is_secret_env_name(name) {
            continue;
        }
        let mut value_start = at + 1;
        if matches!(bytes.get(value_start), Some(b'"' | b'\'')) {
            value_start += 1;
        }
        let mut value_end = value_start;
        while value_end < bytes.len()
            && !bytes[value_end].is_ascii_whitespace()
            && !matches!(
                bytes[value_end],
                b'"' | b'\'' | b'`' | b';' | b'&' | b'|' | b'<' | b'>' | b','
            )
        {
            value_end += 1;
        }
        let value = &text[value_start..value_end];
        if value.len() >= ENV_SECRET_MIN_LEN
            && !value.starts_with('$')
            && !value.bytes().all(|b| b.is_ascii_digit())
            && !value.eq_ignore_ascii_case("true")
            && !value.eq_ignore_ascii_case("false")
        {
            spans.push(value_start..value_end);
        }
        at = value_end;
    }
    spans
}

/// Whether `name` is an upper-case environment variable name that ends in
/// `_<secret word>` ([`ENV_SECRET_SUFFIXES`]).
fn is_secret_env_name(name: &str) -> bool {
    name.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        && ENV_SECRET_SUFFIXES.iter().any(|suffix| {
            name.len() > suffix.len() + 1
                && name.ends_with(suffix)
                && name.as_bytes()[name.len() - suffix.len() - 1] == b'_'
        })
}

/// A traced command waiting to be emitted.
#[derive(Debug)]
struct TrackedCommand {
    execution: CommandExecution,
    /// The turn the command started in.
    parent: TraceContext,
    /// When it ended (for [`RecorderTelemetry::expire_commands`]).
    ended_at: Option<Instant>,
}

#[derive(Debug)]
struct OpenTurn {
    index: u64,
    /// `None` without an exporter.
    span: Option<SpanRecord>,
    /// When the session last parked awaiting user action in this turn,
    /// unless the Manager has since resumed it.
    parked_at_unix_nanos: Option<u64>,
}

struct State {
    emitter: Option<TelemetryEmitter>,
    trace: SessionTrace,
    attributes: SessionAttributes,
    metrics: Option<SessionMetricsBridge>,
    session_span: Option<SpanRecord>,
    turn: OpenTurn,
    /// The session's latest snapshot, by name (see
    /// [`RecorderTelemetry::snapshot_taken`]).
    last_snapshot: Option<String>,
    /// Reclaimable bytes reported for snapshots not yet registered, by name.
    snapshot_usage: VecDeque<(String, u64)>,
    /// Started and not yet emitted, in start order.
    commands: VecDeque<TrackedCommand>,
    finished: bool,
}

/// One recorded session's span state (see the module documentation).
#[derive(Clone)]
pub struct RecorderTelemetry {
    state: Arc<Mutex<State>>,
    turns: Arc<watch::Sender<Option<String>>>,
}

impl std::fmt::Debug for RecorderTelemetry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecorderTelemetry").finish_non_exhaustive()
    }
}

impl RecorderTelemetry {
    /// Start the telemetry of the session `trace` names, now: the session
    /// span starts and turn 1 opens. `emitter` is `None` when this recorder
    /// exports nothing (only the turn hand-off runs then).
    pub fn new(
        emitter: Option<TelemetryEmitter>,
        trace: SessionTrace,
        attributes: SessionAttributes,
    ) -> Self {
        let session_context = trace.session_context().clone();
        let session_span = emitter.as_ref().map(|_| {
            // Parent: the campaign span, when the campaign key is known and
            // derives this very trace (a key that does not is ignored, so a
            // wrong key can never graft the session under another tree).
            let parent = attributes
                .campaign_key
                .as_deref()
                .filter(|key| TraceId::for_campaign(key) == session_context.trace_id)
                .map(|key| SpanId::derived("campaign", key));
            let mut span =
                SpanRecord::with_context(SESSION_SPAN, SpanKind::Internal, session_context, parent);
            attributes.apply(&mut span);
            span
        });
        let metrics = emitter.as_ref().map(|emitter| {
            SessionMetricsBridge::new(
                emitter.clone(),
                SessionContext {
                    session_id: attributes.session_id.clone().unwrap_or_default(),
                    role: attributes.role.clone(),
                    project_id: None,
                    context_window_tokens: None,
                },
                SessionMetricLabels {
                    campaign_id: attributes.campaign_id.clone(),
                    team_id: attributes.team_id.clone(),
                    sandbox_type: attributes.sandbox_type.clone(),
                },
            )
        });
        let first = Self::open_turn(&trace, &attributes, emitter.is_some(), 1, now_unix_nanos());
        let (turns, _) = watch::channel(Some(trace.turn(1).to_traceparent()));
        Self {
            state: Arc::new(Mutex::new(State {
                emitter,
                trace,
                attributes,
                metrics,
                session_span,
                turn: first,
                last_snapshot: None,
                snapshot_usage: VecDeque::new(),
                commands: VecDeque::new(),
                finished: false,
            })),
            turns: Arc::new(turns),
        }
    }

    fn open_turn(
        trace: &SessionTrace,
        attributes: &SessionAttributes,
        exporting: bool,
        index: u64,
        start_unix_nanos: u64,
    ) -> OpenTurn {
        let span = exporting.then(|| {
            let mut span = SpanRecord::with_context(
                TURN_SPAN,
                SpanKind::Internal,
                trace.turn(index),
                Some(trace.session_context().span_id),
            );
            span.start_unix_nanos = start_unix_nanos;
            span.set_attribute(ATTR_TURN_INDEX, index);
            attributes.apply(&mut span);
            span
        });
        OpenTurn {
            index,
            span,
            parked_at_unix_nanos: None,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The current turn's context (also after the session finished: its
    /// last turn).
    pub fn current_turn(&self) -> TraceContext {
        let state = self.lock();
        state.trace.turn(state.turn.index)
    }

    /// The current turn as a `traceparent` value, updated whenever a turn
    /// opens: what [`deliver_turns`] sends the capture.
    pub fn subscribe_turns(&self) -> watch::Receiver<Option<String>> {
        self.turns.subscribe()
    }

    /// Observe one event the recorder records.
    pub fn observe_session_event(&self, event: &SessionEvent) {
        let mut state = self.lock();
        if state.finished {
            return;
        }
        let turn = state.trace.turn(state.turn.index);
        let recovered = state
            .metrics
            .as_ref()
            .map(|metrics| metrics.observe_in(event, Some(&turn)))
            .unwrap_or_default();
        Self::record_recoveries(&mut state, &recovered);
        match event {
            SessionEvent::SessionAwaitingInput(_) => {
                if state.turn.parked_at_unix_nanos.is_none() {
                    state.turn.parked_at_unix_nanos = Some(now_unix_nanos());
                }
            }
            SessionEvent::SessionResumed(resumed) => match resumed.deliverer {
                // The Manager (or the system) continued the session: it never
                // went idle, so the turn goes on (`ah_analytics::activity`).
                SessionDeliverer::Manager | SessionDeliverer::System => {
                    state.turn.parked_at_unix_nanos = None;
                }
                // A person resumed a parked session: the turn closed when it
                // parked, and a new one opens now.
                _ => {
                    if let Some(parked_at) = state.turn.parked_at_unix_nanos {
                        let next = state.turn.index + 1;
                        Self::close_turn(&mut state, parked_at);
                        let exporting = state.emitter.is_some();
                        state.turn = Self::open_turn(
                            &state.trace,
                            &state.attributes,
                            exporting,
                            next,
                            now_unix_nanos(),
                        );
                        let traceparent = state.trace.turn(next).to_traceparent();
                        drop(state);
                        self.turns.send_replace(Some(traceparent));
                    }
                }
            },
            _ => {}
        }
    }

    /// Mark each exported prevented halt on the open turn's span with the
    /// same two attributes its `ah.prevented_halts.count` point carries: the
    /// leaf it was counted in and that leaf's source.
    fn record_recoveries(
        state: &mut State,
        leaves: &[&'static ah_analytics::prevented_halts::leaf::Leaf],
    ) {
        let Some(span) = state.turn.span.as_mut() else {
            return;
        };
        for leaf in leaves {
            span.add_event(
                EVENT_RECOVERY_CONFIRMED,
                vec![
                    ah_otel::Attribute::new(
                        ah_analytics::prevented_halts::ATTR_PREVENTED_HALTS_LEAF,
                        leaf.key,
                    ),
                    ah_otel::Attribute::new(
                        ah_analytics::prevented_halts::ATTR_RECOVERY_SOURCE,
                        ah_analytics::prevented_halts::recovery_source(leaf),
                    ),
                ],
            );
        }
    }

    /// Emit the open turn ending at `end_unix_nanos`, and every command still
    /// pending in it (a post snapshot can no longer belong to them).
    fn close_turn(state: &mut State, end_unix_nanos: u64) {
        Self::emit_commands(state, |_| true);
        if let (Some(mut span), Some(emitter)) = (state.turn.span.take(), state.emitter.as_ref()) {
            span.end_unix_nanos = end_unix_nanos.max(span.start_unix_nanos);
            emitter.emit(span);
        }
    }

    /// Emit (and stop tracking) the commands `select` picks. A command that
    /// is still running is emitted as ended now.
    fn emit_commands(state: &mut State, mut select: impl FnMut(&TrackedCommand) -> bool) {
        let Some(emitter) = state.emitter.as_ref() else {
            state.commands.clear();
            return;
        };
        let mut kept = VecDeque::with_capacity(state.commands.len());
        for command in state.commands.drain(..) {
            if select(&command) {
                let mut span = command.execution.to_span(&command.parent);
                state.attributes.apply(&mut span);
                emitter.emit(span);
            } else {
                kept.push_back(command);
            }
        }
        state.commands = kept;
    }

    /// Observe a command-trace event: a `CommandStart` starts tracking the
    /// command in the current turn, with the session's latest snapshot as its
    /// pre-command snapshot; the matching `CommandEnd` (by execution id,
    /// first started first ended) ends it, and it is emitted when the next
    /// snapshot — its post-command snapshot — is registered. Other events are
    /// ignored. Callers pass the commands they consider the agent's own (the
    /// recorder passes its direct children, the snapshot unit).
    pub fn observe_command_event(&self, event: &ah_domain_types::SessionEvent) {
        let mut state = self.lock();
        if state.finished || state.emitter.is_none() {
            return;
        }
        match event {
            ah_domain_types::SessionEvent::CommandStart { .. } => {
                let Some(mut execution) = CommandExecution::from_command_start(event) else {
                    return;
                };
                if state.commands.len() >= MAX_TRACKED_COMMANDS {
                    tracing::debug!("command span bound reached; not tracing this command");
                    return;
                }
                execution.snapshots.pre_id = state.last_snapshot.clone();
                let parent = state.trace.turn(state.turn.index);
                state.commands.push_back(TrackedCommand {
                    execution,
                    parent,
                    ended_at: None,
                });
            }
            ah_domain_types::SessionEvent::CommandEnd {
                execution_id,
                exit_code,
                signal,
                ts,
            } => {
                let end = ts.timestamp_nanos_opt().and_then(|n| u64::try_from(n).ok());
                if let Some(command) = state.commands.iter_mut().find(|command| {
                    command.ended_at.is_none() && command.execution.execution_id == *execution_id
                }) {
                    command.execution.finish(
                        *exit_code,
                        *signal,
                        end.unwrap_or_else(now_unix_nanos),
                    );
                    command.ended_at = Some(Instant::now());
                }
            }
            _ => {}
        }
    }

    /// Drop the open command `execution_id` without a span: the process was
    /// taken for one of the agent's commands and turned out to launch the
    /// agent (`specs/OpenTelemetry-Observability-Export.md`, `ah.command_exec`),
    /// so no end will close it.
    pub fn forget_command(&self, execution_id: &str) {
        let mut state = self.lock();
        state.commands.retain(|command| {
            command.ended_at.is_some() || command.execution.execution_id != execution_id
        });
    }

    /// Record the reclaimable bytes of the recorder's snapshot `snapshot_id`,
    /// reported by its producer before it is registered; it lands on the
    /// commands whose post snapshot it becomes.
    pub fn snapshot_usage(&self, snapshot_id: u64, reclaimable_bytes: u64) {
        self.record_usage(snapshot_id.to_string(), reclaimable_bytes);
    }

    fn record_usage(&self, name: String, reclaimable_bytes: u64) {
        let mut state = self.lock();
        state.snapshot_usage.retain(|(id, _)| *id != name);
        state.snapshot_usage.push_back((name, reclaimable_bytes));
        while state.snapshot_usage.len() > MAX_PENDING_SNAPSHOT_USAGE {
            state.snapshot_usage.pop_front();
        }
    }

    /// A snapshot the snapshot service took and reported over the recorder
    /// IPC (`ah_recorder::ipc::Request::SnapshotTaken`), with the provider's
    /// snapshot id and the reclaimable bytes when it reported them. Call it
    /// before the recorder processes the snapshot. A snapshot the recorder
    /// numbered (`recorder_snapshot_id` ≠ 0) is registered by that processing
    /// (the fusion buffer, or `RecordingSession`), so only its usage is noted
    /// here; one it records as pending (id 0, which names nothing) is
    /// registered here, under the provider's snapshot id. A pending snapshot
    /// without a provider id is not associated.
    pub fn snapshot_taken(
        &self,
        recorder_snapshot_id: u64,
        provider_snapshot_id: Option<&str>,
        reclaimable_bytes: Option<u64>,
    ) {
        let name = if recorder_snapshot_id != 0 {
            recorder_snapshot_id.to_string()
        } else {
            match provider_snapshot_id.filter(|id| !id.is_empty()) {
                Some(id) => id.to_string(),
                None => return,
            }
        };
        if let Some(bytes) = reclaimable_bytes {
            self.record_usage(name.clone(), bytes);
        }
        if recorder_snapshot_id == 0 {
            self.register_snapshot(name);
        }
    }

    /// A snapshot was registered (called by the event fusion buffer): it is
    /// the post-command snapshot of every command that ended since the last
    /// one, which are emitted now, and the pre-command snapshot of every
    /// command that starts after it.
    pub fn snapshot_registered(&self, snapshot_id: u64) {
        self.register_snapshot(snapshot_id.to_string());
    }

    fn register_snapshot(&self, name: String) {
        let mut state = self.lock();
        if state.finished {
            return;
        }
        state.last_snapshot = Some(name.clone());
        if state.emitter.is_none() {
            return;
        }
        let reclaimable = state
            .snapshot_usage
            .iter()
            .position(|(id, _)| *id == name)
            .and_then(|at| state.snapshot_usage.remove(at))
            .map(|(_, bytes)| bytes);
        for command in state.commands.iter_mut().filter(|c| c.ended_at.is_some()) {
            command.execution.snapshots.post_id = Some(name.clone());
            command.execution.snapshots.reclaimable_bytes = reclaimable;
        }
        Self::emit_commands(&mut state, |command| command.ended_at.is_some());
    }

    /// Emit, without a post-command snapshot, the commands that ended more
    /// than `after` ago and got none (a launch whose snapshots come from
    /// hooks, or none at all). Called with the fusion correlation timeout.
    pub fn expire_commands(&self, after: Duration) {
        let mut state = self.lock();
        let now = Instant::now();
        Self::emit_commands(&mut state, |command| {
            command.ended_at.is_some_and(|ended| now.duration_since(ended) >= after)
        });
    }

    /// End the session: close the open turn (at its park, when it parked),
    /// emit the pending commands, stamp the cumulative
    /// `ah.anti_halting.recoveries` and emit the session span. Idempotent.
    pub fn finish(&self) {
        let mut state = self.lock();
        if state.finished {
            return;
        }
        state.finished = true;
        // A prevented halt still waiting for its refinement is final now: no
        // more events will be observed. Exported before the turn closes, so
        // its span carries it.
        let turn = state.trace.turn(state.turn.index);
        let recovered: Vec<_> = state
            .metrics
            .as_ref()
            .and_then(|metrics| metrics.flush(Some(&turn)))
            .into_iter()
            .collect();
        Self::record_recoveries(&mut state, &recovered);
        let end = state.turn.parked_at_unix_nanos.unwrap_or_else(now_unix_nanos);
        Self::close_turn(&mut state, end);
        if let Some(mut span) = state.session_span.take() {
            if let Some(metrics) = state.metrics.as_ref() {
                metrics.stamp_session_span(&mut span);
            }
            if let Some(emitter) = state.emitter.as_ref() {
                emitter.emit(span);
            }
        }
    }

    /// Whether this session exports telemetry (it has an exporter), and so
    /// whether its CPU and I/O are sampled
    /// ([`crate::resource_sampler::ResourceSampler::for_session`]).
    pub fn exports(&self) -> bool {
        self.lock().emitter.is_some()
    }

    /// Observe one resource-sampling window of the session's processes: the
    /// session's `ah.session.cpu.utilization` and `ah.session.io.bytes`
    /// (`ah_analytics::SessionMetricsBridge::observe_resource_window`). The
    /// recorder's [`crate::resource_sampler::ResourceSampler`] calls it once
    /// per sample (`specs/OpenTelemetry-Observability-Export.md` §
    /// "OpenTelemetry Metrics", "The session resource sampler").
    /// Does nothing without an exporter or after the session finished.
    pub fn observe_resource_window(
        &self,
        previous: &ah_analytics::ResourceSample,
        current: &ah_analytics::ResourceSample,
    ) {
        let state = self.lock();
        if state.finished {
            return;
        }
        if let Some(metrics) = state.metrics.as_ref() {
            metrics.observe_resource_window(previous, current);
        }
    }

    /// The emitter, when exporting.
    pub fn emitter(&self) -> Option<TelemetryEmitter> {
        self.lock().emitter.clone()
    }
}

/// Deliver the recorder's current turn to the request capture: send it now
/// and every time a turn opens, as an `ExpectedEventResponse::TurnContext`
/// frame on the notification connection (`responder`), until the connection
/// or the recorder goes away. The capture parents the `gen_ai.*` span of a
/// request that names no `ah-traceparent` under it
/// (`specs/OpenTelemetry-Observability-Export.md` § "W3C Trace Context
/// Propagation Across Process Boundaries", item 2).
pub async fn deliver_turns(
    mut turns: watch::Receiver<Option<String>>,
    responder: ah_core::expected_events_client::ExpectedEventsResponder,
) {
    loop {
        let current = turns.borrow_and_update().clone();
        if let Some(traceparent) = current {
            if let Err(error) = responder.send_turn_context(&traceparent).await {
                tracing::debug!(%error, "stopped delivering turn contexts to the capture");
                return;
            }
        }
        if turns.changed().await.is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod shield_tests {
    //! The recorder telemetry shield's own environment-assignment match.
    //! No mocks: the real scanner over literal command-line text.

    use super::*;
    use ah_otel::SecretScanner as _;

    /// A command line exporting a credential loses the value, keeps the name.
    #[test]
    fn env_assignment_values_are_redacted() {
        let (scrubbed, count) = CommandSecretScanner
            .scrub("GITHUB_TOKEN=ghp_secret123 gh pr list")
            .expect("redacted");
        assert_eq!(scrubbed, "GITHUB_TOKEN=[REDACTED] gh pr list");
        assert_eq!(count, 1);
        let (scrubbed, _) = CommandSecretScanner
            .scrub("export AWS_SECRET='s3cr3tv4lue'; MY_API_KEY=abcd1234 run")
            .expect("redacted");
        assert_eq!(
            scrubbed,
            "export AWS_SECRET='[REDACTED]'; MY_API_KEY=[REDACTED] run"
        );
    }

    /// The six shapes the shared detector must not mask stay verbatim here
    /// too, as do numbers, booleans and `$` expansions under an upper-case
    /// secret-shaped name.
    #[test]
    fn qualified_names_that_are_not_secret_assignments_stay_verbatim() {
        for text in [
            "max_token: 4096",
            "next_token=abcd1234",
            "has_secret: true",
            "is_password=false",
            "use_api_key: false",
            "let page_token = resp.next();",
            "MAX_TOKEN=4096",
            "USE_API_KEY=false",
            "GITHUB_TOKEN=$GH_TOKEN_FROM_VAULT",
        ] {
            assert_eq!(CommandSecretScanner.scrub(text), None, "{text:?}");
        }
    }
}

#[cfg(test)]
mod backpressure_tests {
    //! OpenTelemetry-Observability-Export M4: the recorder adds no blocking
    //! latency when its collector hangs. The recorder side is real
    //! ([`RecorderTelemetry`] over the real scrubbing emitter and exporter, the
    //! calls the PTY loop and the command-trace bridge make); the status is
    //! read from the status file the real export worker writes, as
    //! `ah telemetry status` reads it.
    //!
    //! Mocks, and why: the one stand-in is a local TCP listener that accepts
    //! connections and never answers — the "blackholed collector" the
    //! milestone's backpressure test names. A real collector cannot be made to
    //! hang on demand, and tests have no network.

    use std::time::{Duration, Instant};

    use super::*;
    use crate::trace_context::SessionTrace;

    #[tokio::test]
    async fn recorder_telemetry_never_blocks_on_a_blackholed_collector() {
        let blackhole = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = blackhole.local_addr().expect("address");
        let _hold = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = blackhole.accept().await {
                held.push(stream);
            }
        });
        let status_dir = tempfile::tempdir().expect("status dir");
        const QUEUE: usize = 64;
        // One call on a loaded test host; a call that waited on the exporter
        // would wait out its 2 s export timeout.
        const PER_CALL_BOUND: Duration = Duration::from_millis(250);
        let config: ah_config_types::telemetry::OtelConfig =
            serde_json::from_value(serde_json::json!({
                "enabled": true,
                "endpoint": format!("http://{address}"),
                "max_queue_size": QUEUE,
                "max_export_batch_size": 16,
                "scheduled_delay_ms": 50,
                "export_timeout_ms": 2000,
            }))
            .expect("valid table");
        let status_path = status_dir.path().to_path_buf();
        let pipeline = ah_otel::launch::start_pipeline(&config, "ah-recorder", &|name| {
            (name == ah_otel::status::TELEMETRY_STATUS_DIR_ENV)
                .then(|| status_path.to_string_lossy().into_owned())
        })
        .expect("start")
        .expect("enabled");
        let emitter = TelemetryEmitter::new(
            pipeline.clone(),
            recorder_telemetry_shield(),
            ah_otel::ContentPolicy::from_config(&config),
        );
        let ids = ah_otel::SessionTraceIds::derive("root", "sess-backpressure");
        let telemetry = RecorderTelemetry::new(
            Some(emitter),
            SessionTrace::new(ids.session.clone()),
            SessionAttributes::from_recorder(Some("sess-backpressure"), Some("claude"), None),
        );

        // `QUEUE + 500` command spans, each closed by a snapshot: the calls
        // the command-trace bridge and the snapshot registration make.
        let mut slowest = Duration::ZERO;
        let started = Instant::now();
        for i in 0..(QUEUE + 500) as u32 {
            let call = Instant::now();
            telemetry.observe_command_event(&ah_domain_types::SessionEvent::CommandStart {
                execution_id: format!("e{i}"),
                executable: "/bin/true".into(),
                args: vec!["true".into()],
                pid: 10_000 + i,
                parent_pid: Some(1),
                cwd: None,
                ts: chrono::Utc::now(),
            });
            telemetry.observe_command_event(&ah_domain_types::SessionEvent::CommandEnd {
                execution_id: format!("e{i}"),
                exit_code: Some(0),
                signal: None,
                ts: chrono::Utc::now(),
            });
            telemetry.snapshot_registered(u64::from(i) + 1);
            slowest = slowest.max(call.elapsed());
        }
        let total = started.elapsed();
        // A blocking enqueue would wait out the 2 s export timeout at least
        // once per batch; a non-blocking one never comes close.
        assert!(
            slowest < PER_CALL_BOUND,
            "slowest recorder call took {slowest:?}"
        );
        assert!(total < Duration::from_secs(2), "{total:?} for the flood");

        // The worker reports the drops in its status file.
        let deadline = Instant::now() + Duration::from_secs(30);
        let dropped = loop {
            let report =
                ah_otel::status::read_status_dir(status_dir.path(), ah_otel::status::now_unix_ms())
                    .expect("read status");
            let dropped = report
                .processes
                .iter()
                .find(|p| p.status.component == "ah-recorder" && p.status.pid == std::process::id())
                .map(|p| p.status.dropped_items)
                .unwrap_or(0);
            if dropped >= 500 || Instant::now() > deadline {
                break dropped;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        assert!(dropped >= 500, "status reports {dropped} dropped items");
        assert!(pipeline.stats().dropped_total(ah_otel::Signal::Spans) >= 500);
    }
}
