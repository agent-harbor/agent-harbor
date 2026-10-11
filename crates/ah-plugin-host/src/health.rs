// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The injected [`PluginHealthSink`] contract.
//!
//! The host reports every lifecycle fact through the sink its owner injected;
//! it has no Inbox, database or notification dependency of its own.
//! Notification Routing A.9 (or an Active Proxy audit adapter) is the
//! consumer that turns [`HealthTransition`]s into — and out of — the
//! level-triggered crash-loop condition.
//!
//! * A transient crash produces only [`Telemetry`] (`Exited`,
//!   `RestartScheduled`).
//! * Crossing the crash threshold or exhausting the restart budget produces
//!   exactly one [`HealthTransition::CrashLoop`] per crash episode.
//! * Only a child that stays ready for the stable-recovery interval produces
//!   [`HealthTransition::Recovered`]; intentional owner teardown while a
//!   condition is asserted produces [`HealthTransition::Retired`].
//!
//! **Bounded diagnostics.** Events carry identities, digests, counters, typed
//! fault kinds and exit codes only. They never contain plugin payloads,
//! request/response bodies, remote error messages, environment values or any
//! stderr bytes — stderr is summarised as byte counters and its bounded tail
//! is available only on demand through
//! [`PluginHost::stderr_tail`](crate::PluginHost::stderr_tail).

use std::time::{Duration, SystemTime};

use serde::Serialize;

use crate::adapter::HandshakeRejection;
use crate::codec::ViolationKind;
use crate::identity::{ChildKey, Digest, OwnerInstance, PackageIdentity, ProtocolVersion};
use crate::supervision::PersistentReason;

/// Receives health events from one [`PluginHost`](crate::PluginHost).
///
/// `record` is called synchronously from the child's supervisor task; it must
/// not block (forward to a channel or a lock-free queue if processing is
/// slow). A slow sink can only delay the child that produced the event.
pub trait PluginHealthSink: Send + Sync + 'static {
    /// Record one event.
    fn record(&self, event: HealthEvent);
}

impl<F> PluginHealthSink for F
where
    F: Fn(HealthEvent) + Send + Sync + 'static,
{
    fn record(&self, event: HealthEvent) {
        self(event);
    }
}

/// A sink that discards everything.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopHealthSink;

impl PluginHealthSink for NoopHealthSink {
    fn record(&self, _event: HealthEvent) {}
}

/// Who an event is about. Stable across restarts (no PID).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub struct HealthSubject {
    /// The owner embedding the host.
    pub owner: OwnerInstance,
    /// The `(plugin, isolation scope)` child.
    pub child: ChildKey,
    /// The installed package.
    pub package: PackageIdentity,
    /// The pinned executable digest.
    pub executable_digest: Digest,
}

impl HealthSubject {
    /// The stable correlation key for a level-triggered condition:
    /// `<owner role>/<owner instance>/<plugin>/<isolation scope>`.
    pub fn correlation_key(&self) -> String {
        format!(
            "{}/{}/{}/{}",
            self.owner.role, self.owner.instance, self.child.plugin, self.child.scope
        )
    }
}

/// Which occurrence an event belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub struct HealthGeneration {
    /// The child plan revision (launch + restart-policy digest).
    pub plan_revision: Digest,
    /// The crash episode (0 before the first crash).
    pub crash_episode: u64,
    /// The process generation (1 for the first spawn; never reused).
    pub process_generation: u64,
}

/// One health event.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HealthEvent {
    /// Who.
    pub subject: HealthSubject,
    /// Which occurrence.
    pub generation: HealthGeneration,
    /// Wall-clock time of the event.
    pub at: SystemTime,
    /// What happened.
    pub kind: HealthEventKind,
}

/// Telemetry or a level transition.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum HealthEventKind {
    /// Audit/metrics only; never a user-facing condition by itself.
    Telemetry(Telemetry),
    /// A change of the level-triggered persistent condition.
    Transition(HealthTransition),
}

