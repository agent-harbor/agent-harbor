// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Typed recovery evidence (Agent Session Supervision §5 and §8) and the
//! conservative classification of a raw process termination.
//!
//! The supervisor selects one action from evidence (§5). Each row of the §5
//! table is one [`RecoveryEvidenceClass`], and a [`RecoveryEvidence`] value
//! carries the facts that row requires: a maintenance checkpoint carries a
//! committed maintenance intent or checkpoint event, an OOM carries the
//! authoritative source that proved it, a host restart carries both boot
//! identities. A value that lacks them cannot be constructed or deserialized.
//!
//! Two rules of the specification are enforced here rather than left to each
//! caller:
//!
//! - **OOM only from authoritative evidence** (§5, "OOM-specific wording is
//!   forbidden without authoritative OOM evidence"). [`classify_termination`]
//!   selects [`RecoveryCause::ConfirmedOom`] only when an [`OomEvidenceSource`]
//!   from the kernel, a cgroup, the service manager, a Windows Job Object or
//!   the provider attributes the termination to an OOM kill. `SIGKILL`, or an
//!   exit status of 137 (`128 + SIGKILL`), without such evidence is a generic
//!   [`RecoveryCause::UnexpectedTermination`]: the OOM killer is only one of
//!   the senders of `SIGKILL`.
//! - **A termination is never completion** (SS-2, §8). Of the
//!   [`TerminalObservation`]s a classification path can make, only a
//!   [`CompletionProof`] or an authorized [`TerminalAction`] is a candidate
//!   terminal fact; a process exit (whatever its status), a closed PTY, the
//!   end of a recorder's stream, a lost recorder and a daemon restart are
//!   observations of the execution, which [`TerminalObservation::recovery_evidence`]
//!   maps to the §5 evidence they are. Whether a candidate proof completes the
//!   session is decided by the selected capability revision
//!   (`ah-recovery-capability`).
//!
//! A zero exit without a completion proof is its own class,
//! [`RecoveryEvidenceClass::ZeroExitWithoutProof`]. It is not completion
//! (SS-2, §8) and it is not OOM or crash evidence (§5). By the operator
//! decision of 2026-11-23 (SS-15) it is a wait for the manager, in the family
//! of the turn end (SS-11): the session waits for the operator or the main
//! manager, its obligation stays open, and nothing restarts it. So the class
//! proves no [`RecoveryCause`], and [`RecoveryEvidenceClass::waits_for_operator`]
//! says what it is instead.
//!
//! Two classes record the races of a session continuation operation (§5
//! "Transition and fork evidence", §7.8), so the supervisor and the store's
//! terminal write judge them from the same typed record as every other row:
//! [`RecoveryEvidenceClass::ContinuationSourceFenced`] (an admitted in-place
//! continuation operation fenced the source generation, and owns the session
//! until it commits its target or rolls back) and
//! [`RecoveryEvidenceClass::StaleContinuationProof`] (a completion proof or a
//! terminal end presented for a generation a transition superseded, or for a
//! fork child, which is refused and closes nothing). Neither proves a
//! [`RecoveryCause`] or selects an instruction.

use serde::{Deserialize, Serialize};
use std::fmt;

use super::{
    CompletionProof, Initiator, RecoveryCause, TerminalAction, require_non_empty,
    validate_completion_proof, validate_initiator, validate_terminal_action,
};

/// The request under which a supervised session whose execution exited with
/// status 0 without a completion proof waits for the manager (SS-15): the
/// `request` of its awaiting-input pair, which names the reason of the inbox
/// item.
pub const ZERO_EXIT_WITHOUT_PROOF_WAIT_REQUEST: &str =
    "supervision:exited-0-without-completion-proof";

/// The reason shown to the operator for that wait (SS-15).
pub const ZERO_EXIT_WITHOUT_PROOF_REASON: &str = "exited 0 without a completion proof";

/// A recovery-evidence record that does not carry the facts its §5 row
/// requires.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RecoveryEvidenceError {
    #[error("recovery evidence field `{0}` must not be empty")]
    EmptyField(&'static str),
    #[error("recovery evidence is invalid: {0}")]
    InvalidState(String),
    #[error("planned maintenance needs a committed maintenance intent or checkpoint event")]
    MaintenanceIntentRequired,
    #[error("a host boot identity change needs two different boot identities")]
    BootIdentityUnchanged,
    #[error("OOM evidence is not authoritative for this termination: {0}")]
    OomNotAttributable(OomAttributionError),
    #[error("crash evidence does not show a crash: {0}")]
    NotACrash(&'static str),
}

impl From<super::SupervisionStateError> for RecoveryEvidenceError {
    fn from(error: super::SupervisionStateError) -> Self {
        match error {
            super::SupervisionStateError::EmptyField(field) => Self::EmptyField(field),
            other => Self::InvalidState(other.to_string()),
        }
    }
}

fn non_empty(value: &str, field: &'static str) -> Result<(), RecoveryEvidenceError> {
    require_non_empty(value, field).map_err(RecoveryEvidenceError::from)
}

// ---------------------------------------------------------------------------
// Raw termination observations
// ---------------------------------------------------------------------------

/// A signal that ended a process, named rather than numbered: POSIX signal
/// numbers differ between systems (`SIGBUS` is 7 on Linux and 10 on macOS),
/// so a recorded number is only meaningful on the host that observed it.
/// [`TerminationSignal::from_raw`] reads this host's numbering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "name", rename_all = "snake_case")]
pub enum TerminationSignal {
    Kill,
    Term,
    Hup,
    Int,
    Quit,
    Segv,
    Bus,
    Abrt,
    Ill,
    Fpe,
    Trap,
    Sys,
    /// Any other signal, by this host's number.
    Other {
        number: i32,
    },
}

impl TerminationSignal {
    /// Name `number` with this host's signal numbering. Windows has no
    /// signals, so every number is [`TerminationSignal::Other`] there.
    pub fn from_raw(number: i32) -> Self {
        #[cfg(unix)]
        {
            const NAMED: &[(libc::c_int, TerminationSignal)] = &[
                (libc::SIGKILL, TerminationSignal::Kill),
                (libc::SIGTERM, TerminationSignal::Term),
                (libc::SIGHUP, TerminationSignal::Hup),
                (libc::SIGINT, TerminationSignal::Int),
                (libc::SIGQUIT, TerminationSignal::Quit),
                (libc::SIGSEGV, TerminationSignal::Segv),
                (libc::SIGBUS, TerminationSignal::Bus),
                (libc::SIGABRT, TerminationSignal::Abrt),
                (libc::SIGILL, TerminationSignal::Ill),
                (libc::SIGFPE, TerminationSignal::Fpe),
                (libc::SIGTRAP, TerminationSignal::Trap),
                (libc::SIGSYS, TerminationSignal::Sys),
            ];
            if let Some((_, signal)) = NAMED.iter().find(|(raw, _)| *raw == number) {
                return *signal;
            }
        }
        Self::Other { number }
    }

    /// Whether the signal is a crash: the kernel delivers it to a process
    /// for a fault of its own (an invalid memory access, an illegal or
    /// trapping instruction, an arithmetic fault, a bad system call) or the
    /// process raises it on an internal failure (`abort`). `SIGKILL`,
    /// `SIGTERM`, `SIGHUP`, `SIGINT` and `SIGQUIT` are sent to a process from
    /// outside, so they name who ended it, not that it crashed.
    pub fn is_crash(self) -> bool {
        matches!(
            self,
            Self::Segv | Self::Bus | Self::Abrt | Self::Ill | Self::Fpe | Self::Trap | Self::Sys
        )
    }
}

/// How a process ended, as its parent (or a recorder standing in for it)
/// observed it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProcessTermination {
    /// The process exited with this status.
    Exited { code: i32 },
    /// The process was ended by this signal.
    Signaled {
        signal: TerminationSignal,
        core_dumped: bool,
    },
}

