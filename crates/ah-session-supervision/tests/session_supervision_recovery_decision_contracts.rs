// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Session Supervision §4 (steps 3, 5 and 6), §5 "Recovery
//! classification and continuation input" (its first row, the deferral of a
//! resume and the agent-crash template) and §10 (SS-19): contracts of the
//! pure recovery decision (`decide_recovery`), and of the instruction text it
//! selects, that the §5 decision table
//! (`test_session_supervision_decision_table_exhaustive`) and the message
//! selection test (`test_session_supervision_recovery_message_selection`)
//! leave unjudged. The table draws its deadlines from 20,000 values, so a
//! deadline equal to the current time almost never occurs; it checks which
//! terminal commits are permitted, never what they confirm; and the message
//! selection test reaches no panic.
//!
//! - **Boot identity** (§5: a host boot change is durable evidence of a
//!   restart): `BootObservation::changed` holds only for two distinct,
//!   non-empty boot ids. An empty or blank id, or the same id twice, proves
//!   nothing.
//! - **Exclusive recovery** (§4 step 5): another supervisor's live claim
//!   holds this supervisor back; an expired claim, and a claim this
//!   supervisor holds, do not. The instant the lease expires is left open
//!   (see the test).
//! - **Deferral** (§4 step 3, the §5 row "after salvage", SS-19 "no earlier
//!   than"): the backoff deadline and, for a vanished process, the end of its
//!   salvage window defer the resume only while they lie in the future. A
//!   deadline equal to the current time has arrived and defers nothing.
//! - **Terminal commit** (§5 row 1, §4 step 6): a terminal fact commits the
//!   terminal state, and first confirms the execution stopped unless
//!   inspection observed it gone.
//! - **Agent crash** (§5 "Agent crash" template): the instruction sent after
//!   an agent reported a panic names the panic, and copies none of the panic
//!   record's own text.
//!
//! Not real, and why: §13 allows unit and property tests to inject time, boot
//! identity and process observations, which is all these tests vary; the
//! decision is a pure function with no boundary to make real. The
//! capabilities are the registry's own entries, unmodified: Claude Code's
//! native CLI, and Cloud Codex for the one provider terminal-job proof.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use ah_domain_types::AgentSoftware;
use ah_domain_types::session_supervision::{
    CompletionProof, CrashEvidence, DesiredProgress, Initiator, InitiatorKind, PanicEvidence,
    ProcessTermination, RecoveryCause, RecoveryEvidence, RecoveryEvidenceRecord,
    RecoveryInstructionTemplate, TerminalAction, TerminalActionKind, TerminationObservation,
    TerminationSignal, classify_termination,
};
use ah_recovery_capability::{Backend, RecoveryCapability, registry};
use ah_session_supervision::{
    BootObservation, ExecutionLiveness, ObligationSnapshot, OpenRecoveryClaim, ReconcileReason,
    RecoveryAction, RecoveryDecision, RecoveryDecisionInput, SupervisionObservations,
    TerminalBasis, decide_recovery, render_recovery_instruction,
};

const SESSION: &str = "session-decision-contracts";
const EPOCH: u64 = 3;
const GENERATION: u64 = 2;
const NOW: u64 = 40_000;

/// The unique log of one test run. Every check is written to it; a failure
/// names the log and its size instead of printing the details inline.
struct TestLog {
    path: PathBuf,
    lines: Vec<String>,
    failures: Vec<String>,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-session-supervision/recovery-decision-contracts");
        fs::create_dir_all(&directory).expect("create the test log directory");
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after the epoch")
            .as_nanos();
        Self {
            path: directory.join(format!("{test_name}-{}-{nonce}.log", std::process::id())),
            lines: vec![format!("test={test_name}")],
            failures: Vec::new(),
        }
    }

    fn line(&mut self, line: impl Into<String>) {
        self.lines.push(line.into());
    }

    fn check(&mut self, ok: bool, what: impl Into<String>) {
        let what = what.into();
        self.lines.push(format!("{} {what}", if ok { "ok" } else { "FAIL" }));
        if !ok {
            self.failures.push(what);
        }
    }

    fn finish(self) {
        let mut body = self.lines.join("\n");
        body.push('\n');
        fs::write(&self.path, &body).expect("write the test log");
        assert!(
            self.failures.is_empty(),
            "{} check(s) failed, first: {}; log {} ({} bytes)",
            self.failures.len(),
            self.failures.first().map(String::as_str).unwrap_or_default(),
            self.path.display(),
            body.len()
        );
    }
}

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

