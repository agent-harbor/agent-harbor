// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The terminal status a recorder emits for its agent, and the slot that
//! hands it to the launch that settles the session
//! (`specs/Session-Activity-States.md` § A stop or a lost execution does not
//! end a session, NI-OD5). Split out of the recorder, which reaches it
//! through `super`.

/// Why the recorder itself ended its agent, when it did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RecorderStop {
    /// The recorder was asked to stop: the task manager's stop
    /// (`ah session stop`, a `TaskManagerMessage::Signal` over its
    /// task-manager connection or session socket, whatever the number), or,
    /// in passthrough mode, a `SIGINT` to the recorder itself.
    Requested,
    /// The recorder lost its terminal (`SIGHUP`) or the process that
    /// launched it, or received a `SIGTERM` (a reboot or a logout). Nobody
    /// decided the session stops.
    Lost,
}

impl RecorderStop {
    /// The stop a signal to the recorder's own process makes, by `reason`,
    /// the name of what woke the recorder: a `SIGINT` (a person's Ctrl-C to
    /// a headless recorder) asks it to stop; a `SIGTERM`, a `SIGHUP` or the
    /// launching process's exit loses it. Both recorder backends read their
    /// own `SIGTERM` through this.
    ///
    /// A `SIGTERM` is a lost execution because the recorder cannot tell a
    /// reboot's or a logout's from any other, and every deliberate stop
    /// reaches the session without depending on it: `ah session stop` comes
    /// as a task-manager stop ([`Self::Requested`]), and a daemon that signals
    /// a launch writes `stopping` to the row first, which keeps the
    /// operator's stop over this `interrupted`
    /// (`specs/Session-Activity-States.md` § How an execution ends,
    /// decision 1).
    pub(super) fn for_lifecycle_reason(reason: &str) -> Self {
        match reason {
            "SIGINT" => Self::Requested,
            _ => Self::Lost,
        }
    }
}

/// Map how the inner agent ended to the terminal session status the
/// recorder emits (`specs/Session-Activity-States.md` § A stop or a lost
/// execution does not end a session, NI-OD5): `stopped` when the recorder
/// stopped it on request, `interrupted` when the recorder lost its terminal
/// or launcher or received a `SIGTERM` ([`RecorderStop::for_lifecycle_reason`]),
/// or when the agent died by a signal the recorder did not send
/// (the OOM killer's `SIGKILL`, a `SIGSEGV`); otherwise `completed` for a
/// zero exit code, `interrupted` for any other code, and `failed` for an exit
/// the recorder never saw (no code). Shared by the passthrough and the native
/// PTY branches so the rule is unit-testable without a daemon client. Bug B in
/// the 2026-05-30 platform security campaign findings — pre-fix, the Unix
/// branch always emitted `Completed`.
///
/// A non-zero code no signal and no stop explains is a crash, a lost
/// execution, not the `failed` outcome: the code alone cannot tell a crash
/// from a deliberate error exit, and an outcome would end the session's
/// turn-end wait (`specs/Session-Activity-States.md` § How an execution ends,
/// decision 2). The exit is not lost: the daemon still records it as the
/// session's `failure_reason` (`ah_server::recorder::agent_exit_failure_reason`).
///
/// `supervised` is whether the recorder serves a supervised launch
/// ([`super::runner_supervision::RunnerSupervisionArgs::serves_supervised_launch`]).
/// A supervised session's zero exit is not its completion: it is a wait for
/// the manager, `interrupted`, never `completed` ([`waits_for_manager`];
/// Agent Session Supervision SS-15, operator decision 2026-11-23). An
/// unsupervised session's zero exit stays `completed`.
pub(super) fn terminal_status_for_exit(
    code: Option<u32>,
    signaled: bool,
    stop: Option<RecorderStop>,
    supervised: bool,
) -> ah_rest_api_contract::types::SessionStatus {
    use ah_rest_api_contract::types::SessionStatus;
    if waits_for_manager(code, signaled, stop, supervised) {
        // SS-15: dormant, so the wait for the manager that the recorder
        // publishes before this status outlives the execution's end.
        return SessionStatus::Interrupted;
    }
    match stop {
        Some(RecorderStop::Requested) => SessionStatus::Stopped,
        Some(RecorderStop::Lost) => SessionStatus::Interrupted,
        None if signaled => SessionStatus::Interrupted,
        None => match code {
            Some(0) => SessionStatus::Completed,
            Some(_) => SessionStatus::Interrupted,
            None => SessionStatus::Failed,
        },
    }
}