/// The shell convention for a process ended by a signal: its parent shell
/// exits `128 + N`. Only statuses that name a signal this host knows are read
/// this way.
const SHELL_SIGNAL_EXIT_BASE: i32 = 128;

impl ProcessTermination {
    /// Build from a [`std::process::ExitStatus`], keeping the signal on Unix.
    pub fn from_exit_status(status: std::process::ExitStatus) -> Option<Self> {
        if let Some(code) = status.code() {
            return Some(Self::Exited { code });
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            if let Some(signal) = status.signal() {
                return Some(Self::Signaled {
                    signal: TerminationSignal::from_raw(signal),
                    core_dumped: status.core_dumped(),
                });
            }
        }
        None
    }

    /// The signal this termination names: the signal itself, or the signal a
    /// `128 + N` exit status reports by the shell convention. The convention
    /// is not proof (a program may exit 137 by choice), which is why it is
    /// only ever read as the weaker, generic cause unless `N` is a crash.
    pub fn named_signal(self) -> Option<TerminationSignal> {
        match self {
            Self::Signaled { signal, .. } => Some(signal),
            Self::Exited { code } => {
                let number = code.checked_sub(SHELL_SIGNAL_EXIT_BASE)?;
                if number <= 0 {
                    return None;
                }
                match TerminationSignal::from_raw(number) {
                    TerminationSignal::Other { .. } => None,
                    named => Some(named),
                }
            }
        }
    }

    /// Whether the process was ended by `SIGKILL`, the only signal the
    /// kernel OOM killer sends: directly, or as exit status 137.
    pub fn is_kill(self) -> bool {
        self.named_signal() == Some(TerminationSignal::Kill)
    }
}

/// A Windows Job Object memory-limit notification
/// (`JOBOBJECT_ASSOCIATE_COMPLETION_PORT` messages,
/// <https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-jobobject_associate_completion_port>).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobObjectMemoryLimit {
    /// `JOB_OBJECT_MSG_JOB_MEMORY_LIMIT`: the job's committed memory reached
    /// its limit.
    JobMemoryLimit,
    /// `JOB_OBJECT_MSG_PROCESS_MEMORY_LIMIT`: a process of the job reached
    /// its per-process limit.
    ProcessMemoryLimit,
}

/// Where authoritative OOM evidence came from (§5: "Kernel, cgroup, Job
/// Object, or provider evidence proves OOM"). The source is recorded with
/// the cause, so an OOM claim always says what proved it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case")]
pub enum OomEvidenceSource {
    /// The kernel's OOM-kill record naming the victim process
    /// (`Out of memory: Killed process <pid>` / `oom-kill:` in the kernel
    /// log, <https://docs.kernel.org/admin-guide/mm/concepts.html#oom-killer>).
    KernelOomKill {
        victim_pid: u32,
        boot_id: String,
        record: String,
    },
    /// Counters of a cgroup v2 `memory.events` file read before and after
    /// the execution (`oom_kill`: processes the OOM killer killed in the
    /// cgroup's subtree; `oom_group_kill`: times the whole group was killed,
    /// <https://docs.kernel.org/admin-guide/cgroup-v2.html#memory-interface-files>).
    CgroupMemoryEvents {
        cgroup: String,
        oom_kill_before: u64,
        oom_kill_after: u64,
        oom_group_kill_before: u64,
        oom_group_kill_after: u64,
    },
    /// The service manager's result for the unit that ran the execution.
    /// systemd reports `oom-kill` when the kernel or `systemd-oomd` killed
    /// the unit for memory
    /// (<https://www.freedesktop.org/software/systemd/man/latest/systemd.exec.html>,
    /// `$SERVICE_RESULT`).
    SystemdServiceResult { unit: String, result: String },
    /// A memory-limit notification of the Windows Job Object that contained
    /// the execution. This is the record a detector produces; no milestone
    /// deliverable owns production detection yet.
    WindowsJobObject {
        job: String,
        limit: JobObjectMemoryLimit,
    },
    /// The provider of a remote execution states the job ended out of memory.
    Provider {
        provider: String,
        remote_identity: String,
        provider_reason: String,
    },
}

/// The systemd service result that names an OOM kill.
pub const SYSTEMD_OOM_KILL_RESULT: &str = "oom-kill";

/// Why an [`OomEvidenceSource`] does not prove the observed termination was
/// an OOM kill.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OomAttributionError {
    #[error("field `{0}` is empty")]
    EmptyField(&'static str),
    #[error("the kernel record names pid {victim_pid}, not the observed process {observed:?}")]
    KernelVictimMismatch {
        victim_pid: u32,
        observed: Option<u32>,
    },
    #[error("the cgroup's oom_kill and oom_group_kill counters did not increase")]
    CgroupCountersUnchanged,
    #[error("a cgroup counter went backwards")]
    CgroupCountersRegressed,
    #[error(
        "the cgroup's OOM killer killed a process, but the observed process was not ended by SIGKILL"
    )]
    CgroupKillNotTheObservedProcess,
    #[error("the service result is `{0}`, not `oom-kill`")]
    ServiceResultNotOom(String),
}

