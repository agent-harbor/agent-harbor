// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Session Supervision milestone M3, deliverable 1: the durable
//! recovery-evidence ledger (§5 "Persistence") and the two evidence classes
//! that record the races of a continuation operation (§5 "Transition and fork
//! evidence", §7.8, SS-14).
//!
//! Every test runs against the real obligation store on SQLite and on the
//! ephemeral PostgreSQL database the canonical test target provides. The
//! persistence test uses a file-backed SQLite database and closes and reopens
//! both databases, so only what was committed survives.
//!
//! Test doubles, and why each is needed:
//!
//! - The source session of a continuation is started through M1's
//!   `FaultInjectedStart`, which allocates no real process (its justification
//!   is in the M1 file). What is under test is the ledger and the terminal
//!   write, not the process.
//! - An in-place operation that fenced its source is admitted already in
//!   `target_preparing` with `source_epoch_fenced`, as the M3 terminal-race
//!   test does: the store has no API yet that advances an admitted operation
//!   through `source_fencing` (the coordinator is a later milestone's), and
//!   the admission validates the same checked state machine.
//! - A tampered ledger row is written with raw SQL: nothing in the product
//!   writes one, which is the point; the test shows a restored supervisor
//!   refuses to read it.

use super::*;
use ah_domain_types::session_supervision::{
    CrashEvidence, OomEvidenceSource, ProcessTermination, RecoveryEvidence, RecoveryEvidenceClass,
    RecoveryEvidenceRecord, StaleContinuationTarget, TerminalObservation, TerminationSignal,
};
use ah_local_db::{NewRecoveryEvidence, StoredRecoveryEvidence, TerminalCommit};

fn evidence_entry(
    session_id: &str,
    id: &str,
    epoch: u64,
    evidence: RecoveryEvidence,
) -> NewRecoveryEvidence {
    NewRecoveryEvidence {
        evidence_record_id: id.to_string(),
        session_id: session_id.to_string(),
        execution_epoch: epoch,
        source: "runner-manifest".to_string(),
        evidence,
    }
}

fn evidence(record: RecoveryEvidenceRecord) -> RecoveryEvidence {
    RecoveryEvidence::new(record).expect("valid fixture evidence")
}

async fn admit_session(store: &SessionObligationStore, session_id: &str) -> Result<()> {
    store
        .admit_start(&admission(
            session_id,
            nonterminal_state(
                session_id,
                0,
                DesiredProgress::Progressing,
                ObservedExecution::Absent,
            ),
        ))
        .await?;
    Ok(())
}

/// Admit an in-place profile transition of `source` that has fenced its
/// source generation (the `target_preparing` state with
/// `source_epoch_fenced`), as the M3 terminal-race test does.
async fn admit_fenced_transition(
    store: &SessionObligationStore,
    parent: &str,
    source: &ah_local_db::SessionObligation,
) -> Result<String> {
    let root = unique("fenced-transition-root");
    let mut request = same_executor_profile_transition_admission(
        &root,
        source,
        profile(ExecutorSelector::Current),
    )?;
    let mut evidence = request.operation.evidence().clone();
    request
        .operation
        .transition_to(ContinuationOperationState::Checkpointing, evidence.clone())?;
    evidence.checkpoint = Some(AhrContinuationCheckpoint {
        checkpoint_id: format!("ahr:sha256:{}", request.operation.operation_id()),
        content_digest: digest('6'),
        source_session_id: parent.to_string(),
        recording_id: format!("recording:{parent}"),
        acknowledged_event_sequence: 17,
        session_moment_id: format!("moment:{parent}:17"),
        filesystem_content_id: "fs:sha256:transition-cut".to_string(),
        source_profile_generation: source.profile_generation,
        source_native_identity: Some(format!("native:{parent}")),
        source_executor_id: source.executor_id.clone().context("executor")?,
        source_execution_epoch: source.execution_epoch,
        launch_capsule_revision: source
            .launch_capsule
            .as_ref()
            .context("capsule")?
            .revision
            .clone(),
        coverage_manifest_digest: digest('7'),
        operation_id: request.operation.operation_id().to_string(),
        initiator: initiator(parent),
    });
    request
        .operation
        .transition_to(ContinuationOperationState::SourceFencing, evidence.clone())?;
    evidence.source_epoch_fenced = true;
    request
        .operation
        .transition_to(ContinuationOperationState::TargetPreparing, evidence)?;
    store.admit_continuation(&request).await?;
    Ok(request.operation.operation_id().to_string())
}