/// Whether the agent's end is a supervised session's exit with status 0
/// without a completion proof, which waits for the manager or the operator
/// (Agent Session Supervision SS-15): a zero exit code that no stop the
/// recorder saw and no signal explains, of a session the recorder knows is
/// supervised. A recorder never holds a completion proof (§8), so every such
/// exit is one. A stop is decided by its stop record first (SS-6): an agent
/// stopped on request that exits 0 is `stopped`, and one whose recorder was
/// lost is `interrupted` without the wait.
pub(super) fn waits_for_manager(
    code: Option<u32>,
    signaled: bool,
    stop: Option<RecorderStop>,
    supervised: bool,
) -> bool {
    supervised && stop.is_none() && !signaled && code == Some(0)
}

/// How the recorder publishes its agent's end: the terminal status, and
/// whether a wait for the manager precedes it ([`waits_for_manager`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TerminalEnd {
    pub(super) status: ah_rest_api_contract::types::SessionStatus,
    pub(super) waits_for_manager: bool,
}

impl TerminalEnd {
    /// The events the recorder sends for this end, in order: for a
    /// supervised session's zero exit, the wait for the manager
    /// ([`ah_rest_api_contract::SessionEvent::zero_exit_without_proof_wait`]:
    /// the reason as the session's error, then the awaiting-input pair), then
    /// the terminal status. The session's row takes the status from the last
    /// of them, so the row and the event stream agree.
    pub(super) fn events(&self, timestamp: u64) -> Vec<ah_rest_api_contract::SessionEvent> {
        use ah_rest_api_contract::SessionEvent;
        let mut events = if self.waits_for_manager {
            SessionEvent::zero_exit_without_proof_wait(timestamp)
        } else {
            Vec::new()
        };
        events.push(SessionEvent::status(self.status.clone(), timestamp));
        events
    }
}

/// The terminal end for the agent's end ([`terminal_status_for_exit`]), its
/// status left in the launch's settlement slot when there is one. Called only
/// for an exit that ends the session: an exit that hands the session to a new
/// runner is not its end (`specs/Live-Upgrades.md` § Stop and resume, step
/// 3), so neither recorder reaches this for one, and the slot stays empty.
pub(super) fn settle_terminal_status(
    code: Option<u32>,
    signaled: bool,
    stop: Option<RecorderStop>,
    supervised: bool,
    slot: Option<&RecorderTerminalStatus>,
) -> TerminalEnd {
    let status = terminal_status_for_exit(code, signaled, stop, supervised);
    if let Some(slot) = slot {
        // Only the `interrupted` read from a bare non-zero code is a crash:
        // one from a stop the recorder saw, a signal death or a supervised
        // session's wait for the manager is not.
        let crash = stop.is_none() && !signaled && code.is_some_and(|code| code != 0);
        slot.record_end(status.clone(), crash);
    }
    TerminalEnd {
        status,
        waits_for_manager: waits_for_manager(code, signaled, stop, supervised),
    }
}

/// The terminal session status a recorder emitted for its agent, shared with
/// the in-process launch that settles the session after the recorder returns
/// ([`super::RecordArgs::terminal_status`]).
///
/// A launch that settles the session row after its recorder returns reads it,
/// so the row keeps the recorder's `stopped` / `interrupted` instead of the
/// launch writing its own `completed` / `failed` over it.
///
/// The settlement cannot read it back from the session row: the daemon
/// applies the recorder's status event asynchronously, and a row that reads
/// `interrupted` may equally carry a daemon's own startup mark from before
/// this execution, which the launch's outcome must still replace.
#[derive(Debug, Clone, Default)]
pub struct RecorderTerminalStatus {
    status: std::sync::Arc<std::sync::Mutex<Option<RecordedEnd>>>,
    handed_over: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

/// What [`RecorderTerminalStatus`] holds: the status, and whether it is the
/// `interrupted` of a crash ([`RecorderTerminalStatus::is_crash`]).
#[derive(Debug, Clone)]
struct RecordedEnd {
    status: ah_rest_api_contract::types::SessionStatus,
    crash: bool,
}

impl RecorderTerminalStatus {
    /// Record `status` as the one the recorder emitted, for an end that is
    /// not a crash (a stop, a lost execution, a signal death, an outcome). A
    /// later recording in the same launch replaces an earlier one: the last
    /// agent's end is the session's.
    pub fn record(&self, status: ah_rest_api_contract::types::SessionStatus) {
        self.record_end(status, false);
    }