impl OomEvidenceSource {
    /// Whether this evidence proves that the termination of process `pid`,
    /// observed as `termination`, was an OOM kill.
    ///
    /// - A kernel record must name the observed process.
    /// - A cgroup's `oom_group_kill` increase proves the whole group,
    ///   execution included, was killed. An `oom_kill` increase alone proves
    ///   only that some process of the subtree was killed, so it is attributed
    ///   to the execution only when the execution was itself ended by
    ///   `SIGKILL`: a tool the agent ran may be the victim while the agent
    ///   exits by itself.
    /// - The service manager's `oom-kill` result, a Job Object memory-limit
    ///   notification and a provider's out-of-memory statement are each about
    ///   the unit, job or remote job of this execution.
    pub fn attributes(
        &self,
        pid: Option<u32>,
        termination: Option<ProcessTermination>,
    ) -> Result<(), OomAttributionError> {
        match self {
            Self::KernelOomKill {
                victim_pid,
                boot_id,
                record,
            } => {
                require(boot_id, "boot_id")?;
                require(record, "record")?;
                if Some(*victim_pid) != pid {
                    return Err(OomAttributionError::KernelVictimMismatch {
                        victim_pid: *victim_pid,
                        observed: pid,
                    });
                }
                Ok(())
            }
            Self::CgroupMemoryEvents {
                cgroup,
                oom_kill_before,
                oom_kill_after,
                oom_group_kill_before,
                oom_group_kill_after,
            } => {
                require(cgroup, "cgroup")?;
                if oom_kill_after < oom_kill_before || oom_group_kill_after < oom_group_kill_before
                {
                    return Err(OomAttributionError::CgroupCountersRegressed);
                }
                if oom_group_kill_after > oom_group_kill_before {
                    return Ok(());
                }
                if oom_kill_after == oom_kill_before {
                    return Err(OomAttributionError::CgroupCountersUnchanged);
                }
                if termination.is_some_and(ProcessTermination::is_kill) {
                    Ok(())
                } else {
                    Err(OomAttributionError::CgroupKillNotTheObservedProcess)
                }
            }
            Self::SystemdServiceResult { unit, result } => {
                require(unit, "unit")?;
                if result == SYSTEMD_OOM_KILL_RESULT {
                    Ok(())
                } else {
                    Err(OomAttributionError::ServiceResultNotOom(result.clone()))
                }
            }
            Self::WindowsJobObject { job, .. } => require(job, "job"),
            Self::Provider {
                provider,
                remote_identity,
                provider_reason,
            } => {
                require(provider, "provider")?;
                require(remote_identity, "remote_identity")?;
                require(provider_reason, "provider_reason")
            }
        }
    }
}

fn require(value: &str, field: &'static str) -> Result<(), OomAttributionError> {
    if value.trim().is_empty() {
        Err(OomAttributionError::EmptyField(field))
    } else {
        Ok(())
    }
}

/// A record that the agent panicked or raised an uncaught fatal error, from
/// a source that states it (a panic hook, an agent's own crash report).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PanicEvidence {
    /// Where the record came from.
    pub source: String,
    /// A redacted one-line summary.
    pub summary: String,
}

/// Everything a classification path observed about one execution's end.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminationObservation {
    /// The execution's process, when known.
    pub pid: Option<u32>,
    /// How it ended; `None` when it vanished without an observed status
    /// (it was not this observer's child, or the observer was lost too).
    pub termination: Option<ProcessTermination>,
    /// Candidate OOM evidence, each checked by [`OomEvidenceSource::attributes`].
    pub oom_evidence: Vec<OomEvidenceSource>,
    pub panic: Option<PanicEvidence>,
}

// ---------------------------------------------------------------------------
// Recovery evidence (§5 rows)
// ---------------------------------------------------------------------------

/// What a crash was proven by (§5: "Crash signal, panic evidence, or
/// explicit abnormal process result").
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CrashEvidence {
    /// A crash signal ([`TerminationSignal::is_crash`]), delivered or
    /// reported by a `128 + N` exit status.
    Signal {
        signal: TerminationSignal,
        termination: ProcessTermination,
    },
    Panic {
        panic: PanicEvidence,
    },
    /// A non-zero exit status that names no signal: the agent ended itself
    /// with a failure (SS-6: a non-zero exit code that no stop explains).
    AbnormalExit {
        code: i32,
    },
}

/// Why liveness or a request outcome cannot be decided (§5 last row).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AmbiguityKind {
    /// Whether the execution still runs is not known: its recorder's stream
    /// ended or its connection was lost, or the daemon restarted, and no
    /// observation of the process itself was made.
    ExecutionLiveness,
    /// Whether a request reached the agent or provider is not known.
    RequestOutcome,
}

/// The evidence classes of §5, one per row of its table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryEvidenceClass {
    CompletionProof,
    AuthorizedTerminalAction,
    AwaitingInput,
    Suspended,
    SameEpochReconnect,
    PlannedUpgradeSurvivingExecution,
    ProviderActiveRemoteIdentity,
    HostBootIdentityChanged,
    ConfirmedOom,
    Crash,
    VanishedProcess,
    /// The execution exited with status 0 and no completion proof. A wait
    /// for the manager (SS-15, operator decision 2026-11-23): kept dormant
    /// like a turn end, never completed and never restarted automatically
    /// ([`RecoveryEvidenceClass::waits_for_operator`]).
    ZeroExitWithoutProof,
    PlannedMaintenanceCheckpoint,
    Ambiguous,
    /// An admitted in-place continuation operation (§7.5) fenced the
    /// session's source generation (§5 "Transition and fork evidence",
    /// §7.8). The end, loss or disappearance of that generation's execution
    /// is not a recovery incident: the operation owns the session until it
    /// commits its target or rolls back durably. Proves no cause and selects
    /// no instruction.
    ContinuationSourceFenced,
    /// A completion proof, or a terminal end observed of an execution, that
    /// names a generation an admitted transition superseded, or the parent's
    /// identities for a fork child (§5, §7.6, §7.8). It is refused and
    /// recorded; it never closes the transitioned generation or the child,
    /// and it proves no cause.
    StaleContinuationProof,
}