/// §5 "Persistence": every `RecoveryEvidence` the supervisor acts on is
/// stored as its own durable, append-only record of the session (class,
/// epoch, identities and source) before the action it selects, whether or not
/// that action has an instruction, and a persisted instruction refers to the
/// record instead of carrying the only copy.
#[tokio::test]
async fn test_session_supervision_recovery_evidence_is_persisted_before_its_action() -> Result<()> {
    let log =
        TestLog::new("test_session_supervision_recovery_evidence_is_persisted_before_its_action");
    let result: Result<()> = async {
        let (directory, databases) = callback_visible_databases(&log).await?;
        let mut checks = 0usize;
        for (backend, db) in databases {
            let mut db = db;
            let store = SessionObligationStore::new(db.pool(), &TenantContext::default());
            let session = unique(&format!("evidence-ledger-{backend}"));

            // A session without an obligation has no ledger.
            let orphan = unique("no-obligation");
            let refused = store
                .record_recovery_evidence(&evidence_entry(
                    &orphan,
                    "orphan-1",
                    0,
                    evidence(RecoveryEvidenceRecord::Crash {
                        crash: CrashEvidence::AbnormalExit { code: 3 },
                    }),
                ))
                .await;
            anyhow::ensure!(refused.is_err(), "{backend}: evidence of no obligation: {refused:?}");
            checks += 1;

            // Evidence whose action has no instruction is stored too: a turn
            // end (dormant), an ambiguous loss (preserve and reconcile).
            admit_session(&store, &session).await?;
            let turn_end = evidence(RecoveryEvidenceRecord::AwaitingInput {
                turn_end_event_id: format!("turn-end:{session}"),
            });
            let ambiguous = evidence(RecoveryEvidenceRecord::Ambiguous {
                ambiguity: ah_domain_types::session_supervision::AmbiguityKind::ExecutionLiveness,
                detail: "the recorder's connection was lost".to_string(),
            });
            let first = store
                .record_recovery_evidence(&evidence_entry(&session, "turn-end-1", 0, turn_end.clone()))
                .await?;
            let second = store
                .record_recovery_evidence(&evidence_entry(&session, "loss-1", 0, ambiguous.clone()))
                .await?;
            anyhow::ensure!(
                first.sequence == 1
                    && first.class == RecoveryEvidenceClass::AwaitingInput
                    && first.source == "runner-manifest"
                    && second.sequence == 2
                    && second.class == RecoveryEvidenceClass::Ambiguous,
                "{backend}: records are appended in order with their class and source: {first:?} {second:?}"
            );
            // A replay returns the stored record; another record under the
            // same identity is refused and changes nothing.
            let replay = store
                .record_recovery_evidence(&evidence_entry(&session, "turn-end-1", 0, turn_end.clone()))
                .await?;
            anyhow::ensure!(replay == first, "{backend}: replay returns the stored record");
            for (what, entry) in [
                ("other evidence", evidence_entry(&session, "turn-end-1", 0, ambiguous.clone())),
                ("another epoch", evidence_entry(&session, "turn-end-1", 1, turn_end.clone())),
                ("another source", NewRecoveryEvidence {
                    source: "recorder".to_string(),
                    ..evidence_entry(&session, "turn-end-1", 0, turn_end.clone())
                }),
            ] {
                let conflict = store.record_recovery_evidence(&entry).await;
                anyhow::ensure!(
                    matches!(conflict, Err(ah_local_db::Error::Conflict(_))),
                    "{backend}: {what} under a recorded identity is refused: {conflict:?}"
                );
            }
            anyhow::ensure!(
                store.list_recovery_evidence(&session).await? == vec![first.clone(), second.clone()],
                "{backend}: refusals leave the ledger as it was"
            );
            checks += 6;

            // An instruction whose evidence was never recorded is refused,
            // and no attempt is written; once recorded, the attempt refers to
            // the record.
            let authority = store
                .claim_recovery(&session, 0, "supervisor-e", 60, RecoveryCause::AgentCrash)
                .await?
                .authority
                .context("the claim wins")?;
            let instruction = crash_instruction(&session, authority.recovery_attempt, None);
            let key = unique("evidence-attempt");
            let unrecorded = store
                .record_recovery_attempt(&session, &authority, RecoveryCause::AgentCrash, &key, Some(&instruction))
                .await;
            anyhow::ensure!(
                matches!(&unrecorded, Err(ah_local_db::Error::Conflict(message)) if message.contains("not recorded")),
                "{backend}: an instruction is never the only copy of its evidence: {unrecorded:?}"
            );
            anyhow::ensure!(store.list_recovery_attempts(&session).await?.is_empty(), "{backend}: nothing persisted");
            let crash = store
                .record_recovery_evidence(&evidence_entry(&session, "crash-1", 0, instruction.evidence().clone()))
                .await?;
            let attempt = store
                .record_recovery_attempt(&session, &authority, RecoveryCause::AgentCrash, &key, Some(&instruction))
                .await?;
            anyhow::ensure!(
                attempt.evidence_record_id.as_deref() == Some(crash.evidence_record_id.as_str())
                    && crash.evidence == *instruction.evidence()
                    && crash.class == RecoveryEvidenceClass::Crash,
                "{backend}: the instruction refers to its evidence's record: {attempt:?} {crash:?}"
            );
            checks += 3;

            // Everything survives a reopen, in order, and the attempt still
            // refers to its record.
            drop(store);
            db = reopen_pin_fixture_database(backend, &directory, &db).await?;
            let store = SessionObligationStore::new(db.pool(), &TenantContext::default());
            let ledger = store.list_recovery_evidence(&session).await?;
            anyhow::ensure!(
                ledger == vec![first.clone(), second.clone(), crash.clone()],
                "{backend}: the ledger survives a reopen: {ledger:?}"
            );
            let attempts = store.list_recovery_attempts(&session).await?;
            anyhow::ensure!(
                attempts.len() == 1
                    && attempts[0].evidence_record_id.as_deref() == Some("crash-1")
                    && attempts[0].instruction.as_ref() == Some(&instruction),
                "{backend}: the attempt refers to the record after a reopen: {attempts:?}"
            );
            checks += 2;

            // A row an older build wrote (no reference) stays readable.
            let bind = if backend == "postgres" { "$1" } else { "?" };
            sqlx::query(&format!(
                "UPDATE session_recovery_attempts SET evidence_record_id = NULL \
                 WHERE effect_idempotency_key = {bind}"
            ))
            .bind(&key)
            .execute(db.pool())
            .await?;
            let older = store.list_recovery_attempts(&session).await?;
            anyhow::ensure!(
                older.len() == 1 && older[0].evidence_record_id.is_none() && older[0].instruction.as_ref() == Some(&instruction),
                "{backend}: an older build's attempt row is readable: {older:?}"
            );
            checks += 1;

            // A tampered record is refused on read: an OOM without a source
            // that attributes the termination, and a record filed under
            // another class.
            let tampered_session = unique(&format!("evidence-tamper-{backend}"));
            admit_session(&store, &tampered_session).await?;
            store
                .record_recovery_evidence(&evidence_entry(
                    &tampered_session,
                    "oom-1",
                    0,
                    evidence(RecoveryEvidenceRecord::ConfirmedOom {
                        source: OomEvidenceSource::SystemdServiceResult {
                            unit: "ah-session.scope".to_string(),
                            result: "oom-kill".to_string(),
                        },
                        pid: Some(4242),
                        termination: Some(ProcessTermination::Signaled {
                            signal: TerminationSignal::Kill,
                            core_dumped: false,
                        }),
                    }),
                ))
                .await?;
            sqlx::query(&format!(
                "UPDATE session_recovery_evidence SET evidence_json = \
                 replace(evidence_json, '\"oom-kill\"', '\"exit-code\"') WHERE session_id = {bind}"
            ))
            .bind(&tampered_session)
            .execute(db.pool())
            .await?;
            anyhow::ensure!(
                store.list_recovery_evidence(&tampered_session).await.is_err(),
                "{backend}: an OOM whose source no longer attributes it is refused on read"
            );
            sqlx::query(&format!(
                "UPDATE session_recovery_evidence SET evidence_json = \
                 replace(evidence_json, '\"exit-code\"', '\"oom-kill\"'), evidence_class = 'crash' \
                 WHERE session_id = {bind}"
            ))
            .bind(&tampered_session)
            .execute(db.pool())
            .await?;
            anyhow::ensure!(
                store.list_recovery_evidence(&tampered_session).await.is_err(),
                "{backend}: a record filed under another class is refused on read"
            );
            checks += 2;
            db.pool().close().await;
        }
        log.record(format!("{checks} checks"));
        let _ = writeln!(std::io::stderr().lock(), "recovery evidence persistence: {checks} checks");
        Ok(())
    }
    .await;
    result.with_context(|| log.hint())
}