/// Telemetry facts.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Telemetry {
    /// A child process was spawned (PID is diagnostic only).
    Spawned {
        /// OS process id.
        pid: u32,
        /// Whether this spawn is a half-open probe of an open circuit.
        probe: bool,
    },
    /// The child completed its handshake.
    Ready {
        /// The negotiated protocol.
        protocol: ProtocolVersion,
        /// The negotiated in-flight concurrency.
        max_in_flight: u32,
    },
    /// The child's generation ended unexpectedly (a crash).
    Exited(ExitReport),
    /// A replacement is scheduled.
    RestartScheduled {
        /// Restarts used in this episode, including this one.
        attempt: u32,
        /// Delay before the replacement starts.
        delay: Duration,
        /// Whether the replacement is a half-open probe.
        probe: bool,
    },
    /// The child was halted: no automatic restart until a reset.
    Halted {
        /// Why.
        reason: PersistentReason,
    },
    /// A request missed its deadline because of the child: it was written and
    /// went unanswered, or it starved in the queue while the child was not
    /// reading its stdin or held every in-flight slot with abandoned requests.
    DeadlineMissed {
        /// Consecutive misses on this generation.
        consecutive: u32,
    },
    /// The owner reset an open circuit.
    CircuitReset,
    /// The child was stopped intentionally (owner stop / shutdown).
    Stopped,
    /// A generation's teardown could not confirm, within its bound, that
    /// every process of its tree is dead (and, with a cgroup, that the
    /// cgroup is empty and removed): members may survive. The `warn` trace
    /// names the cause.
    RetirementUnconfirmed,
    /// The owner dropped the host and the synchronous kill of a live
    /// generation could not prove its tree dead: members may survive the
    /// drop.
    KillUnconfirmed,
}

/// Bounded description of an ended generation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExitReport {
    /// Why the generation ended.
    pub fault: FaultKind,
    /// The root process's exit status, when known.
    pub exit: Option<ExitStatusInfo>,
    /// How long the generation ran.
    pub uptime: Duration,
    /// Stderr counters (no content).
    pub stderr: StderrStats,
}

/// A process exit status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub struct ExitStatusInfo {
    /// The exit code (on Windows, the full 32-bit status, e.g. an NTSTATUS).
    pub code: Option<i64>,
    /// The terminating signal (unix).
    pub signal: Option<i32>,
}

/// Stderr volume counters for a child slot.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize)]
pub struct StderrStats {
    /// Bytes currently retained in the bounded tail.
    pub retained_bytes: u64,
    /// Bytes ever read from the child's stderr (all generations).
    pub total_bytes: u64,
    /// Bytes discarded because the tail is bounded.
    pub discarded_bytes: u64,
}

/// Why a generation ended. Payload-free.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FaultKind {
    /// The process could not be started.
    SpawnFailed,
    /// The handshake did not complete within `handshake-timeout-ms`.
    HandshakeTimeout,
    /// The adapter rejected the handshake result, or the child answered the
    /// handshake with an error.
    HandshakeRejected(HandshakeRejection),
    /// The child broke the transport rules.
    ProtocolViolation(ViolationKind),
    /// The root process exited on its own.
    UnexpectedExit,
    /// The child closed stdout while running.
    StdoutClosed,
    /// The owner subscribed to inbound messages but the child out-produced
    /// `inbound-queue-capacity`.
    InboundOverflow,
    /// `deadline-misses-before-kill` consecutive deadline misses (a written
    /// request, or a queued one starved by the child, expired unanswered).
    Unresponsive,
    /// A written request its owner abandoned (deadline, cancellation or a
    /// dropped request future) was still unanswered when `abandon-grace-ms`
    /// ran out: the child kept an in-flight slot for work nobody wants.
    AbandonedUnanswered,
}

impl std::fmt::Display for FaultKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SpawnFailed => f.write_str("spawn failed"),
            Self::HandshakeTimeout => f.write_str("handshake timed out"),
            Self::HandshakeRejected(reason) => write!(f, "handshake rejected ({reason:?})"),
            Self::ProtocolViolation(kind) => write!(f, "protocol violation ({kind})"),
            Self::UnexpectedExit => f.write_str("unexpected exit"),
            Self::StdoutClosed => f.write_str("stdout closed"),
            Self::InboundOverflow => f.write_str("inbound queue overflow"),
            Self::Unresponsive => f.write_str("unresponsive (deadline misses)"),
            Self::AbandonedUnanswered => f.write_str("abandoned request left unanswered"),
        }
    }
}

/// A change of the persistent, level-triggered condition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum HealthTransition {
    /// The condition became persistent (once per crash episode).
    CrashLoop {
        /// Threshold, budget exhaustion or integrity failure.
        reason: PersistentReason,
        /// Crashes inside the window when it was raised.
        crashes_in_window: u32,
        /// Restarts used in the episode when it was raised.
        restarts_in_episode: u32,
    },
    /// A child stayed ready for the stable-recovery interval: clear.
    Recovered {
        /// The configured interval it was stable for.
        stable_for: Duration,
    },
    /// The owner intentionally retired the child while the condition was
    /// asserted: clear (not a recovery).
    Retired,
}