impl RecoveryEvidenceClass {
    pub const ALL: [Self; 16] = [
        Self::CompletionProof,
        Self::AuthorizedTerminalAction,
        Self::AwaitingInput,
        Self::Suspended,
        Self::SameEpochReconnect,
        Self::PlannedUpgradeSurvivingExecution,
        Self::ProviderActiveRemoteIdentity,
        Self::HostBootIdentityChanged,
        Self::ConfirmedOom,
        Self::Crash,
        Self::VanishedProcess,
        Self::ZeroExitWithoutProof,
        Self::PlannedMaintenanceCheckpoint,
        Self::Ambiguous,
        Self::ContinuationSourceFenced,
        Self::StaleContinuationProof,
    ];

    /// The stable snake-case name of the class, as it is serialized and as
    /// the store's evidence ledger records it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CompletionProof => "completion_proof",
            Self::AuthorizedTerminalAction => "authorized_terminal_action",
            Self::AwaitingInput => "awaiting_input",
            Self::Suspended => "suspended",
            Self::SameEpochReconnect => "same_epoch_reconnect",
            Self::PlannedUpgradeSurvivingExecution => "planned_upgrade_surviving_execution",
            Self::ProviderActiveRemoteIdentity => "provider_active_remote_identity",
            Self::HostBootIdentityChanged => "host_boot_identity_changed",
            Self::ConfirmedOom => "confirmed_oom",
            Self::Crash => "crash",
            Self::VanishedProcess => "vanished_process",
            Self::ZeroExitWithoutProof => "zero_exit_without_proof",
            Self::PlannedMaintenanceCheckpoint => "planned_maintenance_checkpoint",
            Self::Ambiguous => "ambiguous",
            Self::ContinuationSourceFenced => "continuation_source_fenced",
            Self::StaleContinuationProof => "stale_continuation_proof",
        }
    }

    /// The recovery cause this evidence proves, for the classes that are a
    /// recovery incident (§5 rows whose action restores and resumes). The
    /// other classes close the session, keep it dormant, adopt or reconnect
    /// a surviving execution, or preserve state while ambiguous: none of
    /// them is a cause to recover from.
    ///
    /// [`Self::ZeroExitWithoutProof`] proves no cause either: it is a wait
    /// for the manager (SS-15), which nothing recovers from automatically
    /// ([`Self::waits_for_operator`]).
    pub fn recovery_cause(self) -> Option<RecoveryCause> {
        match self {
            Self::HostBootIdentityChanged => Some(RecoveryCause::SystemRestart),
            Self::ConfirmedOom => Some(RecoveryCause::ConfirmedOom),
            Self::Crash => Some(RecoveryCause::AgentCrash),
            Self::VanishedProcess => Some(RecoveryCause::UnexpectedTermination),
            Self::PlannedMaintenanceCheckpoint => Some(RecoveryCause::PlannedMaintenance),
            Self::CompletionProof
            | Self::AuthorizedTerminalAction
            | Self::AwaitingInput
            | Self::Suspended
            | Self::SameEpochReconnect
            | Self::PlannedUpgradeSurvivingExecution
            | Self::ProviderActiveRemoteIdentity
            | Self::ZeroExitWithoutProof
            | Self::Ambiguous
            // A fenced source generation is the continuation operation's to
            // continue or roll back, and a stale proof is refused (§5
            // "Transition and fork evidence"): neither is a cause to recover
            // from.
            | Self::ContinuationSourceFenced
            | Self::StaleContinuationProof => None,
        }
    }

    /// Whether this evidence is a wait for the operator or the main manager:
    /// the session is kept dormant and addressable awaiting input, its
    /// obligation stays open, and no recovery starts (§5 row "awaiting input
    /// or suspended").
    ///
    /// A turn end ([`Self::AwaitingInput`], SS-11) and an exit with status 0
    /// without a completion proof ([`Self::ZeroExitWithoutProof`], SS-15,
    /// operator decision 2026-11-23) are both such waits. The manager or the
    /// operator then resumes the session with an instruction or closes it
    /// through an authorized terminal action (SS-2).
    pub fn waits_for_operator(self) -> bool {
        matches!(self, Self::AwaitingInput | Self::ZeroExitWithoutProof)
    }

    /// Whether this class may be committed as the session's terminal fact
    /// (§5 first row, SS-2). For a completion proof that is still subject to
    /// the selected capability revision accepting its kind (§8).
    pub fn is_terminal_candidate(self) -> bool {
        matches!(self, Self::CompletionProof | Self::AuthorizedTerminalAction)
    }
}

/// The facts of one §5 evidence row, unvalidated. Use [`RecoveryEvidence`],
/// which only holds a record that carries what its row requires.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "class", rename_all = "snake_case")]
pub enum RecoveryEvidenceRecord {
    CompletionProof {
        proof: CompletionProof,
    },
    AuthorizedTerminalAction {
        action: TerminalAction,
    },
    /// The agent ended its turn and waits for input (a turn-end signal or a
    /// question it asked).
    AwaitingInput {
        turn_end_event_id: String,
    },
    /// An authorized actor or policy parked the session.
    Suspended {
        suspension_id: String,
        initiator: Initiator,
    },
    /// The current-epoch execution reconnected during salvage.
    SameEpochReconnect {
        execution_epoch: u64,
        execution_identity: String,
    },
    /// A planned daemon upgrade handed a surviving execution over.
    PlannedUpgradeSurvivingExecution {
        handoff_id: String,
        upgrade_generation: u64,
        execution_epoch: u64,
        execution_identity: String,
    },
    /// The provider reports the recorded remote job or thread active.
    ProviderActiveRemoteIdentity {
        remote_identity: String,
        provider_state: String,
    },
    /// The host booted since the local execution was recorded, so it could
    /// not have survived. A boot change is evidence of a restart, never of
    /// an OOM (§5).
    HostBootIdentityChanged {
        recorded_boot_id: String,
        current_boot_id: String,
    },
    ConfirmedOom {
        source: OomEvidenceSource,
        pid: Option<u32>,
        termination: Option<ProcessTermination>,
    },
    Crash {
        crash: CrashEvidence,
    },
    /// The process is gone and nothing stronger says why.
    VanishedProcess {
        termination: Option<ProcessTermination>,
    },
    /// The process exited with status 0 and no completion proof was
    /// observed. See [`RecoveryEvidenceClass::ZeroExitWithoutProof`].
    ZeroExitWithoutProof {
        termination: ProcessTermination,
    },
    /// A committed maintenance intent or checkpoint event stopped the
    /// execution (§5: classification requires one of them).
    PlannedMaintenanceCheckpoint {
        maintenance_intent_id: Option<String>,
        checkpoint_event_id: Option<String>,
    },
    Ambiguous {
        ambiguity: AmbiguityKind,
        detail: String,
    },
    /// See [`RecoveryEvidenceClass::ContinuationSourceFenced`]. The record
    /// names the operation and the fenced source generation (its execution
    /// epoch).
    ContinuationSourceFenced {
        operation_id: String,
        fenced_execution_epoch: u64,
    },
    /// See [`RecoveryEvidenceClass::StaleContinuationProof`]. The record
    /// keeps what was presented and the generation or fork child it was
    /// presented for.
    StaleContinuationProof {
        /// A completion proof, or the terminal end of an execution (a process
        /// exit or a closed PTY). Nothing else is presented as a proof: an
        /// authorized terminal action is no proof (terminal control of a
        /// transitioning session goes through the operation's rollback,
        /// SS-14), a turn end is a wait (SS-11), and the end of a recorder's
        /// stream, a lost recorder or a daemon restart observe nothing of
        /// the execution (§5).
        presented: TerminalObservation,
        presented_for: StaleContinuationTarget,
    },
}