/// §5 `ContinuationSourceFenced`: an open in-place operation that fenced the
/// session's source generation is read from the store as that typed record,
/// naming the operation and the fenced generation; the supervisor stores it
/// before it defers to the operation. An operation that has not fenced its
/// source and a fork produce none.
#[tokio::test]
async fn test_session_supervision_continuation_source_fenced_is_recorded() -> Result<()> {
    let log = TestLog::new("test_session_supervision_continuation_source_fenced_is_recorded");
    let result: Result<()> = async {
        let mut checks = 0usize;
        for (backend, db) in databases(&log).await? {
            let store = SessionObligationStore::new(db.pool(), &TenantContext::default());

            // Not fenced yet: no record.
            let (unfenced_parent, unfenced_source) =
                start_continuation_parent(&store, backend, "unfenced-source").await?;
            let unfenced = same_executor_profile_transition_admission(
                &unique("unfenced-root"),
                &unfenced_source,
                profile(ExecutorSelector::Current),
            )?;
            store.admit_continuation(&unfenced).await?;
            anyhow::ensure!(
                store.continuation_source_fence(&unfenced_parent).await?.is_none(),
                "{backend}: an operation that has not fenced its source owns no generation"
            );

            // A fork leaves its parent unchanged: no record.
            let (fork_parent, _) =
                start_continuation_parent(&store, backend, "fork-source").await?;
            let fork_root = unique("fork-source-root");
            let (fork_effects, fork_operation) = fork_operation_with_provenance(
                &fork_root,
                &fork_parent,
                ExecutorSelector::Current,
                "executor-a",
            )?;
            let child = exact_fork_child(&fork_effects, &fork_operation);
            store
                .admit_continuation(&fork_admission(
                    &fork_root,
                    &fork_effects,
                    fork_operation,
                    child,
                    "executor-a",
                )?)
                .await?;
            anyhow::ensure!(
                store.continuation_source_fence(&fork_parent).await?.is_none(),
                "{backend}: a fork fences no source generation"
            );
            checks += 2;

            // Fenced: the typed record names the operation and the generation.
            let (parent, source) =
                start_continuation_parent(&store, backend, "fenced-source").await?;
            let operation_id = admit_fenced_transition(&store, &parent, &source).await?;
            let fenced = store
                .continuation_source_fence(&parent)
                .await?
                .context("the fenced source is typed evidence")?;
            anyhow::ensure!(
                fenced.class() == RecoveryEvidenceClass::ContinuationSourceFenced
                    && *fenced.record()
                        == RecoveryEvidenceRecord::ContinuationSourceFenced {
                            operation_id: operation_id.clone(),
                            fenced_execution_epoch: source.execution_epoch,
                        }
                    && fenced.recovery_cause().is_none(),
                "{backend}: the fenced source names its operation and generation: {fenced:?}"
            );
            // The supervisor stores it before it defers (§5 "Persistence").
            let stored = store
                .record_recovery_evidence(&NewRecoveryEvidence {
                    evidence_record_id: format!("fenced:{operation_id}"),
                    session_id: parent.clone(),
                    execution_epoch: source.execution_epoch,
                    source: "supervisor".to_string(),
                    evidence: fenced.clone(),
                })
                .await?;
            anyhow::ensure!(
                store.list_recovery_evidence(&parent).await? == vec![stored.clone()]
                    && stored.class == RecoveryEvidenceClass::ContinuationSourceFenced
                    && stored.execution_epoch == source.execution_epoch,
                "{backend}: the fenced source is a durable record of the session: {stored:?}"
            );
            // Its execution ending is no recovery incident and changes
            // nothing on the obligation or the operation.
            let obligation = store.get(&parent).await?.context("row")?;
            let operation = store.get_continuation(&operation_id).await?.context("operation")?;
            anyhow::ensure!(
                obligation.desired_progress() == DesiredProgress::Progressing
                    && operation.operation.state() == ContinuationOperationState::TargetPreparing,
                "{backend}: recording the fence changes no obligation or operation"
            );
            checks += 3;
        }
        log.record(format!("{checks} checks"));
        let _ = writeln!(
            std::io::stderr().lock(),
            "continuation source fenced: {checks} checks"
        );
        Ok(())
    }
    .await;
    result.with_context(|| log.hint())
}