    /// Record the `interrupted` a recorder reads from its agent's non-zero
    /// exit code when no stop and no signal explains it: a crash
    /// (`specs/Session-Activity-States.md` § How an execution ends,
    /// decision 2), as `settle_terminal_status` records it.
    pub fn record_crash(&self) {
        self.record_end(
            ah_rest_api_contract::types::SessionStatus::Interrupted,
            true,
        );
    }

    fn record_end(&self, status: ah_rest_api_contract::types::SessionStatus, crash: bool) {
        if let Ok(mut slot) = self.status.lock() {
            *slot = Some(RecordedEnd { status, crash });
        }
    }

    /// The status the recorder emitted, or `None` when it emitted none (it
    /// failed before its agent exited, or was never run).
    #[must_use]
    pub fn get(&self) -> Option<ah_rest_api_contract::types::SessionStatus> {
        self.status
            .lock()
            .ok()
            .and_then(|slot| slot.as_ref().map(|end| end.status.clone()))
    }

    /// Whether the status the recorder emitted is the `interrupted` it read
    /// from its agent's non-zero exit code alone ([`Self::record_crash`]),
    /// rather than from a stop it was asked for, a lost terminal or launcher,
    /// a `SIGTERM` it received, or a signal that killed the agent
    /// (`RecorderStop::Lost`). Only such a crash can be the exit of an
    /// agent that never started, which the launch that observed it settles
    /// `failed` instead; a lost execution stays `interrupted` either way.
    ///
    /// A signal that killed the agent is told apart only where the recorder
    /// sees it as one (the passthrough backend). The native PTY backend runs
    /// its agent under the command supervisor, which exits `128 + signal` as
    /// an ordinary code, so there such a death reads as a crash too. The
    /// status is `interrupted` either way; the flag matters only for an agent
    /// the launch also annotated `agent-not-started`.
    #[must_use]
    pub fn is_crash(&self) -> bool {
        self.status
            .lock()
            .ok()
            .is_some_and(|slot| slot.as_ref().is_some_and(|end| end.crash))
    }