/// What a [`RecoveryEvidenceRecord::StaleContinuationProof`] was presented
/// for (§5 "Transition and fork evidence", §7.8).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "target", rename_all = "snake_case")]
pub enum StaleContinuationTarget {
    /// The source generation an admitted in-place operation fenced and
    /// superseded.
    SupersededGeneration {
        operation_id: String,
        superseded_execution_epoch: u64,
    },
    /// A fork child, for which a proof naming the parent's identities was
    /// presented.
    ForkChild {
        operation_id: String,
        child_session_id: String,
    },
}

impl StaleContinuationTarget {
    /// The continuation operation that made the proof stale.
    pub fn operation_id(&self) -> &str {
        match self {
            Self::SupersededGeneration { operation_id, .. }
            | Self::ForkChild { operation_id, .. } => operation_id,
        }
    }
}

impl RecoveryEvidenceRecord {
    pub fn class(&self) -> RecoveryEvidenceClass {
        match self {
            Self::CompletionProof { .. } => RecoveryEvidenceClass::CompletionProof,
            Self::AuthorizedTerminalAction { .. } => {
                RecoveryEvidenceClass::AuthorizedTerminalAction
            }
            Self::AwaitingInput { .. } => RecoveryEvidenceClass::AwaitingInput,
            Self::Suspended { .. } => RecoveryEvidenceClass::Suspended,
            Self::SameEpochReconnect { .. } => RecoveryEvidenceClass::SameEpochReconnect,
            Self::PlannedUpgradeSurvivingExecution { .. } => {
                RecoveryEvidenceClass::PlannedUpgradeSurvivingExecution
            }
            Self::ProviderActiveRemoteIdentity { .. } => {
                RecoveryEvidenceClass::ProviderActiveRemoteIdentity
            }
            Self::HostBootIdentityChanged { .. } => RecoveryEvidenceClass::HostBootIdentityChanged,
            Self::ConfirmedOom { .. } => RecoveryEvidenceClass::ConfirmedOom,
            Self::Crash { .. } => RecoveryEvidenceClass::Crash,
            Self::VanishedProcess { .. } => RecoveryEvidenceClass::VanishedProcess,
            Self::ZeroExitWithoutProof { .. } => RecoveryEvidenceClass::ZeroExitWithoutProof,
            Self::PlannedMaintenanceCheckpoint { .. } => {
                RecoveryEvidenceClass::PlannedMaintenanceCheckpoint
            }
            Self::Ambiguous { .. } => RecoveryEvidenceClass::Ambiguous,
            Self::ContinuationSourceFenced { .. } => {
                RecoveryEvidenceClass::ContinuationSourceFenced
            }
            Self::StaleContinuationProof { .. } => RecoveryEvidenceClass::StaleContinuationProof,
        }
    }

    fn validate(&self) -> Result<(), RecoveryEvidenceError> {
        match self {
            Self::CompletionProof { proof } => Ok(validate_completion_proof(proof)?),
            Self::AuthorizedTerminalAction { action } => Ok(validate_terminal_action(action)?),
            Self::AwaitingInput { turn_end_event_id } => {
                non_empty(turn_end_event_id, "turn_end_event_id")
            }
            Self::Suspended {
                suspension_id,
                initiator,
            } => {
                non_empty(suspension_id, "suspension_id")?;
                Ok(validate_initiator(initiator)?)
            }
            Self::SameEpochReconnect {
                execution_identity, ..
            } => non_empty(execution_identity, "execution_identity"),
            Self::PlannedUpgradeSurvivingExecution {
                handoff_id,
                execution_identity,
                ..
            } => {
                non_empty(handoff_id, "handoff_id")?;
                non_empty(execution_identity, "execution_identity")
            }
            Self::ProviderActiveRemoteIdentity {
                remote_identity,
                provider_state,
            } => {
                non_empty(remote_identity, "remote_identity")?;
                non_empty(provider_state, "provider_state")
            }
            Self::HostBootIdentityChanged {
                recorded_boot_id,
                current_boot_id,
            } => {
                non_empty(recorded_boot_id, "recorded_boot_id")?;
                non_empty(current_boot_id, "current_boot_id")?;
                if recorded_boot_id == current_boot_id {
                    return Err(RecoveryEvidenceError::BootIdentityUnchanged);
                }
                Ok(())
            }
            Self::ConfirmedOom {
                source,
                pid,
                termination,
            } => source
                .attributes(*pid, *termination)
                .map_err(RecoveryEvidenceError::OomNotAttributable),
            Self::Crash { crash } => match crash {
                CrashEvidence::Signal {
                    signal,
                    termination,
                } => {
                    if !signal.is_crash() {
                        return Err(RecoveryEvidenceError::NotACrash(
                            "the signal is not a crash signal",
                        ));
                    }
                    if termination.named_signal() != Some(*signal) {
                        return Err(RecoveryEvidenceError::NotACrash(
                            "the termination does not name the crash signal",
                        ));
                    }
                    Ok(())
                }
                CrashEvidence::Panic { panic } => {
                    non_empty(&panic.source, "panic.source")?;
                    non_empty(&panic.summary, "panic.summary")
                }
                CrashEvidence::AbnormalExit { code } => {
                    if *code == 0 {
                        Err(RecoveryEvidenceError::NotACrash("exit status 0"))
                    } else {
                        Ok(())
                    }
                }
            },
            Self::VanishedProcess { .. } => Ok(()),
            Self::ZeroExitWithoutProof { termination } => {
                if *termination == (ProcessTermination::Exited { code: 0 }) {
                    Ok(())
                } else {
                    Err(RecoveryEvidenceError::InvalidState(format!(
                        "a zero exit without proof records exit status 0, not {termination:?}"
                    )))
                }
            }
            Self::PlannedMaintenanceCheckpoint {
                maintenance_intent_id,
                checkpoint_event_id,
            } => {
                let present = |value: &Option<String>| {
                    value.as_deref().is_some_and(|value| !value.trim().is_empty())
                };
                if present(maintenance_intent_id) || present(checkpoint_event_id) {
                    Ok(())
                } else {
                    Err(RecoveryEvidenceError::MaintenanceIntentRequired)
                }
            }
            Self::Ambiguous { detail, .. } => non_empty(detail, "detail"),
            Self::ContinuationSourceFenced { operation_id, .. } => {
                non_empty(operation_id, "operation_id")
            }
            Self::StaleContinuationProof {
                presented,
                presented_for,
            } => {
                match presented {
                    TerminalObservation::CompletionProof { proof } => {
                        validate_completion_proof(proof)?
                    }
                    TerminalObservation::ProcessExited { .. }
                    | TerminalObservation::PtyClosed { .. } => {}
                    other => {
                        return Err(RecoveryEvidenceError::InvalidState(format!(
                            "a stale continuation proof presents a completion proof or the \
                             terminal end of an execution, not `{}`",
                            other.kind_name()
                        )));
                    }
                }
                match presented_for {
                    StaleContinuationTarget::SupersededGeneration { operation_id, .. } => {
                        non_empty(operation_id, "operation_id")
                    }
                    StaleContinuationTarget::ForkChild {
                        operation_id,
                        child_session_id,
                    } => {
                        non_empty(operation_id, "operation_id")?;
                        non_empty(child_session_id, "child_session_id")
                    }
                }
            }
        }
    }
}