fn stale_target(
    stored: &StoredRecoveryEvidence,
) -> Option<(&TerminalObservation, &StaleContinuationTarget)> {
    match stored.evidence.record() {
        RecoveryEvidenceRecord::StaleContinuationProof {
            presented,
            presented_for,
        } => Some((presented, presented_for)),
        _ => None,
    }
}

/// §5 `StaleContinuationProof`, SS-14 "Stale completion": the store's
/// terminal write refuses a completion proof of a source generation an open
/// in-place operation fenced, and one naming a fork child's parent, and
/// records each as this typed evidence with the generation or child it was
/// presented for. Neither closes anything, a retried commit replays the same
/// record, and what is not a stale continuation proof (an authorized action
/// on a fenced session, a foreign identity) is refused without one.
#[tokio::test]
async fn test_session_supervision_stale_continuation_proof_is_refused_and_recorded() -> Result<()> {
    let log =
        TestLog::new("test_session_supervision_stale_continuation_proof_is_refused_and_recorded");
    let result: Result<()> = async {
        let mut checks = 0usize;
        for (backend, db) in databases(&log).await? {
            let store = SessionObligationStore::new(db.pool(), &TenantContext::default());

            // 1. A proof of the superseded source generation.
            let (parent, source) = start_continuation_parent(&store, backend, "stale-source").await?;
            let operation_id = admit_fenced_transition(&store, &parent, &source).await?;
            let before = store.get(&parent).await?.context("row")?;
            let terminal = terminal_state(&parent, source.execution_epoch, ObservedExecution::Live);
            let outcome = store.commit_terminal_judged(&terminal, source.claim_epoch).await?;
            let TerminalCommit::StaleContinuationProof(stored) = outcome else {
                anyhow::bail!("{backend}: a fenced generation's proof is stale: {outcome:?}");
            };
            let (presented, target) = stale_target(&stored).context("a stale proof record")?;
            anyhow::ensure!(
                stored.class == RecoveryEvidenceClass::StaleContinuationProof
                    && *target
                        == StaleContinuationTarget::SupersededGeneration {
                            operation_id: operation_id.clone(),
                            superseded_execution_epoch: source.execution_epoch,
                        }
                    && matches!(presented, TerminalObservation::CompletionProof { .. })
                    && stored.session_id == parent
                    && stored.execution_epoch == source.execution_epoch
                    && stored.source == ah_local_db::COMMIT_TERMINAL_EVIDENCE_SOURCE,
                "{backend}: recorded with the superseded generation: {stored:?}"
            );
            let obligation = store.get(&parent).await?.context("row")?;
            let operation = store.get_continuation(&operation_id).await?.context("operation")?;
            anyhow::ensure!(
                obligation.desired_progress() == DesiredProgress::Progressing
                    && obligation == before
                    && operation.operation.state() == ContinuationOperationState::TargetPreparing,
                "{backend}: the stale proof closes nothing and changes no operation: {:?} r{} {:?}",
                obligation.desired_progress(),
                obligation.revision,
                operation.operation.state()
            );
            // The retried commit is refused again and replays the record;
            // the bool form reports the refusal.
            let retried = store.commit_terminal(&terminal, source.claim_epoch).await;
            anyhow::ensure!(
                matches!(&retried, Err(ah_local_db::Error::Conflict(message)) if message.contains("stale")),
                "{backend}: the bool form refuses the stale proof: {retried:?}"
            );
            anyhow::ensure!(
                store.list_recovery_evidence(&parent).await? == vec![(*stored).clone()],
                "{backend}: a retried commit replays the one record"
            );
            // An authorized action on the fenced session is no proof: it is
            // refused (terminal control goes through the operation) without a
            // stale-proof record.
            let authorized = store
                .commit_terminal_judged(
                    &authorized_terminal_state(&parent, source.execution_epoch, ObservedExecution::Live, TerminalActionKind::Cancel),
                    source.claim_epoch,
                )
                .await;
            anyhow::ensure!(
                matches!(authorized, Err(ah_local_db::Error::Conflict(_))),
                "{backend}: an authorized action on a fenced session is refused: {authorized:?}"
            );
            anyhow::ensure!(store.list_recovery_evidence(&parent).await?.len() == 1, "{backend}: no record for it");
            checks += 6;

            // 2. A fork child presented its parent's proof.
            let (fork_parent, _) = start_continuation_parent(&store, backend, "stale-fork").await?;
            let fork_root = unique("stale-fork-root");
            let (fork_effects, fork_operation) = fork_operation_with_provenance(
                &fork_root,
                &fork_parent,
                ExecutorSelector::Current,
                "executor-a",
            )?;
            let fork_operation_id = fork_operation.operation_id().to_string();
            let child = exact_fork_child(&fork_effects, &fork_operation);
            let child_revision = child.capability_revision.clone();
            store
                .admit_continuation(&fork_admission(&fork_root, &fork_effects, fork_operation, child, "executor-a")?)
                .await?;
            let child_id = fork_effects.child_session_id.clone();
            let child_proof = |identity: String| {
                let mut acceptance = completion_acceptance_with_proof(
                    &child_id,
                    0,
                    CompletionProof::ProviderTerminalJob {
                        proof_id: format!("proof:{identity}"),
                        job_identity: identity,
                        execution_epoch: 0,
                    },
                );
                acceptance.capability_revision = child_revision.clone();
                acceptance.accepted_capability_revision = child_revision.clone();
                let mut state = nonterminal_state(&child_id, 0, DesiredProgress::Progressing, ObservedExecution::Absent);
                state
                    .transition_desired_progress(
                        DesiredProgress::Terminal,
                        Some(TerminalTransitionEvidence::Completion { acceptance }),
                    )
                    .expect("terminal");
                state
            };
            let outcome = store.commit_terminal_judged(&child_proof(provider_job(&fork_parent)), 0).await?;
            let TerminalCommit::StaleContinuationProof(stored) = outcome else {
                anyhow::bail!("{backend}: the parent's proof is stale for the fork child: {outcome:?}");
            };
            let (_, target) = stale_target(&stored).context("a stale proof record")?;
            anyhow::ensure!(
                *target
                    == StaleContinuationTarget::ForkChild {
                        operation_id: fork_operation_id.clone(),
                        child_session_id: child_id.clone(),
                    }
                    && stored.session_id == child_id,
                "{backend}: recorded with the fork child: {stored:?}"
            );
            anyhow::ensure!(
                store.get(&child_id).await?.context("child")?.desired_progress() == DesiredProgress::Progressing
                    && store.get(&fork_parent).await?.context("parent")?.desired_progress() == DesiredProgress::Progressing,
                "{backend}: the stale proof closes neither the child nor the parent"
            );
            // A proof naming neither the child nor its parent is an ordinary
            // identity refusal, with no stale-proof record.
            let foreign = store.commit_terminal_judged(&child_proof(provider_job("another-session")), 0).await;
            anyhow::ensure!(
                matches!(&foreign, Err(ah_local_db::Error::Conflict(message)) if message.contains("names no identity")),
                "{backend}: a foreign identity is refused untyped: {foreign:?}"
            );
            anyhow::ensure!(
                store.list_recovery_evidence(&child_id).await? == vec![(*stored).clone()],
                "{backend}: the foreign proof left no record"
            );
            // The child still closes by its own authorized action.
            anyhow::ensure!(
                store
                    .commit_terminal(&authorized_terminal_state(&child_id, 0, ObservedExecution::Absent, TerminalActionKind::Cancel), 0)
                    .await?,
                "{backend}: the child's own authorized cancel closes it"
            );
            checks += 5;
        }
        log.record(format!("{checks} checks"));
        let _ = writeln!(std::io::stderr().lock(), "stale continuation proof: {checks} checks");
        Ok(())
    }
    .await;
    result.with_context(|| log.hint())
}