/// The registry's own entry for `software` through `backend`, unmodified.
fn registry_entry(software: AgentSoftware, backend: Backend) -> &'static RecoveryCapability {
    registry()
        .entries()
        .iter()
        .find(|entry| entry.key.software == software && entry.key.backend == backend)
        .unwrap_or_else(|| panic!("the registry classifies {software:?} {backend:?}"))
}

/// The registry's Claude Code native entry: a local strategy that resumes
/// with a prompt sent as an argument.
fn claude_native() -> &'static RecoveryCapability {
    registry_entry(AgentSoftware::Claude, Backend::NativeCli)
}

/// A progressing local obligation, with `open_claim` the recovery claim open
/// on it, if any.
fn obligation(open_claim: Option<OpenRecoveryClaim>) -> ObligationSnapshot {
    ObligationSnapshot {
        session_id: SESSION.to_string(),
        desired: DesiredProgress::Progressing,
        current_execution_epoch: EPOCH,
        recovery_generation: GENERATION,
        open_claim,
        recorded_remote_identity: None,
    }
}

/// The execution observed gone, no backoff pending, salvage over, no boot
/// observation, nothing ambiguous.
fn base_observations() -> SupervisionObservations {
    SupervisionObservations {
        now_ms: NOW,
        backoff_not_before_ms: None,
        salvage_ends_at_ms: NOW - 1,
        boot: None,
        liveness: ExecutionLiveness::Gone,
        remote_state: None,
        committed_maintenance_ids: Vec::new(),
        input_accepted_after_evidence: false,
        ambiguous_instruction_generation: None,
    }
}

/// A crash: the agent was ended by `SIGSEGV`.
fn crash() -> RecoveryEvidence {
    RecoveryEvidence::new(RecoveryEvidenceRecord::Crash {
        crash: CrashEvidence::Signal {
            signal: TerminationSignal::Segv,
            termination: ProcessTermination::Signaled {
                signal: TerminationSignal::Segv,
                core_dumped: false,
            },
        },
    })
    .expect("a SIGSEGV crash is valid evidence")
}

/// A process that vanished without a status and without stronger evidence.
fn vanished() -> RecoveryEvidence {
    RecoveryEvidence::new(RecoveryEvidenceRecord::VanishedProcess { termination: None })
        .expect("a vanished process without a status is valid evidence")
}