    /// Record that this recorder's session goes on under another runner: the
    /// agent's end was a hand-over that the new runner confirmed, or that was
    /// rolled back onto a runner that confirmed its resume
    /// (`specs/Live-Upgrades.md` § Stop and resume, § Failure and rollback).
    /// The session did not end, so the launch hosting this recorder has
    /// nothing to settle ([`Self::handed_over`]).
    pub fn mark_handed_over(&self) {
        self.handed_over.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Whether the session went on under another runner when this recorder
    /// ended: the launch that hosts the recorder must leave the session's row,
    /// report and notifications alone, which belong to the runner that ends
    /// the session.
    #[must_use]
    pub fn handed_over(&self) -> bool {
        self.handed_over.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        RecorderStop, RecorderTerminalStatus, settle_terminal_status, terminal_status_for_exit,
    };
    use ah_domain_types::session_supervision::{
        ZERO_EXIT_WITHOUT_PROOF_REASON, ZERO_EXIT_WITHOUT_PROOF_WAIT_REQUEST,
    };
    use ah_rest_api_contract::types::SessionStatus;
    use ah_rest_api_contract::{AwaitingInputKind, SessionEvent};

    /// LU-M6 slice 3c: the hand-over mark is shared by the clones of a slot (the
    /// launch settling the session reads what the recorder it runs wrote), is
    /// unset until the recorder marks it, and is not a terminal status.
    #[test]
    fn the_hand_over_mark_is_shared_and_is_not_a_status() {
        let slot = RecorderTerminalStatus::default();
        let launch = slot.clone();
        assert!(!launch.handed_over());
        slot.mark_handed_over();
        assert!(launch.handed_over(), "the launch sees the recorder's mark");
        assert_eq!(launch.get(), None, "a hand-over emits no terminal status");
    }

    /// Bug B regression: the launcher's terminal status event MUST mirror
    /// the child process's exit code. Pre-fix the Unix branch hardcoded
    /// `Completed` regardless of exit, so failed reviewers (claude exit
    /// 1 on the 2026-05-30 platform security campaign) were filed as
    /// successes. Only a zero exit is `completed`.
    #[test]
    fn terminal_status_helper_maps_only_a_zero_exit_to_completed() {
        assert_eq!(
            terminal_status_for_exit(Some(0), false, None, false),
            SessionStatus::Completed
        );
        // NI-M7 (2): a non-zero code no stop explains is a crash
        // (`test_ni_m7_2_a_non_zero_exit_no_stop_explains_is_interrupted`),
        // never the `completed` this regression filed it as.
        assert_eq!(
            terminal_status_for_exit(Some(1), false, None, false),
            SessionStatus::Interrupted
        );
        assert_eq!(
            terminal_status_for_exit(None, false, None, false),
            SessionStatus::Failed
        );
    }

    /// NI-OD5: an agent the recorder stopped on request is `stopped`, not
    /// `failed`, whatever it exited with; one the recorder ended because it
    /// lost its terminal or launcher, or that died by a signal the recorder
    /// did not send, is `interrupted`, a lost execution that stays resumable.
    #[test]
    fn test_ni_od5_recorder_exit_status_tells_a_stop_from_a_lost_execution() {
        for (code, signaled) in [(Some(143), false), (Some(1), true), (Some(0), false)] {
            assert_eq!(
                terminal_status_for_exit(code, signaled, Some(RecorderStop::Requested), false),
                SessionStatus::Stopped,
                "{code:?} {signaled}"
            );
            assert_eq!(
                terminal_status_for_exit(code, signaled, Some(RecorderStop::Lost), false),
                SessionStatus::Interrupted,
                "{code:?} {signaled}"
            );
        }
        // portable-pty reports a signal death as code 1; the flag tells it
        // from an exit with status 1.
        assert_eq!(
            terminal_status_for_exit(Some(1), true, None, false),
            SessionStatus::Interrupted
        );
    }

    /// The passthrough bridge reads a `SIGINT` as a stop request and anything
    /// else (a `SIGHUP`, the launcher's exit) as a lost execution; the status
    /// settled for an exit is the one left in the slot. (`SIGTERM`:
    /// `test_ni_m7_1_a_sigterm_to_the_recorder_is_a_lost_execution`.)
    #[test]
    fn test_ni_od5_lifecycle_reasons_and_the_settlement_slot() {
        assert_eq!(
            RecorderStop::for_lifecycle_reason("SIGINT"),
            RecorderStop::Requested
        );
        for reason in ["SIGHUP", "parent exit"] {
            assert_eq!(
                RecorderStop::for_lifecycle_reason(reason),
                RecorderStop::Lost
            );
        }
        let slot = RecorderTerminalStatus::default();
        assert_eq!(slot.get(), None);
        let end = settle_terminal_status(Some(9), true, None, false, Some(&slot));
        assert_eq!(end.status, SessionStatus::Interrupted);
        assert_eq!(slot.get(), Some(SessionStatus::Interrupted));
        assert_eq!(
            settle_terminal_status(Some(0), false, None, false, None).status,
            SessionStatus::Completed
        );
    }

    /// NI-M7 (1): a `SIGTERM` to the recorder's own process (a reboot or a
    /// logout) is a lost execution, `interrupted`, in both backends (the
    /// passthrough bridge and the native recorder read it through
    /// `for_lifecycle_reason`), whatever the agent then exits with. A
    /// headless recorder's `SIGINT` stays a stop request, `stopped`. The
    /// task manager's stop is `Requested` whatever its number: that arm
    /// never reads the signal's name.
    ///
    /// @tag session-lifecycle
    /// @tag unit
    /// @spec specs/Session-Activity-States.md#how-an-execution-ends-operator-decisions-2026-11-12
    #[test]
    fn test_ni_m7_1_a_sigterm_to_the_recorder_is_a_lost_execution() {
        let sigterm = RecorderStop::for_lifecycle_reason("SIGTERM");
        assert_eq!(sigterm, RecorderStop::Lost);
        // The agent the recorder then terminated: a trapped `SIGTERM` that
        // exits 143, a death by the signal, or a clean exit.
        for (code, signaled) in [(Some(143), false), (Some(15), true), (Some(0), false)] {
            assert_eq!(
                terminal_status_for_exit(code, signaled, Some(sigterm), false),
                SessionStatus::Interrupted,
                "{code:?} {signaled}"
            );
        }
        assert_eq!(
            terminal_status_for_exit(
                Some(130),
                false,
                Some(RecorderStop::for_lifecycle_reason("SIGINT")),
                false
            ),
            SessionStatus::Stopped
        );
    }

    /// NI-M7 (2): an agent that exits with a non-zero code, was not killed by
    /// a signal and was not stopped by the recorder crashed, as § States
    /// names it: its execution is lost, `interrupted`, not the `failed`
    /// outcome, so a turn end's wait outlives it. The code alone cannot tell
    /// a crash from a deliberate error exit, so every such code reads this
    /// way, in both backends (both settle through `settle_terminal_status`).
    /// A zero exit stays `completed`, and an exit the recorder never saw
    /// (no code) is not a code to read and stays `failed`.
    ///
    /// @tag session-lifecycle
    /// @tag unit
    /// @spec specs/Session-Activity-States.md#how-an-execution-ends-operator-decisions-2026-11-12
    #[test]
    fn test_ni_m7_2_a_non_zero_exit_no_stop_explains_is_interrupted() {
        // A plain error exit, a missing command, the shell's report of a
        // signal death (not seen as one), and the largest code.
        for code in [1, 2, 127, 143, 255] {
            assert_eq!(
                terminal_status_for_exit(Some(code), false, None, false),
                SessionStatus::Interrupted,
                "exit {code}"
            );
        }
        assert_eq!(
            terminal_status_for_exit(Some(0), false, None, false),
            SessionStatus::Completed
        );
        assert_eq!(
            terminal_status_for_exit(None, false, None, false),
            SessionStatus::Failed
        );
        // The status the launch settles from is the same one.
        let slot = RecorderTerminalStatus::default();
        assert_eq!(
            settle_terminal_status(Some(1), false, None, false, Some(&slot)).status,
            SessionStatus::Interrupted
        );
        assert_eq!(slot.get(), Some(SessionStatus::Interrupted));
        assert!(slot.is_crash(), "a bare non-zero code is a crash");
    }

    /// NI-M7 (2) and (1): the slot a launch settles from tells a crash's
    /// `interrupted` (a non-zero code, no stop, no signal) from a lost
    /// execution's (a `SIGTERM`, `SIGHUP` or lost launcher the recorder
    /// received, or a signal death), so the launch can settle an agent that
    /// never started `failed` without turning a reboot's `interrupted` during
    /// startup into a failure.
    ///
    /// @tag session-lifecycle
    /// @tag unit
    /// @spec specs/Session-Activity-States.md#how-an-execution-ends-operator-decisions-2026-11-12
    #[test]
    fn test_ni_m7_2_the_slot_tells_a_crash_from_a_lost_execution() {
        // (code, signaled, stop, status, crash)
        for (code, signaled, stop, status, crash) in [
            (Some(127), false, None, SessionStatus::Interrupted, true),
            (
                Some(127),
                false,
                Some(RecorderStop::Lost),
                SessionStatus::Interrupted,
                false,
            ),
            (
                Some(143),
                false,
                Some(RecorderStop::Lost),
                SessionStatus::Interrupted,
                false,
            ),
            (Some(15), true, None, SessionStatus::Interrupted, false),
            (
                Some(1),
                false,
                Some(RecorderStop::Requested),
                SessionStatus::Stopped,
                false,
            ),
            (Some(0), false, None, SessionStatus::Completed, false),
            (None, false, None, SessionStatus::Failed, false),
        ] {
            let slot = RecorderTerminalStatus::default();
            settle_terminal_status(code, signaled, stop, false, Some(&slot));
            assert_eq!(slot.get(), Some(status), "{code:?} {signaled} {stop:?}");
            assert_eq!(slot.is_crash(), crash, "{code:?} {signaled} {stop:?}");
        }
        let slot = RecorderTerminalStatus::default();
        slot.record_crash();
        slot.record(SessionStatus::Interrupted);
        assert!(!slot.is_crash(), "a later recording replaces the crash");
    }

    /// Agent Session Supervision SS-15 (operator decision 2026-11-23): the
    /// recorder of a supervised launch publishes its agent's exit with status
    /// 0 as a wait for the manager, `interrupted`, never `completed`, in both
    /// backends (both settle through `settle_terminal_status`). The events it
    /// sends are the reason as the session's error, the awaiting-input pair
    /// under `supervision:exited-0-without-completion-proof` with the kind
    /// `turn_ended`, then the status, so the event stream ends on the status
    /// the session's row takes. The slot a launch settles from holds a
    /// dormant `interrupted` that is not a crash, so the launch keeps it over
    /// its own outcome. A stop the recorder saw, a signal death, a non-zero
    /// code and an unseen exit end as they do for an unsupervised session,
    /// with no wait; an unsupervised session's exit 0 stays `completed`.
    ///
    /// @tag session-supervision
    /// @tag unit
    /// @spec specs/Public/Agent-Session-Supervision.md#ss-15-an-exit-with-status-0-without-a-completion-proof-is-a-wait-for-the-manager
    #[test]
    fn test_ss15_a_supervised_recorders_exit_0_waits_for_the_manager() {
        let slot = RecorderTerminalStatus::default();
        let end = settle_terminal_status(Some(0), false, None, true, Some(&slot));
        assert_eq!(end.status, SessionStatus::Interrupted, "never `completed`");
        assert!(end.waits_for_manager);
        assert_eq!(slot.get(), Some(SessionStatus::Interrupted));
        assert!(!slot.is_crash(), "the wait is not a crash");

        let events = end.events(7);
        assert_eq!(events.len(), 4, "{events:?}");
        assert!(
            matches!(&events[0], SessionEvent::Error(error)
                if error.message == ZERO_EXIT_WITHOUT_PROOF_REASON.as_bytes()),
            "the reason is the session's error: {events:?}"
        );
        assert!(
            matches!(&events[1], SessionEvent::SessionAwaitingInput(park)
                if park.request == ZERO_EXIT_WITHOUT_PROOF_WAIT_REQUEST.as_bytes()),
            "{events:?}"
        );
        assert!(
            matches!(&events[2], SessionEvent::SessionAwaitingInputKind(kind)
                if kind.kind == AwaitingInputKind::TurnEnded
                    && kind.request == ZERO_EXIT_WITHOUT_PROOF_WAIT_REQUEST.as_bytes()),
            "{events:?}"
        );
        assert!(
            matches!(&events[3], SessionEvent::Status(status)
                if status.status == SessionStatus::Interrupted),
            "the stream ends on the row's status: {events:?}"
        );

        // Every other end of a supervised session is published as it is for
        // an unsupervised one, with no wait: (code, signaled, stop, status).
        for (code, signaled, stop, status) in [
            (
                Some(0),
                false,
                Some(RecorderStop::Requested),
                SessionStatus::Stopped,
            ),
            (
                Some(0),
                false,
                Some(RecorderStop::Lost),
                SessionStatus::Interrupted,
            ),
            (Some(0), true, None, SessionStatus::Interrupted),
            (Some(1), false, None, SessionStatus::Interrupted),
            (None, false, None, SessionStatus::Failed),
        ] {
            let end = settle_terminal_status(code, signaled, stop, true, None);
            assert_eq!(end.status, status, "{code:?} {signaled} {stop:?}");
            assert!(!end.waits_for_manager, "{code:?} {signaled} {stop:?}");
            assert_eq!(end.events(7).len(), 1, "{code:?} {signaled} {stop:?}");
            assert_eq!(
                end.status,
                terminal_status_for_exit(code, signaled, stop, false),
                "{code:?} {signaled} {stop:?}"
            );
        }

        // Negative control: an unsupervised session's exit 0 is `completed`,
        // with no wait.
        let unsupervised = settle_terminal_status(Some(0), false, None, false, None);
        assert_eq!(unsupervised.status, SessionStatus::Completed);
        assert!(!unsupervised.waits_for_manager);
        assert_eq!(unsupervised.events(7).len(), 1);
    }
}