/// One §5 evidence record that carries the facts its row requires. It is
/// validated when built and again when deserialized, so a restored
/// supervisor cannot read, for example, an OOM without its source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RecoveryEvidenceRecord", into = "RecoveryEvidenceRecord")]
pub struct RecoveryEvidence(RecoveryEvidenceRecord);

impl RecoveryEvidence {
    pub fn new(record: RecoveryEvidenceRecord) -> Result<Self, RecoveryEvidenceError> {
        record.validate()?;
        Ok(Self(record))
    }

    pub fn record(&self) -> &RecoveryEvidenceRecord {
        &self.0
    }

    pub fn class(&self) -> RecoveryEvidenceClass {
        self.0.class()
    }

    /// See [`RecoveryEvidenceClass::recovery_cause`].
    pub fn recovery_cause(&self) -> Option<RecoveryCause> {
        self.class().recovery_cause()
    }

    /// The recorded OOM source, for a confirmed OOM.
    pub fn oom_source(&self) -> Option<&OomEvidenceSource> {
        match &self.0 {
            RecoveryEvidenceRecord::ConfirmedOom { source, .. } => Some(source),
            _ => None,
        }
    }
}

impl TryFrom<RecoveryEvidenceRecord> for RecoveryEvidence {
    type Error = RecoveryEvidenceError;

    fn try_from(record: RecoveryEvidenceRecord) -> Result<Self, Self::Error> {
        Self::new(record)
    }
}

impl From<RecoveryEvidence> for RecoveryEvidenceRecord {
    fn from(evidence: RecoveryEvidence) -> Self {
        evidence.0
    }
}

/// Classify how an execution ended, conservatively (§5):
///
/// 1. Authoritative OOM evidence that [attributes](OomEvidenceSource::attributes)
///    the termination selects [`RecoveryCause::ConfirmedOom`] and records its
///    source. Evidence that does not attribute it is ignored.
/// 2. Panic evidence, a crash signal (delivered, or reported as a `128 + N`
///    exit status), or a non-zero exit status that names no signal is a crash.
/// 3. Exit status 0 is [`RecoveryEvidenceClass::ZeroExitWithoutProof`]: not
///    completion (SS-2), not OOM or crash evidence, and no recovery cause: a
///    wait for the manager (SS-15).
/// 4. Everything else is a generic unexpected termination: `SIGKILL` or exit
///    status 137 without OOM evidence, any other signal sent from outside
///    (`SIGTERM`, `SIGHUP`, `SIGINT`, `SIGQUIT`), and a process that vanished
///    without a status.
///
/// A deliberate stop is not decided here: it is the stop record of
/// [Session-Activity-States.md], which a caller consults before it treats an
/// execution's end as a recovery incident at all.
///
/// [Session-Activity-States.md]: ../../../../specs/Session-Activity-States.md
pub fn classify_termination(observation: &TerminationObservation) -> RecoveryEvidence {
    let record = classify_termination_record(observation);
    // Every record built below satisfies its own row's requirements; a
    // failure here is a defect in this function, not in the observation.
    RecoveryEvidence::new(record.clone()).unwrap_or_else(|error| {
        tracing::error!(?record, %error, "termination classification built invalid evidence");
        RecoveryEvidence(RecoveryEvidenceRecord::VanishedProcess {
            termination: observation.termination,
        })
    })
}

fn classify_termination_record(observation: &TerminationObservation) -> RecoveryEvidenceRecord {
    let TerminationObservation {
        pid,
        termination,
        oom_evidence,
        panic,
    } = observation;
    if let Some(source) =
        oom_evidence.iter().find(|source| source.attributes(*pid, *termination).is_ok())
    {
        return RecoveryEvidenceRecord::ConfirmedOom {
            source: source.clone(),
            pid: *pid,
            termination: *termination,
        };
    }
    if let Some(panic) = panic
        .as_ref()
        .filter(|panic| !panic.source.trim().is_empty() && !panic.summary.trim().is_empty())
    {
        return RecoveryEvidenceRecord::Crash {
            crash: CrashEvidence::Panic {
                panic: panic.clone(),
            },
        };
    }
    let Some(termination) = *termination else {
        return RecoveryEvidenceRecord::VanishedProcess { termination: None };
    };
    match (termination, termination.named_signal()) {
        (_, Some(signal)) if signal.is_crash() => RecoveryEvidenceRecord::Crash {
            crash: CrashEvidence::Signal {
                signal,
                termination,
            },
        },
        (_, Some(_)) => RecoveryEvidenceRecord::VanishedProcess {
            termination: Some(termination),
        },
        // Exit status 0 names no signal (`named_signal` reads only 129 and
        // above). It is recorded as what it is and nothing more; see
        // `RecoveryEvidenceClass::ZeroExitWithoutProof`.
        (ProcessTermination::Exited { code: 0 }, None) => {
            RecoveryEvidenceRecord::ZeroExitWithoutProof { termination }
        }
        (ProcessTermination::Exited { code }, None) => RecoveryEvidenceRecord::Crash {
            crash: CrashEvidence::AbnormalExit { code },
        },
        // A signal this host does not name is still a signal from outside
        // or an unknown fault: claim nothing about it.
        (ProcessTermination::Signaled { .. }, None) => RecoveryEvidenceRecord::VanishedProcess {
            termination: Some(termination),
        },
    }
}