fn decide(
    obligation: &ObligationSnapshot,
    evidence: &RecoveryEvidence,
    observations: &SupervisionObservations,
) -> RecoveryDecision {
    decide_recovery(RecoveryDecisionInput {
        obligation,
        evidence,
        observations,
        capability: claude_native(),
        restart_capture: None,
    })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// §5 "A host boot change is durable evidence of restart, not of OOM", and
/// only a change is: `BootObservation::changed` holds exactly for two
/// distinct non-empty boot ids, and an empty or blank id, or the same id
/// twice, proves nothing (its documentation: "An empty id proves nothing").
///
/// Kills `recovery_decision.rs:160:9: replace BootObservation::changed -> bool
/// with true`: every observation but the first then reports a change, and the
/// predicate checks fail. The decision cannot tell that mutant apart, since
/// `classify_with_observations` builds the restart evidence through
/// `RecoveryEvidence::new`, whose validation refuses the same ids and blank
/// ids again; the decisions checked below are controls that pin the contract
/// end to end (a vanished local execution is a system restart exactly when
/// the boot changed), not what fails under the mutant.
#[test]
fn test_session_supervision_boot_change_needs_two_distinct_boot_ids() {
    let mut log = TestLog::new("test_session_supervision_boot_change_needs_two_distinct_boot_ids");
    let boot = |recorded: &str, current: &str| BootObservation {
        recorded_boot_id: recorded.to_string(),
        current_boot_id: current.to_string(),
    };
    let vanished = vanished();
    for (case, observation, changed) in [
        ("two distinct ids", boot("boot-a", "boot-b"), true),
        ("the same id", boot("boot-a", "boot-a"), false),
        ("no recorded id", boot("", "boot-b"), false),
        ("no current id", boot("boot-a", ""), false),
        ("a blank recorded id", boot("  ", "boot-b"), false),
        ("a blank current id", boot("boot-a", "\t"), false),
        ("no id at all", boot("", ""), false),
    ] {
        let reported = observation.changed();
        log.check(
            reported == changed,
            format!("{case}: changed() is {reported}, expected {changed}"),
        );
        let observations = SupervisionObservations {
            boot: Some(observation),
            liveness: ExecutionLiveness::Unknown,
            ..base_observations()
        };
        let decision = decide(&obligation(None), &vanished, &observations);
        log.line(format!("{case}: {decision:?}"));
        let cause = if changed {
            RecoveryCause::SystemRestart
        } else {
            RecoveryCause::UnexpectedTermination
        };
        log.check(
            decision.resumes() && decision.cause() == Some(cause),
            format!(
                "{case}: a vanished execution resumes with cause {:?}, expected {cause:?}",
                decision.cause()
            ),
        );
    }
    log.finish();
}

/// §4 step 5 and the decision's rule 4 ("a live recovery claim held by
/// another supervisor is respected"): another supervisor's claim whose lease
/// has not expired holds this supervisor back (preserve and reconcile, no
/// input); a claim whose lease has expired, and a claim this supervisor
/// holds, do not: the crash is fenced, restored and resumed with its
/// instruction.
///
/// The instant the lease expires (`now_ms == lease_expires_at_ms`) is
/// deliberately not checked. The decision treats the lease as expired then,
/// while the obligation store takes a claim over only once
/// `claim_lease_deadline < now`, as Durable-Execution-State-and-HA.md states
/// for leases. Which side to align is the maintainers' decision, so
/// `recovery_decision.rs:678:63` (`<` to `<=`) stays a reported survivor.
#[test]
fn test_session_supervision_foreign_claim_holds_recovery_only_until_its_lease_expires() {
    let mut log = TestLog::new(
        "test_session_supervision_foreign_claim_holds_recovery_only_until_its_lease_expires",
    );
    let crash = crash();
    // A claim advances the epoch (§4 step 5); a crash is bound to no epoch,
    // so the claim's epoch does not change the outcome.
    let claim_epoch = EPOCH + 1;
    let claim = |lease_expires_at_ms: u64, held_by_this_supervisor: bool| OpenRecoveryClaim {
        claim_epoch,
        lease_expires_at_ms,
        held_by_this_supervisor,
    };
    let resumed = RecoveryAction::FenceRestoreResume {
        cause: RecoveryCause::AgentCrash,
        apply_resource_policy: false,
        not_before_ms: None,
    };
    let held_back = RecoveryAction::PreserveAndReconcile {
        reason: ReconcileReason::RecoveryClaimHeld { claim_epoch },
    };
    for (case, open_claim, expected) in [
        ("no claim", None, &resumed),
        (
            "another supervisor's claim, lease expiring 1 ms from now",
            Some(claim(NOW + 1, false)),
            &held_back,
        ),
        (
            "another supervisor's claim, lease expired 1 ms ago",
            Some(claim(NOW - 1, false)),
            &resumed,
        ),
        (
            "this supervisor's claim, lease expiring 1 ms from now",
            Some(claim(NOW + 1, true)),
            &resumed,
        ),
    ] {
        let decision = decide(&obligation(open_claim), &crash, &base_observations());
        log.line(format!("{case}: {decision:?}"));
        log.check(
            decision.action == *expected,
            format!(
                "{case}: action {:?}, expected {expected:?}",
                decision.action
            ),
        );
        // Held back, nothing is sent; resumed, the crash's instruction is.
        let resumes = *expected == resumed;
        log.check(
            decision.instruction().is_some() == resumes
                && decision.next_desired == DesiredProgress::Progressing,
            format!("{case}: an instruction exactly when resumed, and the obligation stays open"),
        );
    }
    log.finish();
}

/// §4 step 3 (salvage before replace), the §5 row "process vanished without
/// stronger evidence: after salvage, ... recover" and SS-19 (the next attempt
/// is scheduled "no earlier than" `backoff_not_before_ms`): a lost local
/// execution is resumed not before its backoff deadline and, for a vanished
/// process, the end of its salvage window, and only a deadline still in the
/// future defers it (`not_before_ms` is `None` when neither is pending). A
/// deadline equal to the current time has arrived: the store lists such an
/// obligation as due (`next_recovery_at <= now`), and a jitter drawn from
/// zero (SS-19) schedules exactly that.
///
/// Kills `recovery_decision.rs:821:38: replace > with >= in decide_recovery`,
/// which defers the resume to a deadline that has already arrived: the cases
/// "backoff ends now", "salvage ends now" and "both end now" then carry
/// `not_before_ms: Some(NOW)`. The other cases are controls: a deadline in
/// the future defers (the later of two), one in the past does not, and
/// salvage applies only to a vanished process.
#[test]
fn test_session_supervision_deadline_reached_now_defers_no_resume() {
    let mut log = TestLog::new("test_session_supervision_deadline_reached_now_defers_no_resume");
    let crash = crash();
    let vanished = vanished();
    let observed =
        |backoff_not_before_ms: Option<u64>, salvage_ends_at_ms: u64| SupervisionObservations {
            backoff_not_before_ms,
            salvage_ends_at_ms,
            ..base_observations()
        };
    let crashed = RecoveryCause::AgentCrash;
    let lost = RecoveryCause::UnexpectedTermination;
    for (case, evidence, observations, cause, not_before_ms) in [
        (
            "crash, backoff ends now",
            &crash,
            observed(Some(NOW), NOW - 1),
            crashed,
            None,
        ),
        (
            "crash, backoff ends 1 ms from now",
            &crash,
            observed(Some(NOW + 1), NOW - 1),
            crashed,
            Some(NOW + 1),
        ),
        (
            "crash, backoff ended 1 ms ago",
            &crash,
            observed(Some(NOW - 1), NOW - 1),
            crashed,
            None,
        ),
        (
            "crash, salvage ends 1 ms from now (salvage is a vanished process's)",
            &crash,
            observed(None, NOW + 1),
            crashed,
            None,
        ),
        (
            "vanished, salvage ends now",
            &vanished,
            observed(None, NOW),
            lost,
            None,
        ),
        (
            "vanished, salvage ends 1 ms from now",
            &vanished,
            observed(None, NOW + 1),
            lost,
            Some(NOW + 1),
        ),
        (
            "vanished, backoff and salvage both end now",
            &vanished,
            observed(Some(NOW), NOW),
            lost,
            None,
        ),
        (
            "vanished, backoff ends now, salvage 5 ms from now",
            &vanished,
            observed(Some(NOW), NOW + 5),
            lost,
            Some(NOW + 5),
        ),
        (
            "vanished, the later of two pending deadlines",
            &vanished,
            observed(Some(NOW + 7), NOW + 3),
            lost,
            Some(NOW + 7),
        ),
    ] {
        let decision = decide(&obligation(None), evidence, &observations);
        log.line(format!("{case}: {decision:?}"));
        let expected = RecoveryAction::FenceRestoreResume {
            cause,
            apply_resource_policy: false,
            not_before_ms,
        };
        log.check(
            decision.action == expected,
            format!(
                "{case}: action {:?}, expected {expected:?}",
                decision.action
            ),
        );
    }
    log.finish();
}

/// §5 row 1 ("Completion proof or authorized terminal action: commit terminal
/// state; confirm execution stopped when required"), §4 step 6 ("Fence and
/// stop the old execution ... and confirm it gone. An unreachable execution
/// is not assumed dead") and SS-14 ("an execution able to publish is fenced
/// before terminal state"): a terminal fact commits the terminal state
/// whatever the execution's liveness, and the commit first confirms the
/// execution stopped unless inspection observed it gone. An execution
/// observed alive, and one nothing was observed of (liveness unknown), are
/// confirmed stopped before the terminal state is committed
/// (`confirm_execution_stopped: true`); an execution observed gone leaves
/// nothing to confirm (`false`). Both terminal facts of the row are checked:
/// an authorized cancel, through the Claude Code native entry (an authorized
/// terminal action closes under any revision, SS-14), and a provider's
/// terminal-job proof for the current epoch, through the Cloud Codex entry,
/// whose revision accepts that proof.
///
/// Kills `recovery_decision.rs:591:59: replace != with == in decide_recovery`,
/// which inverts the flag: the commit would skip the confirmation for an
/// execution observed alive or not observed at all, and ask to confirm one
/// already gone. Nothing else reads the flag: the decision table checks
/// which terminal commits are permitted, never what they confirm.
#[test]
fn test_session_supervision_terminal_commit_confirms_an_execution_not_observed_gone_stopped() {
    let mut log = TestLog::new(
        "test_session_supervision_terminal_commit_confirms_an_execution_not_observed_gone_stopped",
    );
    let cancel = RecoveryEvidence::new(RecoveryEvidenceRecord::AuthorizedTerminalAction {
        action: TerminalAction {
            kind: TerminalActionKind::Cancel,
            action_id: "cancel-1".to_string(),
            authorization_id: "authorization-1".to_string(),
            initiator: Initiator {
                kind: InitiatorKind::Developer,
                principal_id: "developer-1".to_string(),
                session_id: None,
                granted_scope: "session-control".to_string(),
                request_channel: "rest".to_string(),
                causation_event_id: "event-1".to_string(),
            },
            source_execution_fenced: true,
        },
    })
    .expect("an authorized cancel is valid evidence");
    let proof = RecoveryEvidence::new(RecoveryEvidenceRecord::CompletionProof {
        proof: CompletionProof::ProviderTerminalJob {
            proof_id: "proof-1".to_string(),
            job_identity: "job-1".to_string(),
            execution_epoch: EPOCH,
        },
    })
    .expect("a provider's terminal-job proof is valid evidence");
    let cloud_codex = registry_entry(AgentSoftware::CloudCodex, Backend::Cloud);
    for (fact, evidence, capability, basis) in [
        (
            "an authorized cancel",
            &cancel,
            claude_native(),
            TerminalBasis::AuthorizedAction {
                kind: TerminalActionKind::Cancel,
            },
        ),
        (
            "a provider's terminal-job proof",
            &proof,
            cloud_codex,
            TerminalBasis::CompletionProof,
        ),
    ] {
        for (observed, liveness, confirm_execution_stopped) in [
            ("observed alive", ExecutionLiveness::Alive, true),
            ("not observed", ExecutionLiveness::Unknown, true),
            ("observed gone", ExecutionLiveness::Gone, false),
        ] {
            let case = format!("{fact}, execution {observed}");
            let observations = SupervisionObservations {
                liveness,
                ..base_observations()
            };
            let decision = decide_recovery(RecoveryDecisionInput {
                obligation: &obligation(None),
                evidence,
                observations: &observations,
                capability,
                restart_capture: None,
            });
            log.line(format!("{case}: {decision:?}"));
            let expected = RecoveryAction::CommitTerminal {
                basis,
                confirm_execution_stopped,
            };
            log.check(
                decision.action == expected,
                format!(
                    "{case}: action {:?}, expected {expected:?}",
                    decision.action
                ),
            );
            log.check(
                decision.closes_obligation()
                    && decision.next_desired == DesiredProgress::Terminal
                    && decision.instruction().is_none(),
                format!("{case}: the obligation closes and nothing is sent"),
            );
        }
    }
    log.finish();
}

/// §5 "Agent crash: identify the prior execution crash and ask the agent to
/// inspect durable state and continue", for a crash that panic evidence
/// proves (§5: "Crash. A crash signal ..., panic evidence, or a non-zero exit
/// status that names no signal"): the instruction the supervisor sends after
/// an agent reported a panic names the panic. As the instruction renderer
/// promises, it copies none of the panic record's own text: only the kind of
/// evidence reaches the agent, never the record's source or summary. The
/// evidence is what the production classifier (`classify_termination`) makes
/// of a Rust agent that panicked: its panic report, then exit status 101.
///
/// Kills `recovery_instruction_text.rs:93:17: delete match arm
/// RecoveryEvidenceRecord::Crash{crash:CrashEvidence::Panic{..},} in
/// template_body`: the panic then falls through to "no detail was recorded",
/// and the instruction no longer names it. The signal and exit-status details
/// are checked by `test_session_supervision_recovery_message_selection`; no
/// test there reaches a panic.
#[test]
fn test_session_supervision_panic_crash_instruction_names_the_panic() {
    // The panic record's own text. The summary does not say "panic", so only
    // the template can name it.
    const SUMMARY: &str = "index out of bounds: the len is 3 but the index is 7";
    const SOURCE: &str = "recorder:stderr";
    let mut log = TestLog::new("test_session_supervision_panic_crash_instruction_names_the_panic");
    let panicked = classify_termination(&TerminationObservation {
        pid: None,
        termination: Some(ProcessTermination::Exited { code: 101 }),
        oom_evidence: Vec::new(),
        panic: Some(PanicEvidence {
            source: SOURCE.to_string(),
            summary: SUMMARY.to_string(),
        }),
    });
    log.line(format!("evidence: {panicked:?}"));
    log.check(
        matches!(
            panicked.record(),
            RecoveryEvidenceRecord::Crash {
                crash: CrashEvidence::Panic { .. }
            }
        ),
        "the classifier records the panic as the crash's evidence",
    );
    let decision = decide(&obligation(None), &panicked, &base_observations());
    log.line(format!("decision: {decision:?}"));
    log.check(
        decision.action
            == RecoveryAction::FenceRestoreResume {
                cause: RecoveryCause::AgentCrash,
                apply_resource_policy: false,
                not_before_ms: None,
            },
        format!(
            "a panic is an agent crash, fenced, restored and resumed: {:?}",
            decision.action
        ),
    );
    log.check(
        decision.instruction().is_some_and(|instruction| {
            instruction.template().template == RecoveryInstructionTemplate::AgentCrash
        }),
        "the resume carries the agent-crash instruction",
    );
    let text = decision.instruction().map(render_recovery_instruction).unwrap_or_default();
    log.line(format!("text: {text:?}"));
    // The template's body follows the attribution line.
    let body = text.split_once('\n').map_or("", |(_, body)| body).to_lowercase();
    log.check(
        body.contains("crash") && body.contains("panic"),
        "the instruction names the crash and that the agent reported a panic",
    );
    log.check(
        !text.contains(SUMMARY) && !text.contains(SOURCE),
        "the instruction copies none of the panic record's own text",
    );
    log.finish();
}