// ---------------------------------------------------------------------------
// Terminal observations (completion candidates)
// ---------------------------------------------------------------------------

/// Something a classification path observed at the end of an execution or
/// of a turn. Only [`TerminalObservation::CompletionProof`] and
/// [`TerminalObservation::AuthorizedTerminalAction`] are candidate terminal
/// facts (SS-2); every other variant is an observation of the execution that
/// SS-2 and §8 say is never sufficient by itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TerminalObservation {
    /// The agent process exited, with any status, zero included.
    ProcessExited {
        termination: ProcessTermination,
    },
    /// The agent's PTY closed, with the exit status its recorder saw, if any.
    PtyClosed {
        exit_code: Option<i32>,
    },
    /// The recorder's event stream ended (a clean end of file).
    RecorderEndOfStream,
    /// The recorder's connection was lost and it did not return.
    RecorderDisconnected,
    /// The daemon restarted and found the session's recording without a
    /// recorder.
    DaemonRestarted,
    /// The agent ended a turn (an ACP `stopReason`, a turn-end hook): it
    /// waits for input; the session has not ended.
    TurnEnded {
        signal: String,
    },
    CompletionProof {
        proof: CompletionProof,
    },
    AuthorizedTerminalAction {
        action: TerminalAction,
    },
}

impl TerminalObservation {
    /// A stable name of the observation's kind, for logs and refusals.
    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::ProcessExited { .. } => "process_exited",
            Self::PtyClosed { .. } => "pty_closed",
            Self::RecorderEndOfStream => "recorder_end_of_stream",
            Self::RecorderDisconnected => "recorder_disconnected",
            Self::DaemonRestarted => "daemon_restarted",
            Self::TurnEnded { .. } => "turn_ended",
            Self::CompletionProof { .. } => "completion_proof",
            Self::AuthorizedTerminalAction { .. } => "authorized_terminal_action",
        }
    }

    /// The §5 evidence this observation is. A process exit or a closed PTY
    /// is classified by [`classify_termination`]; the end of a recorder's
    /// stream, a lost recorder and a daemon restart observed nothing about
    /// the process, so its liveness is ambiguous until salvage decides it.
    pub fn recovery_evidence(&self) -> Result<RecoveryEvidence, RecoveryEvidenceError> {
        let ambiguous = |detail: &str| {
            RecoveryEvidence::new(RecoveryEvidenceRecord::Ambiguous {
                ambiguity: AmbiguityKind::ExecutionLiveness,
                detail: detail.to_string(),
            })
        };
        match self {
            Self::ProcessExited { termination } => {
                Ok(classify_termination(&TerminationObservation {
                    termination: Some(*termination),
                    ..TerminationObservation::default()
                }))
            }
            Self::PtyClosed { exit_code } => Ok(classify_termination(&TerminationObservation {
                termination: exit_code.map(|code| ProcessTermination::Exited { code }),
                ..TerminationObservation::default()
            })),
            Self::RecorderEndOfStream => ambiguous("the recorder's event stream ended"),
            Self::RecorderDisconnected => ambiguous("the recorder's connection was lost"),
            Self::DaemonRestarted => ambiguous("the daemon restarted without the recorder"),
            Self::TurnEnded { signal } => {
                RecoveryEvidence::new(RecoveryEvidenceRecord::AwaitingInput {
                    turn_end_event_id: signal.clone(),
                })
            }
            Self::CompletionProof { proof } => {
                RecoveryEvidence::new(RecoveryEvidenceRecord::CompletionProof {
                    proof: proof.clone(),
                })
            }
            Self::AuthorizedTerminalAction { action } => {
                RecoveryEvidence::new(RecoveryEvidenceRecord::AuthorizedTerminalAction {
                    action: action.clone(),
                })
            }
        }
    }
}

impl fmt::Display for TerminalObservation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.kind_name())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SS-15 (operator decision 2026-11-23): an exit with status 0 without a
    /// completion proof is a wait for the manager, as a turn end is (SS-11).
    /// It is classified as its own class, which is no completion candidate
    /// and proves no recovery cause, and it is the only class besides the
    /// turn end that waits for the operator.
    #[test]
    fn a_zero_exit_without_proof_waits_for_the_operator() {
        let evidence = classify_termination(&TerminationObservation {
            pid: Some(4242),
            termination: Some(ProcessTermination::Exited { code: 0 }),
            oom_evidence: Vec::new(),
            panic: None,
        });
        let class = evidence.class();
        assert_eq!(class, RecoveryEvidenceClass::ZeroExitWithoutProof);
        assert!(
            class.waits_for_operator(),
            "{class:?} waits for the operator"
        );
        assert!(
            !class.is_terminal_candidate(),
            "{class:?} completes nothing"
        );
        assert_eq!(class.recovery_cause(), None, "{class:?} restarts nothing");
        let waiting: Vec<_> = RecoveryEvidenceClass::ALL
            .into_iter()
            .filter(|class| class.waits_for_operator())
            .collect();
        assert_eq!(
            waiting,
            [
                RecoveryEvidenceClass::AwaitingInput,
                RecoveryEvidenceClass::ZeroExitWithoutProof
            ]
        );
        // A wait is never also a cause to recover from or a terminal fact.
        for class in waiting {
            assert!(class.recovery_cause().is_none() && !class.is_terminal_candidate());
        }
    }

    /// The stable class name the store's evidence ledger records is the
    /// class's serialized name, for every class.
    #[test]
    fn every_class_name_is_its_serialized_name() {
        for class in RecoveryEvidenceClass::ALL {
            assert_eq!(
                serde_json::to_value(class).expect("a class serializes"),
                serde_json::Value::String(class.as_str().to_string()),
                "{class:?}"
            );
        }
    }

    fn proof(proof_id: &str) -> CompletionProof {
        CompletionProof::ProviderTerminalJob {
            proof_id: proof_id.to_string(),
            job_identity: "provider-job-1".to_string(),
            execution_epoch: 4,
        }
    }

    /// Building a record validates it, and so does reading one back: a
    /// record that fails on `new` must also fail when deserialized, so a
    /// restored supervisor cannot read it either.
    fn refused_when_built_and_when_read(record: RecoveryEvidenceRecord, what: &str) {
        assert!(
            RecoveryEvidence::new(record.clone()).is_err(),
            "built: {what}"
        );
        let json = serde_json::to_string(&record).expect("an unvalidated record serializes");
        assert!(
            serde_json::from_str::<RecoveryEvidence>(&json).is_err(),
            "read: {what}"
        );
    }

    /// §5 "Transition and fork evidence": the fenced source of an admitted
    /// in-place continuation operation is its own class. It names the
    /// operation and the fenced generation, proves no recovery cause, is no
    /// terminal candidate and no wait, and a record without the operation is
    /// refused when built and when read.
    #[test]
    fn test_session_supervision_continuation_source_fenced_evidence_is_typed() {
        let record = RecoveryEvidenceRecord::ContinuationSourceFenced {
            operation_id: "operation-1".to_string(),
            fenced_execution_epoch: 4,
        };
        let evidence = RecoveryEvidence::new(record.clone()).expect("a fenced source is valid");
        let class = evidence.class();
        assert_eq!(class, RecoveryEvidenceClass::ContinuationSourceFenced);
        assert_eq!(class.recovery_cause(), None, "{class:?} proves no cause");
        assert!(!class.is_terminal_candidate() && !class.waits_for_operator());
        let json = serde_json::to_string(&evidence).expect("serializes");
        assert!(
            json.contains("\"class\":\"continuation_source_fenced\""),
            "{json}"
        );
        assert_eq!(
            serde_json::from_str::<RecoveryEvidence>(&json).expect("reads back"),
            evidence
        );
        refused_when_built_and_when_read(
            RecoveryEvidenceRecord::ContinuationSourceFenced {
                operation_id: " ".to_string(),
                fenced_execution_epoch: 4,
            },
            "a fenced source without its operation",
        );
    }

    /// §5 "Transition and fork evidence": a stale continuation proof keeps
    /// what was presented (a completion proof, or the terminal end of an
    /// execution) and the generation or fork child it was presented for. It
    /// proves no cause and is no terminal candidate, so it can close nothing.
    /// A record presenting anything else (an authorized action, a turn end,
    /// a recorder's loss), or naming no operation or child, is refused when
    /// built and when read.
    #[test]
    fn test_session_supervision_stale_continuation_proof_evidence_is_typed() {
        let superseded = StaleContinuationTarget::SupersededGeneration {
            operation_id: "operation-1".to_string(),
            superseded_execution_epoch: 4,
        };
        let fork_child = StaleContinuationTarget::ForkChild {
            operation_id: "operation-2".to_string(),
            child_session_id: "child-1".to_string(),
        };
        for (presented, target) in [
            (
                TerminalObservation::CompletionProof {
                    proof: proof("proof-1"),
                },
                superseded.clone(),
            ),
            (
                TerminalObservation::ProcessExited {
                    termination: ProcessTermination::Exited { code: 0 },
                },
                superseded.clone(),
            ),
            (
                TerminalObservation::PtyClosed { exit_code: None },
                fork_child.clone(),
            ),
            (
                TerminalObservation::CompletionProof {
                    proof: proof("proof-2"),
                },
                fork_child.clone(),
            ),
        ] {
            let evidence = RecoveryEvidence::new(RecoveryEvidenceRecord::StaleContinuationProof {
                presented,
                presented_for: target,
            })
            .expect("a stale proof is valid");
            let class = evidence.class();
            assert_eq!(class, RecoveryEvidenceClass::StaleContinuationProof);
            assert_eq!(class.recovery_cause(), None, "{class:?} proves no cause");
            assert!(!class.is_terminal_candidate() && !class.waits_for_operator());
            let json = serde_json::to_string(&evidence).expect("serializes");
            assert_eq!(
                serde_json::from_str::<RecoveryEvidence>(&json).expect("reads back"),
                evidence
            );
        }
        let stale = |presented, presented_for| RecoveryEvidenceRecord::StaleContinuationProof {
            presented,
            presented_for,
        };
        refused_when_built_and_when_read(
            stale(
                TerminalObservation::AuthorizedTerminalAction {
                    action: crate::session_supervision::TerminalAction {
                        kind: crate::session_supervision::TerminalActionKind::Cancel,
                        action_id: "cancel-1".to_string(),
                        authorization_id: "authorization-1".to_string(),
                        initiator: Initiator {
                            kind: crate::session_supervision::InitiatorKind::Developer,
                            principal_id: "developer-1".to_string(),
                            session_id: None,
                            granted_scope: "session-control".to_string(),
                            request_channel: "rest".to_string(),
                            causation_event_id: "event-1".to_string(),
                        },
                        source_execution_fenced: true,
                    },
                },
                superseded.clone(),
            ),
            "an authorized action presented as a stale proof",
        );
        for presented in [
            TerminalObservation::TurnEnded {
                signal: "stop".to_string(),
            },
            TerminalObservation::RecorderDisconnected,
            TerminalObservation::RecorderEndOfStream,
            TerminalObservation::DaemonRestarted,
        ] {
            let what = format!("{} presented as a stale proof", presented.kind_name());
            refused_when_built_and_when_read(stale(presented, superseded.clone()), &what);
        }
        refused_when_built_and_when_read(
            stale(
                TerminalObservation::CompletionProof { proof: proof("") },
                superseded.clone(),
            ),
            "an invalid completion proof",
        );
        refused_when_built_and_when_read(
            stale(
                TerminalObservation::CompletionProof {
                    proof: proof("proof-3"),
                },
                StaleContinuationTarget::SupersededGeneration {
                    operation_id: String::new(),
                    superseded_execution_epoch: 4,
                },
            ),
            "a superseded generation without its operation",
        );
        refused_when_built_and_when_read(
            stale(
                TerminalObservation::CompletionProof {
                    proof: proof("proof-4"),
                },
                StaleContinuationTarget::ForkChild {
                    operation_id: "operation-2".to_string(),
                    child_session_id: " ".to_string(),
                },
            ),
            "a fork child without its session",
        );
    }
}
