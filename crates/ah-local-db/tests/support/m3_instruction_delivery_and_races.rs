// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Session Supervision milestone M3, phase 3: the durable boundary of
//! recovery instructions (§5 SS-12), the terminal race (§8 SS-14) and the
//! authorization of continuation requests (§7.2 SS-13).
//!
//! Every test runs against the real obligation store on a file-backed SQLite
//! database and on the ephemeral PostgreSQL database the canonical test
//! target provides. A crash is simulated at the store boundary: the pool is
//! closed and the database is opened again, so only what was committed
//! survives, and a supervisor that crashed keeps none of its in-memory claim
//! authority.
//!
//! Test doubles, and why each is needed:
//!
//! - The agent's prompt channel is a `Vec` of the instruction ids "sent".
//!   The runner that would deliver them is milestone M4's and does not exist
//!   yet; what is under test is which sends the store permits, so the vector
//!   records exactly the sends a consumption granted.
//! - A crashed supervisor's lease is expired by writing an old deadline into
//!   `claim_lease_deadline` (the M1 tests' `expire_claim_lease`). The lease is
//!   judged by database time and lasts at least a second; waiting it out on
//!   both backends would only slow the test, and the write is what time
//!   passing would do.
//! - The source session of a continuation is started through M1's
//!   `FaultInjectedStart`, which allocates no real process (its justification
//!   is in the M1 file).
//! - The terminal race's replacement-stop confirmation (M4) is a value the
//!   test writes, not one a real stop produced: what is under test here is
//!   the store's gate (a terminal commit naming a fence waits for a recorded
//!   stop of that fence's replacement, and a stop of another fence or epoch
//!   is refused). The physical stop of a real process tree, and its record,
//!   is `test_session_supervision_fenced_replacement_is_stopped_before_terminal`
//!   in `crates/ah-session-supervision`.

use super::*;
use ah_domain_types::session_supervision::{
    AgentRequestCapability, ApprovalRule, AuthorityDimension, AuthorizationOutcome,
    AuthorizationRefusal, ContinuationApprovalPolicy, ContinuationAuthorizationRequest,
    DeliveryHistorySource, InstructionDeliveryEvidence, InstructionDeliveryState, ProfileAuthority,
    RecoveryAttemptState, RequestAuthority, authorize_continuation,
};
use ah_local_db::{InstructionConsumption, RecoveryAttempt, RecoveryLaunch};

/// Where the first supervisor stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CrashPoint {
    /// The attempt and its instruction are persisted; nothing launched.
    BeforeSpawn,
    /// The launch was begun (a replacement may exist); nothing consumed.
    AfterSpawn,
    /// The instruction was consumed, and the process died before sending.
    BeforeRequestSend,
    /// The instruction was sent and the acknowledgement was lost.
    AfterRequestSentAckLost,
    /// The instruction was sent and its acceptance recorded.
    AfterAcceptedRequest,
}

const CRASH_POINTS: [CrashPoint; 5] = [
    CrashPoint::BeforeSpawn,
    CrashPoint::AfterSpawn,
    CrashPoint::BeforeRequestSend,
    CrashPoint::AfterRequestSentAckLost,
    CrashPoint::AfterAcceptedRequest,
];

/// The instruction ids the store permitted to be sent, in order.
#[derive(Default)]
struct PromptChannel {
    sent: Vec<String>,
}

impl PromptChannel {
    fn send_if_granted(&mut self, consumption: &InstructionConsumption) -> bool {
        match consumption {
            InstructionConsumption::Granted(instruction) => {
                self.sent.push(instruction.identity().instruction_id());
                true
            }
            InstructionConsumption::NotGranted { .. } => false,
        }
    }

    fn sends_of(&self, instruction_id: &str) -> usize {
        self.sent.iter().filter(|sent| sent.as_str() == instruction_id).count()
    }
}

async fn open_recovering_session(
    store: &SessionObligationStore,
    session_id: &str,
    owner: &str,
) -> Result<RecoveryClaimAuthority> {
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
    // The crash every instruction of these tests states is recorded first
    // (§5 "Persistence"), as the supervisor records the evidence it acts on.
    record_crash_evidence(store, session_id).await?;
    store
        .claim_recovery(session_id, 0, owner, 60, RecoveryCause::AgentCrash)
        .await?
        .authority
        .context("the first claim wins")
}

fn attempt_of<'a>(attempts: &'a [RecoveryAttempt], key: &str) -> &'a RecoveryAttempt {
    attempts
        .iter()
        .find(|attempt| attempt.effect_idempotency_key == key)
        .unwrap_or_else(|| panic!("no attempt {key}"))
}

/// Drive the first supervisor up to `point`.
async fn run_until(
    store: &SessionObligationStore,
    session_id: &str,
    authority: &RecoveryClaimAuthority,
    key: &str,
    channel: &mut PromptChannel,
    point: CrashPoint,
) -> Result<()> {
    let instruction = crash_instruction(
        session_id,
        authority.recovery_attempt,
        Some("a background shell ran `cargo watch -x test`"),
    );
    let attempt = store
        .record_recovery_attempt(
            session_id,
            authority,
            RecoveryCause::AgentCrash,
            key,
            Some(&instruction),
        )
        .await?;
    anyhow::ensure!(
        attempt.instruction.as_ref() == Some(&instruction)
            && attempt.instruction_delivery == Some(InstructionDeliveryState::Persisted)
            && attempt.state == RecoveryAttemptState::Planned,
        "the instruction is persisted before anything is delivered: {attempt:?}"
    );
    if point == CrashPoint::BeforeSpawn {
        return Ok(());
    }
    anyhow::ensure!(matches!(
        store.begin_recovery_launch(session_id, authority, key).await?,
        RecoveryLaunch::Granted(_)
    ));
    if point == CrashPoint::AfterSpawn {
        return Ok(());
    }
    let consumption = store.consume_recovery_instruction(session_id, authority, key).await?;
    anyhow::ensure!(matches!(consumption, InstructionConsumption::Granted(_)));
    if point == CrashPoint::BeforeRequestSend {
        return Ok(());
    }
    channel.send_if_granted(&consumption);
    if point == CrashPoint::AfterRequestSentAckLost {
        return Ok(());
    }
    store
        .record_instruction_delivery(
            session_id,
            authority,
            key,
            &InstructionDeliveryEvidence::TransportAccepted {
                provider_response_identity: format!("response:{session_id}"),
            },
        )
        .await?;
    Ok(())
}

/// The generation's attempt and instruction are each recorded once, and the
/// channel saw at most one send per instruction id. Every attempt carries an
/// instruction except the generations in `without_instruction`, which carry
/// none at all.
fn assert_one_instruction_per_generation(
    attempts: &[RecoveryAttempt],
    channel: &PromptChannel,
    without_instruction: &[u64],
    context: &str,
) -> Result<()> {
    let mut generations = BTreeMap::new();
    for attempt in attempts {
        *generations.entry(attempt.attempt_number).or_insert(0usize) += 1;
        if without_instruction.contains(&attempt.attempt_number) {
            anyhow::ensure!(
                attempt.instruction.is_none()
                    && attempt.instruction_id.is_none()
                    && attempt.instruction_delivery.is_none(),
                "{context}: generation {} carries no instruction: {attempt:?}",
                attempt.attempt_number
            );
            continue;
        }
        let instruction = attempt.instruction.as_ref().context("every other attempt has one")?;
        anyhow::ensure!(
            attempt.instruction_id.as_deref()
                == Some(instruction.identity().instruction_id().as_str())
                && instruction.recovery_generation() == attempt.attempt_number
                && instruction.attribution()
                    == ah_domain_types::session_supervision::InstructionAttribution::SUPERVISOR,
            "{context}: the stored instruction is the generation's, system-attributed: {attempt:?}"
        );
        anyhow::ensure!(
            channel.sends_of(&instruction.identity().instruction_id()) <= 1,
            "{context}: instruction {} was sent {} times",
            instruction.identity().instruction_id(),
            channel.sends_of(&instruction.identity().instruction_id())
        );
    }
    anyhow::ensure!(
        generations.values().all(|count| *count == 1),
        "{context}: a generation has more than one attempt: {generations:?}"
    );
    Ok(())
}

/// Crashes before spawn, after spawn, before the request is sent, after a
/// send whose acknowledgement was lost, and after an accepted request never
/// produce two AH recovery instructions (or two sends) for one generation,
/// and a delivery that cannot be proven is recorded ambiguous.
#[tokio::test]
async fn test_session_supervision_instruction_generation_idempotent() -> Result<()> {
    let log = TestLog::new("test_session_supervision_instruction_generation_idempotent");
    let result: Result<()> = async {
        let (directory, databases) = callback_visible_databases(&log).await?;
        let mut checks = 0usize;
        for (backend, db) in databases {
            let mut db = db;
            for point in CRASH_POINTS {
                let context = format!("{backend} {point:?}");
                // --- A: the store is lost under a surviving supervisor, which
                // retries every step with its own claim.
                let retry_session = unique(&format!("retry-{backend}"));
                let retry_key = unique("retry-attempt");
                let mut channel = PromptChannel::default();
                let store = SessionObligationStore::new(db.pool(), &TenantContext::default());
                let authority = open_recovering_session(&store, &retry_session, "supervisor-a").await?;
                run_until(&store, &retry_session, &authority, &retry_key, &mut channel, point).await?;
                drop(store);
                db = reopen_pin_fixture_database(backend, &directory, &db).await?;
                let store = SessionObligationStore::new(db.pool(), &TenantContext::default());
                let instruction = crash_instruction(
                    &retry_session,
                    authority.recovery_attempt,
                    Some("a background shell ran `cargo watch -x test`"),
                );
                let replay = store
                    .record_recovery_attempt(
                        &retry_session,
                        &authority,
                        RecoveryCause::AgentCrash,
                        &retry_key,
                        Some(&instruction),
                    )
                    .await?;
                anyhow::ensure!(replay.instruction.as_ref() == Some(&instruction), "{context}: replay");
                anyhow::ensure!(
                    store
                        .record_recovery_attempt(
                            &retry_session,
                            &authority,
                            RecoveryCause::AgentCrash,
                            &unique("second-attempt"),
                            Some(&crash_instruction(&retry_session, authority.recovery_attempt, None)),
                        )
                        .await
                        .is_err(),
                    "{context}: a second instruction for the generation is refused"
                );
                let launch = store.begin_recovery_launch(&retry_session, &authority, &retry_key).await?;
                anyhow::ensure!(
                    matches!(launch, RecoveryLaunch::Granted(_)) == (point == CrashPoint::BeforeSpawn),
                    "{context}: only a never-launched attempt launches on retry: {launch:?}"
                );
                for _ in 0..2 {
                    let consumption =
                        store.consume_recovery_instruction(&retry_session, &authority, &retry_key).await?;
                    channel.send_if_granted(&consumption);
                }
                let attempts = store.list_recovery_attempts(&retry_session).await?;
                assert_one_instruction_per_generation(&attempts, &channel, &[], &context)?;
                let expected_sends = usize::from(point != CrashPoint::BeforeRequestSend);
                anyhow::ensure!(
                    channel.sent.len() == expected_sends,
                    "{context}: retry sends {:?}, expected {expected_sends}",
                    channel.sent
                );
                checks += 3;

                // --- B: the supervisor itself crashes; its claim authority
                // is gone and a successor claims the next generation.
                let crash_session = unique(&format!("crash-{backend}"));
                let first_key = unique("first-attempt");
                let mut channel = PromptChannel::default();
                let first = open_recovering_session(&store, &crash_session, "supervisor-a").await?;
                run_until(&store, &crash_session, &first, &first_key, &mut channel, point).await?;
                drop(store);
                db = reopen_pin_fixture_database(backend, &directory, &db).await?;
                let store = SessionObligationStore::new(db.pool(), &TenantContext::default());
                expire_claim_lease(&db, &crash_session, &first).await?;
                let successor = store
                    .claim_recovery(&crash_session, first.execution_epoch, "supervisor-b", 60, RecoveryCause::AgentCrash)
                    .await?
                    .authority
                    .context("the successor claims after the lease expired")?;
                anyhow::ensure!(successor.recovery_attempt == first.recovery_attempt + 1);
                // The crashed generation can act no more.
                anyhow::ensure!(
                    store.begin_recovery_launch(&crash_session, &first, &first_key).await.is_err()
                        && store.consume_recovery_instruction(&crash_session, &first, &first_key).await.is_err(),
                    "{context}: the superseded claim launches and consumes nothing"
                );
                let second_key = unique("second-generation-attempt");
                let second = crash_instruction(&crash_session, successor.recovery_attempt, None);
                // A crash after consumption and before the send leaves an
                // outcome nothing can tell: it is reconciled as ambiguous,
                // and the successor's generation is blocked until someone
                // resolves the ambiguity (SS-12, operator decision
                // 2026-11-23): it records no attempt, launches nothing and
                // sends nothing.
                let first_ambiguous = point == CrashPoint::BeforeRequestSend;
                let earlier = store.list_recovery_attempts(&crash_session).await?;
                let first_attempt = attempt_of(&earlier, &first_key).clone();
                // A consumed instruction whose outcome is unknown is
                // reconciled before a new instruction is persisted.
                if first_attempt.instruction_delivery == Some(InstructionDeliveryState::Consumed) {
                    let refused = store
                        .record_recovery_attempt(&crash_session, &successor, RecoveryCause::AgentCrash, &second_key, Some(&second))
                        .await;
                    anyhow::ensure!(
                        matches!(refused, Err(ah_local_db::Error::Conflict(_))),
                        "{context}: an unreconciled consumption holds the next instruction: {refused:?}"
                    );
                    let evidence = if point == CrashPoint::AfterRequestSentAckLost {
                        InstructionDeliveryEvidence::RecordedInHistory {
                            source: DeliveryHistorySource::AhSessionHistory,
                            record_id: format!("ahr-event:{crash_session}:recovery-instruction"),
                        }
                    } else {
                        InstructionDeliveryEvidence::Undetermined {
                            reason: "the supervisor stopped after consuming; no request history \
                                     is declared"
                                .to_string(),
                        }
                    };
                    store.record_instruction_delivery(&crash_session, &successor, &first_key, &evidence).await?;
                    checks += 1;
                    if first_ambiguous {
                        let reconciled = store.list_recovery_attempts(&crash_session).await?;
                        anyhow::ensure!(
                            ah_local_db::ambiguous_instruction_generation(&reconciled)
                                == Some(first.recovery_attempt),
                            "{context}: the ledger names the ambiguous generation"
                        );
                        // With or without an instruction, the next
                        // generation's attempt is refused.
                        for instruction in [Some(&second), None] {
                            let held = store
                                .record_recovery_attempt(&crash_session, &successor, RecoveryCause::AgentCrash, &second_key, instruction)
                                .await;
                            anyhow::ensure!(
                                matches!(&held, Err(ah_local_db::Error::Conflict(message)) if message.contains("ambiguous_instruction_delivery")),
                                "{context}: an ambiguous earlier instruction blocks the next generation (instruction={}): {held:?}",
                                instruction.is_some()
                            );
                        }
                        // The supervisor records the block (SS-3), shown to
                        // the user and not retried automatically.
                        let blocked = store
                            .update_recovery_status(
                                &crash_session,
                                &successor,
                                successor.obligation_revision,
                                &RecoveryStatusUpdate {
                                    cause: Some(RecoveryCause::AgentCrash),
                                    attempt: successor.recovery_attempt,
                                    blocked: Some(BlockedRecovery {
                                        kind: BlockedRecoveryKind::AmbiguousInstructionDelivery,
                                        public_reason: format!(
                                            "it is not known whether the agent received the recovery \
                                             instruction of generation {}",
                                            first.recovery_attempt
                                        ),
                                        retryable: false,
                                        automatic_attempts_exhausted: false,
                                    }),
                                    ..RecoveryStatusUpdate::default()
                                },
                            )
                            .await?;
                        anyhow::ensure!(
                            blocked.observed_execution() == ObservedExecution::Blocked
                                && blocked.blocked_recovery.as_ref().map(|b| b.kind)
                                    == Some(BlockedRecoveryKind::AmbiguousInstructionDelivery)
                                && blocked.desired_progress() == DesiredProgress::Progressing
                                && !blocked.is_automatic_recovery_candidate(),
                            "{context}: recovery_blocked / ambiguous_instruction_delivery, open, not \
                             an automatic candidate: {blocked:?}"
                        );
                        let stored = store.get(&crash_session).await?.context("row")?;
                        anyhow::ensure!(
                            stored.blocked_recovery == blocked.blocked_recovery
                                && serde_json::to_value(BlockedRecoveryKind::AmbiguousInstructionDelivery)?
                                    == serde_json::json!("ambiguous_instruction_delivery"),
                            "{context}: the block is durable under its reason: {stored:?}"
                        );
                        checks += 3;
                    }
                }
                if !first_ambiguous {
                store
                    .record_recovery_attempt(
                        &crash_session,
                        &successor,
                        RecoveryCause::AgentCrash,
                        &second_key,
                        Some(&second),
                    )
                    .await?;
                // A predecessor's replacement that may run holds the next launch.
                if first_attempt.state.may_have_launched() {
                    anyhow::ensure!(
                        matches!(
                            store.begin_recovery_launch(&crash_session, &successor, &second_key).await,
                            Err(ah_local_db::Error::Conflict(_))
                        ),
                        "{context}: an unfenced predecessor holds the launch"
                    );
                    store
                        .fence_recovery_replacement(&crash_session, &first_key, &format!("fence:{crash_session}:g1"))
                        .await?;
                    checks += 1;
                }
                anyhow::ensure!(matches!(
                    store.begin_recovery_launch(&crash_session, &successor, &second_key).await?,
                    RecoveryLaunch::Granted(_)
                ));
                for _ in 0..2 {
                    let consumption =
                        store.consume_recovery_instruction(&crash_session, &successor, &second_key).await?;
                    channel.send_if_granted(&consumption);
                }
                }
                let attempts = store.list_recovery_attempts(&crash_session).await?;
                assert_one_instruction_per_generation(&attempts, &channel, &[], &context)?;
                let first_attempt = attempt_of(&attempts, &first_key);
                let expected_first = match point {
                    CrashPoint::BeforeSpawn => InstructionDeliveryState::Persisted,
                    CrashPoint::AfterSpawn => InstructionDeliveryState::Cancelled,
                    CrashPoint::BeforeRequestSend => InstructionDeliveryState::Ambiguous,
                    CrashPoint::AfterRequestSentAckLost | CrashPoint::AfterAcceptedRequest => {
                        InstructionDeliveryState::Delivered
                    }
                };
                anyhow::ensure!(
                    first_attempt.instruction_delivery == Some(expected_first),
                    "{context}: the first generation's delivery is recorded as {:?}, expected \
                     {expected_first:?}: {first_attempt:?}",
                    first_attempt.instruction_delivery
                );
                if point == CrashPoint::BeforeRequestSend {
                    anyhow::ensure!(
                        matches!(first_attempt.delivery_evidence, Some(InstructionDeliveryEvidence::Undetermined { .. })),
                        "{context}: the ambiguity is recorded with its evidence"
                    );
                    // Ambiguity is never re-armed for a second consumption.
                    anyhow::ensure!(store
                        .record_instruction_delivery(
                            &crash_session,
                            &successor,
                            &first_key,
                            &InstructionDeliveryEvidence::Undetermined { reason: "still unknown".to_string() },
                        )
                        .await?
                        .instruction_delivery
                        == Some(InstructionDeliveryState::Ambiguous));
                }
                if point == CrashPoint::AfterAcceptedRequest {
                    anyhow::ensure!(
                        first_attempt.provider_response_identity.as_deref()
                            == Some(format!("response:{crash_session}").as_str())
                    );
                    // Positive evidence is never withdrawn.
                    anyhow::ensure!(store
                        .record_instruction_delivery(
                            &crash_session,
                            &successor,
                            &first_key,
                            &InstructionDeliveryEvidence::Undetermined { reason: "late".to_string() },
                        )
                        .await
                        .is_err());
                }
                let second_attempt =
                    attempts.iter().find(|attempt| attempt.effect_idempotency_key == second_key);
                let (expected_second, expected_second_sends) = if first_ambiguous {
                    (None, 0)
                } else {
                    (Some(InstructionDeliveryState::Consumed), 1)
                };
                anyhow::ensure!(
                    second_attempt.and_then(|attempt| attempt.instruction_delivery) == expected_second
                        && second_attempt.is_some() != first_ambiguous
                        && channel.sends_of(&second.identity().instruction_id()) == expected_second_sends,
                    "{context}: the successor's generation sends its own instruction once, and \
                     records nothing after an ambiguous one: {second_attempt:?}"
                );
                let first_sends = channel.sends_of(&crash_instruction(&crash_session, first.recovery_attempt, None).identity().instruction_id());
                let expected_first_sends = usize::from(matches!(
                    point,
                    CrashPoint::AfterRequestSentAckLost | CrashPoint::AfterAcceptedRequest
                ));
                anyhow::ensure!(
                    first_sends == expected_first_sends,
                    "{context}: the first generation was sent {first_sends} times"
                );
                checks += 4;
                log.record(format!("{context}: passed"));
                drop(store);
            }
            // The instruction survives the reopen exactly as persisted: a
            // tampered row (OOM wording over crash evidence) is refused.
            let store = SessionObligationStore::new(db.pool(), &TenantContext::default());
            let tamper_session = unique(&format!("tamper-{backend}"));
            let authority = open_recovering_session(&store, &tamper_session, "supervisor-t").await?;
            let key = unique("tamper-attempt");
            store
                .record_recovery_attempt(
                    &tamper_session,
                    &authority,
                    RecoveryCause::AgentCrash,
                    &key,
                    Some(&crash_instruction(&tamper_session, authority.recovery_attempt, None)),
                )
                .await?;
            let bind = if backend == "postgres" { "$1" } else { "?" };
            sqlx::query(&format!(
                "UPDATE session_recovery_attempts SET instruction_json = \
                 replace(instruction_json, '\"agent_crash\"', '\"confirmed_oom\"') \
                 WHERE effect_idempotency_key = {bind}"
            ))
            .bind(&key)
            .execute(db.pool())
            .await?;
            anyhow::ensure!(
                store.list_recovery_attempts(&tamper_session).await.is_err(),
                "{backend}: a relabelled stored instruction is refused on read"
            );
            checks += 1;
            db.pool().close().await;
        }
        log.record(format!("{checks} checks"));
        let _ = writeln!(std::io::stderr().lock(), "instruction generation idempotency: {checks} checks");
        Ok(())
    }
    .await;
    result.with_context(|| log.hint())
}

/// A replacement-stop confirmation as `ah_session_supervision::replacement_stop`
/// records it after the containment controller confirmed the tree gone.
fn replacement_stop(fence_id: &str, epoch: u64) -> ah_local_db::ReplacementStopConfirmation {
    ah_local_db::ReplacementStopConfirmation {
        fence_id: fence_id.to_string(),
        execution_epoch: epoch,
        runner_pid: 4242,
        runner_start_ticks: 77,
        runner_boot_id: "boot:test".to_string(),
        runner: ah_local_db::ReplacementRunnerRetirement::Signalled,
        execution: ah_local_db::ReplacementExecutionAbsence::ConfirmedGone {
            cgroup: "/sys/fs/cgroup/test/session".to_string(),
            root_pid: 4243,
            root_start_ticks: 78,
            signalled: true,
            proved_by: ah_local_db::ReplacementAbsenceBoundary::SessionCgroup,
        },
    }
}

fn completion_terminal_state(session_id: &str, epoch: u64) -> SessionObligationState {
    terminal_state(session_id, epoch, ObservedExecution::Recovering)
}

/// A completion or cancellation that wins the durable race cancels a recovery
/// or transition attempt before launch; a launched replacement must be
/// fenced, with the fence the terminal record names, before terminal state
/// is published; a stale source completion closes neither a transitioned
/// generation nor a fork child.
#[tokio::test]
async fn test_session_supervision_terminal_race_cancels_recovery_before_launch() -> Result<()> {
    let log = TestLog::new("test_session_supervision_terminal_race_cancels_recovery_before_launch");
    let result: Result<()> = async {
        let mut checks = 0usize;
        for (backend, db) in databases(&log).await? {
            let store = SessionObligationStore::new(db.pool(), &TenantContext::default());

            // 1. Terminal before launch: the planned attempt and its
            //    instruction are cancelled, and nothing launches after.
            let session = unique(&format!("terminal-before-launch-{backend}"));
            let authority = open_recovering_session(&store, &session, "supervisor-r").await?;
            let key = unique("planned-attempt");
            store
                .record_recovery_attempt(&session, &authority, RecoveryCause::AgentCrash, &key,
                    Some(&crash_instruction(&session, authority.recovery_attempt, None)))
                .await?;
            anyhow::ensure!(store.commit_terminal(&completion_terminal_state(&session, authority.execution_epoch), authority.claim_epoch).await?);
            let attempt = store.list_recovery_attempts(&session).await?.remove(0);
            anyhow::ensure!(
                attempt.state == RecoveryAttemptState::Cancelled
                    && attempt.instruction_delivery == Some(InstructionDeliveryState::Cancelled)
                    && attempt.request_disposition.as_deref() == Some("superseded_by_terminal"),
                "{backend}: a winning terminal commit cancels the attempt not yet launched: {attempt:?}"
            );
            anyhow::ensure!(store.begin_recovery_launch(&session, &authority, &key).await.is_err());
            anyhow::ensure!(store.consume_recovery_instruction(&session, &authority, &key).await.is_err());
            checks += 3;

            // 2. A launched replacement: terminal state waits for its fence,
            //    and the fence must be the one the terminal record names.
            for fence_matches in [false, true] {
                let session = unique(&format!("launched-replacement-{backend}"));
                let authority = open_recovering_session(&store, &session, "supervisor-r").await?;
                let key = unique("launched-attempt");
                store
                    .record_recovery_attempt(&session, &authority, RecoveryCause::AgentCrash, &key,
                        Some(&crash_instruction(&session, authority.recovery_attempt, None)))
                    .await?;
                anyhow::ensure!(matches!(store.begin_recovery_launch(&session, &authority, &key).await?, RecoveryLaunch::Granted(_)));
                let terminal = completion_terminal_state(&session, authority.execution_epoch);
                let refused = store.commit_terminal(&terminal, authority.claim_epoch).await;
                anyhow::ensure!(
                    matches!(refused, Err(ah_local_db::Error::Conflict(_))),
                    "{backend}: an unfenced replacement refuses terminal publication: {refused:?}"
                );
                anyhow::ensure!(store.get(&session).await?.context("row")?.desired_progress() == DesiredProgress::Progressing);
                let fence = if fence_matches { format!("publisher-fence:{session}") } else { format!("other-fence:{session}") };
                let fenced = store.fence_recovery_replacement(&session, &key, &fence).await?;
                anyhow::ensure!(
                    fenced.state == RecoveryAttemptState::Requesting
                        && fenced.instruction_delivery == Some(InstructionDeliveryState::Cancelled)
                        && fenced.replacement_fence_id.as_deref() == Some(fence.as_str()),
                    "{backend}: the fence keeps the launched state and voids the unsent instruction: {fenced:?}"
                );
                anyhow::ensure!(matches!(
                    store.consume_recovery_instruction(&session, &authority, &key).await?,
                    InstructionConsumption::NotGranted { delivery: InstructionDeliveryState::Cancelled }
                ));
                anyhow::ensure!(store.fence_recovery_replacement(&session, &key, "a-third-fence").await.is_err());
                let outcome = store.commit_terminal(&terminal, authority.claim_epoch).await;
                if fence_matches {
                    // M4: the fence the terminal record names is not enough;
                    // the replacement must be recorded stopped physically.
                    anyhow::ensure!(
                        matches!(outcome, Err(ah_local_db::Error::Conflict(_))),
                        "{backend}: a fenced replacement not recorded stopped refuses terminal publication: {outcome:?}"
                    );
                    anyhow::ensure!(store.get(&session).await?.context("row")?.desired_progress() == DesiredProgress::Progressing);
                    let confirmation = replacement_stop(&fence, authority.execution_epoch);
                    let other_fence = ah_local_db::ReplacementStopConfirmation { fence_id: "a-third-fence".to_string(), ..confirmation.clone() };
                    let other_epoch = ah_local_db::ReplacementStopConfirmation { execution_epoch: authority.execution_epoch + 1, ..confirmation.clone() };
                    for wrong in [&other_fence, &other_epoch] {
                        let refused = store.record_replacement_stop(&session, &key, wrong).await;
                        anyhow::ensure!(
                            matches!(refused, Err(ah_local_db::Error::Conflict(_))),
                            "{backend}: a stop of another fence or epoch is refused: {refused:?}"
                        );
                    }
                    let stopped = store.record_replacement_stop(&session, &key, &confirmation).await?;
                    anyhow::ensure!(
                        stopped.replacement_stop.as_ref() == Some(&confirmation) && stopped.replacement_stopped_at.is_some(),
                        "{backend}: the stop is recorded on the attempt: {stopped:?}"
                    );
                    anyhow::ensure!(store.record_replacement_stop(&session, &key, &confirmation).await? == stopped, "{backend}: a replay returns the record");
                    let different = ah_local_db::ReplacementStopConfirmation { runner_pid: confirmation.runner_pid + 1, ..confirmation.clone() };
                    anyhow::ensure!(
                        matches!(store.record_replacement_stop(&session, &key, &different).await, Err(ah_local_db::Error::Conflict(_))),
                        "{backend}: a different confirmation is refused"
                    );
                    let outcome = store.commit_terminal(&terminal, authority.claim_epoch).await;
                    anyhow::ensure!(matches!(outcome, Ok(true)), "{backend}: fenced and stopped replacement then terminal: {outcome:?}");
                    checks += 5;
                } else {
                    anyhow::ensure!(
                        matches!(outcome, Err(ah_local_db::Error::Conflict(_))),
                        "{backend}: a fence the terminal record does not name is refused: {outcome:?}"
                    );
                }
                checks += 5;
            }

            // 3. A stale completion of a superseded recovery generation.
            let session = unique(&format!("stale-generation-{backend}"));
            let authority = open_recovering_session(&store, &session, "supervisor-r").await?;
            let stale = completion_terminal_state(&session, authority.execution_epoch - 1);
            anyhow::ensure!(!store.commit_terminal(&stale, authority.claim_epoch).await?, "{backend}: stale generation proof");
            checks += 1;

            // 4. The capability revision and identity are judged again at the
            //    store, whatever the acceptance claims.
            {
                let session = unique(&format!("rejudge-{backend}"));
                store.admit_start(&admission(&session, nonterminal_state(&session, 0, DesiredProgress::Progressing, ObservedExecution::Absent))).await?;
                let refuse = |state: SessionObligationState| {
                    let store = store.clone();
                    async move { store.commit_terminal(&state, 0).await }
                };
                // A native final result: the recorded (Cloud Codex) entry
                // does not accept it, although the acceptance says it does.
                let native = CompletionProof::NativeFinalResult {
                    proof_id: unique("native-proof"),
                    native_identity: format!("native:{session}"),
                    execution_epoch: 0,
                };
                let mut state = nonterminal_state(&session, 0, DesiredProgress::Progressing, ObservedExecution::Absent);
                state.transition_desired_progress(DesiredProgress::Terminal, Some(TerminalTransitionEvidence::Completion {
                    acceptance: completion_acceptance_with_proof(&session, 0, native),
                }))?;
                anyhow::ensure!(matches!(refuse(state).await, Err(ah_local_db::Error::Conflict(_))), "{backend}: unaccepted kind");
                // A proof naming another session's identity.
                let foreign = CompletionProof::ProviderTerminalJob {
                    proof_id: unique("foreign-proof"),
                    job_identity: provider_job("another-session"),
                    execution_epoch: 0,
                };
                let mut state = nonterminal_state(&session, 0, DesiredProgress::Progressing, ObservedExecution::Absent);
                state.transition_desired_progress(DesiredProgress::Terminal, Some(TerminalTransitionEvidence::Completion {
                    acceptance: completion_acceptance_with_proof(&session, 0, foreign),
                }))?;
                anyhow::ensure!(matches!(refuse(state).await, Err(ah_local_db::Error::Conflict(_))), "{backend}: foreign identity");
                // An acceptance naming a revision the obligation did not record.
                let mut acceptance = completion_acceptance(&session, 0);
                acceptance.capability_revision = "recovery-r1".to_string();
                acceptance.accepted_capability_revision = "recovery-r1".to_string();
                let mut state = nonterminal_state(&session, 0, DesiredProgress::Progressing, ObservedExecution::Absent);
                state.transition_desired_progress(DesiredProgress::Terminal, Some(TerminalTransitionEvidence::Completion { acceptance }))?;
                anyhow::ensure!(matches!(refuse(state).await, Err(ah_local_db::Error::Conflict(_))), "{backend}: other revision");
                anyhow::ensure!(store.get(&session).await?.context("row")?.desired_progress() == DesiredProgress::Progressing);
                // The accepted provider job proof of the recorded identity
                // commits.
                anyhow::ensure!(store.commit_terminal(&terminal_state(&session, 0, ObservedExecution::Absent), 0).await?);
                checks += 5;

                // SS-16 (operator decision 2026-11-23): an ACP session has no
                // self-completion path. An obligation that recorded the Claude
                // ACP revision refuses a protocol terminal proof naming its own
                // ACP session, although the acceptance claims the revision
                // accepts it; an authorized cancellation still closes it.
                let acp_session = unique(&format!("rejudge-acp-{backend}"));
                let acp_revision = ah_recovery_capability::registry()
                    .classification(AgentSoftware::Claude, ah_recovery_capability::Backend::AcpAdapter)
                    .context("the registry classifies the Claude ACP adapter")?
                    .revision_id();
                let mut acp_admission = admission(&acp_session, nonterminal_state(&acp_session, 0, DesiredProgress::Progressing, ObservedExecution::Absent));
                acp_admission.agent_software = AgentSoftware::Claude;
                acp_admission.integration_kind = "acp".to_string();
                acp_admission.capability_revision = acp_revision.clone();
                acp_admission.native_identities.acp_session_id = Some(format!("acp:{acp_session}"));
                store.admit_start(&acp_admission).await?;
                let mut acceptance = completion_acceptance_with_proof(&acp_session, 0, CompletionProof::ProtocolTerminal {
                    proof_id: unique("acp-proof"),
                    session_identity: format!("acp:{acp_session}"),
                    execution_epoch: 0,
                });
                acceptance.capability_revision = acp_revision.clone();
                acceptance.accepted_capability_revision = acp_revision;
                let mut state = nonterminal_state(&acp_session, 0, DesiredProgress::Progressing, ObservedExecution::Absent);
                state.transition_desired_progress(DesiredProgress::Terminal, Some(TerminalTransitionEvidence::Completion { acceptance }))?;
                let refused = refuse(state).await;
                anyhow::ensure!(
                    matches!(&refused, Err(ah_local_db::Error::Conflict(_))),
                    "{backend}: an ACP protocol terminal proof is refused at the store: {refused:?}"
                );
                anyhow::ensure!(store.get(&acp_session).await?.context("row")?.desired_progress() == DesiredProgress::Progressing);
                anyhow::ensure!(store.commit_terminal(&authorized_terminal_state(&acp_session, 0, ObservedExecution::Absent, TerminalActionKind::Cancel), 0).await?);
                checks += 2;
            }

            // 5. Transitions: a terminal commit cancels an in-place operation
            //    that has not fenced its source, and is refused while one has.
            let (parent, source) = start_continuation_parent(&store, backend, "race-transition").await?;
            let root = unique("race-transition-root");
            let admission_request = same_executor_profile_transition_admission(&root, &source, profile(ExecutorSelector::Current))?;
            store.admit_continuation(&admission_request).await?;
            anyhow::ensure!(store.commit_terminal(&terminal_state(&parent, source.execution_epoch, ObservedExecution::Live), source.claim_epoch).await?);
            let operation_id = admission_request.operation.operation_id().to_string();
            let cancelled = store.get_continuation(&operation_id).await?.context("operation")?;
            anyhow::ensure!(
                cancelled.operation.state() == ContinuationOperationState::Cancelled,
                "{backend}: the unfenced transition is cancelled: {:?}",
                cancelled.operation.state()
            );
            anyhow::ensure!(store.admit_continuation(&admission_request).await?.replayed, "{backend}: replay returns the cancelled operation");
            checks += 2;

            let (fenced_parent, fenced_source) = start_continuation_parent(&store, backend, "race-fenced").await?;
            let fenced_root = unique("race-fenced-root");
            let mut fenced_request = same_executor_profile_transition_admission(&fenced_root, &fenced_source, profile(ExecutorSelector::Current))?;
            let mut evidence = fenced_request.operation.evidence().clone();
            fenced_request.operation.transition_to(ContinuationOperationState::Checkpointing, evidence.clone())?;
            evidence.checkpoint = Some(AhrContinuationCheckpoint {
                checkpoint_id: format!("ahr:sha256:{}", fenced_request.operation.operation_id()),
                content_digest: digest('6'),
                source_session_id: fenced_parent.clone(),
                recording_id: format!("recording:{fenced_parent}"),
                acknowledged_event_sequence: 17,
                session_moment_id: format!("moment:{fenced_parent}:17"),
                filesystem_content_id: "fs:sha256:transition-cut".to_string(),
                source_profile_generation: fenced_source.profile_generation,
                source_native_identity: Some(format!("native:{fenced_parent}")),
                source_executor_id: fenced_source.executor_id.clone().context("executor")?,
                source_execution_epoch: fenced_source.execution_epoch,
                launch_capsule_revision: fenced_source.launch_capsule.as_ref().context("capsule")?.revision.clone(),
                coverage_manifest_digest: digest('7'),
                operation_id: fenced_request.operation.operation_id().to_string(),
                initiator: initiator(&fenced_parent),
            });
            fenced_request.operation.transition_to(ContinuationOperationState::SourceFencing, evidence.clone())?;
            evidence.source_epoch_fenced = true;
            fenced_request.operation.transition_to(ContinuationOperationState::TargetPreparing, evidence)?;
            store.admit_continuation(&fenced_request).await?;
            let refused = store
                .commit_terminal(&terminal_state(&fenced_parent, fenced_source.execution_epoch, ObservedExecution::Live), fenced_source.claim_epoch)
                .await;
            anyhow::ensure!(
                matches!(refused, Err(ah_local_db::Error::Conflict(_))),
                "{backend}: a completion of a fenced source generation is stale: {refused:?}"
            );
            anyhow::ensure!(store.get(&fenced_parent).await?.context("row")?.desired_progress() == DesiredProgress::Progressing);
            checks += 2;

            // 6. A fork child is not closed by its source's proof.
            let (fork_parent, _) = start_continuation_parent(&store, backend, "race-fork").await?;
            let fork_root = unique("race-fork-root");
            let (fork_effects, fork_operation) = fork_operation_with_provenance(&fork_root, &fork_parent, ExecutorSelector::Current, "executor-a")?;
            let child = exact_fork_child(&fork_effects, &fork_operation);
            let child_revision = child.capability_revision.clone();
            store.admit_continuation(&fork_admission(&fork_root, &fork_effects, fork_operation, child, "executor-a")?).await?;
            let child_id = fork_effects.child_session_id.clone();
            let child_proof = |identity: String| {
                let mut acceptance = completion_acceptance_with_proof(&child_id, 0, CompletionProof::ProviderTerminalJob {
                    proof_id: unique("child-proof"),
                    job_identity: identity,
                    execution_epoch: 0,
                });
                acceptance.capability_revision = child_revision.clone();
                acceptance.accepted_capability_revision = child_revision.clone();
                let mut state = nonterminal_state(&child_id, 0, DesiredProgress::Progressing, ObservedExecution::Absent);
                state.transition_desired_progress(DesiredProgress::Terminal, Some(TerminalTransitionEvidence::Completion { acceptance })).expect("terminal");
                state
            };
            let source_proof = store.commit_terminal(&child_proof(provider_job(&fork_parent)), 0).await;
            anyhow::ensure!(
                matches!(&source_proof, Err(ah_local_db::Error::Conflict(message)) if message.contains("names no identity")),
                "{backend}: the source's proof does not close the fork child: {source_proof:?}"
            );
            anyhow::ensure!(store.get(&child_id).await?.context("child")?.desired_progress() == DesiredProgress::Progressing);
            anyhow::ensure!(store.commit_terminal(&authorized_terminal_state(&child_id, 0, ObservedExecution::Absent, TerminalActionKind::Cancel), 0).await?);
            checks += 3;
        }
        log.record(format!("{checks} checks"));
        let _ = writeln!(std::io::stderr().lock(), "terminal race: {checks} checks");
        Ok(())
    }
    .await;
    result.with_context(|| log.hint())
}

fn agent_initiator(session_id: &str) -> Initiator {
    Initiator {
        kind: InitiatorKind::Agent,
        principal_id: format!("agent:{session_id}"),
        session_id: Some(session_id.to_string()),
        granted_scope: "session.continue".to_string(),
        request_channel: "ah agent command".to_string(),
        causation_event_id: format!("event:{session_id}:continue"),
    }
}

fn granted_authority(source: &ah_local_db::SessionObligation) -> ProfileAuthority {
    let capsule = source.launch_capsule.as_ref().expect("capsule");
    ProfileAuthority {
        sandbox_policy_digest: capsule.sandbox_policy_digest.clone(),
        approval_policy_digest: capsule.approval_policy_digest.clone(),
        tool_policy_digest: capsule.tool_policy_digest.clone(),
        network_policy_digest: capsule.network_policy_digest.clone(),
        filesystem_policy_digest: capsule.filesystem_policy_digest.clone(),
        secret_policy_digest: capsule.secret_policy_digest.clone(),
        resource_policy_digest: capsule.resource_policy_digest.clone(),
        provider_account_reference: capsule.provider_account_reference.clone(),
    }
}

/// The initiator-independent trace of a session after an operation: what
/// the obligation, the operation and its intents became, without the
/// session- and key-derived identifiers.
#[derive(Debug, PartialEq, Eq)]
struct Trace {
    desired: DesiredProgress,
    observed: ObservedExecution,
    execution_epoch: u64,
    profile_generation: u64,
    obligation_revision: u64,
    claim_epoch: u64,
    operation_kind: ContinuationOperationKind,
    operation_state: ContinuationOperationState,
    operation_revision: u64,
    operation_attempt: u64,
    target_profile_generation: u64,
    resolved_executor: Option<String>,
    has_target_assignment: bool,
    target_resource_intents: usize,
    source_epoch_fenced: bool,
    approval_recorded: bool,
}

async fn trace(
    store: &SessionObligationStore,
    session_id: &str,
    operation_id: &str,
) -> Result<Trace> {
    let obligation = store.get(session_id).await?.context("obligation")?;
    let stored = store.get_continuation(operation_id).await?.context("operation")?;
    let evidence = stored.operation.evidence();
    Ok(Trace {
        desired: obligation.desired_progress(),
        observed: obligation.observed_execution(),
        execution_epoch: obligation.execution_epoch,
        profile_generation: obligation.profile_generation,
        obligation_revision: obligation.revision,
        claim_epoch: obligation.claim_epoch,
        operation_kind: stored.operation.kind(),
        operation_state: stored.operation.state(),
        operation_revision: stored.revision,
        operation_attempt: stored.attempt,
        target_profile_generation: stored.target_profile_generation,
        resolved_executor: evidence.resolved_target_executor_id.clone(),
        has_target_assignment: evidence.target_assignment_intent_id.is_some(),
        target_resource_intents: evidence.target_resource_intent_ids.len(),
        source_epoch_fenced: evidence.source_epoch_fenced,
        approval_recorded: stored.approval.is_some(),
    })
}

/// Once admitted, otherwise identical developer- and agent-originated
/// operations produce the same state and obligation trace; an agent
/// capability cannot expand target authority, and parks for approval when
/// policy requires it.
#[tokio::test]
async fn test_session_supervision_initiator_authorization_equivalence() -> Result<()> {
    let log = TestLog::new("test_session_supervision_initiator_authorization_equivalence");
    let result: Result<()> = async {
        let mut checks = 0usize;
        for (backend, db) in databases(&log).await? {
            let store = SessionObligationStore::new(db.pool(), &TenantContext::default());
            for park in [false, true] {
                let policy = ContinuationApprovalPolicy {
                    policy_digest: digest('9'),
                    approval_required: if park {
                        vec![
                            ApprovalRule {
                                initiator_kind: InitiatorKind::Agent,
                                operation_kind: ContinuationOperationKind::ProfileTransition,
                            },
                            ApprovalRule {
                                initiator_kind: InitiatorKind::Developer,
                                operation_kind: ContinuationOperationKind::ProfileTransition,
                            },
                        ]
                    } else {
                        Vec::new()
                    },
                };
                let mut traces = Vec::new();
                for kind in [InitiatorKind::Developer, InitiatorKind::Agent] {
                    let (session, source) =
                        start_continuation_parent(&store, backend, &format!("initiator-{kind:?}"))
                            .await?;
                    let root = unique("initiator-root");
                    let mut request = same_executor_profile_transition_admission(
                        &root,
                        &source,
                        profile(ExecutorSelector::Current),
                    )?;
                    let (initiator, authority) = match kind {
                        InitiatorKind::Agent => (
                            agent_initiator(&session),
                            RequestAuthority::AgentCapability {
                                capability: Box::new(AgentRequestCapability {
                                    capability_id: format!(
                                        "capability:{session}:{}",
                                        source.execution_epoch
                                    ),
                                    session_id: session.clone(),
                                    execution_epoch: source.execution_epoch,
                                    granted: granted_authority(&source),
                                    executor_trust_domain: "trust:workstation".to_string(),
                                }),
                            },
                        ),
                        _ => (
                            initiator(&session),
                            RequestAuthority::SessionControlGrant {
                                grant_id: format!("grant:{session}"),
                            },
                        ),
                    };
                    let decision = authorize_continuation(
                        format!("decision:{session}"),
                        ContinuationAuthorizationRequest {
                            initiator: &initiator,
                            authority: &authority,
                            operation_kind: ContinuationOperationKind::ProfileTransition,
                            source_session_id: &session,
                            source_execution_epoch: source.execution_epoch,
                            target_profile: request.operation.target_profile(),
                            target_executor_trust_domain: None,
                            policy: &policy,
                        },
                    );
                    let expected = if park {
                        AuthorizationOutcome::ApprovalRequired
                    } else {
                        AuthorizationOutcome::Admitted
                    };
                    anyhow::ensure!(
                        decision.outcome == expected,
                        "{backend} {kind:?}: {decision:?}"
                    );
                    // Rebuild the identical operation with this initiator in
                    // the state the decision admits it to.
                    let evidence = request.operation.evidence().clone();
                    let mut operation = SessionContinuationOperation::new(
                        request.operation.operation_id(),
                        &session,
                        source.execution_epoch,
                        ContinuationOperationKind::ProfileTransition,
                        initiator,
                        request.operation.target_profile().clone(),
                    )?;
                    let state = decision.admitted_state().context("admitted")?;
                    operation.transition_to(
                        state,
                        if park {
                            Default::default()
                        } else {
                            evidence.clone()
                        },
                    )?;
                    if park {
                        // The owner approves; the operation proceeds as before.
                        operation.transition_to(ContinuationOperationState::Preflight, evidence)?;
                        request.approval = Some(ContinuationApproval {
                            approval_id: format!("approval:{session}"),
                            decision: "approved".to_string(),
                            policy_digest: policy.policy_digest.clone(),
                            decided_by_principal_id: "developer:owner".to_string(),
                            decided_at: "2026-11-22T00:00:00Z".to_string(),
                        });
                    }
                    request.operation = operation;
                    let operation_id = request.operation.operation_id().to_string();
                    store.admit_continuation(&request).await?;
                    let admitted = trace(&store, &session, &operation_id).await?;
                    anyhow::ensure!(store.admit_continuation(&request).await?.replayed);
                    anyhow::ensure!(
                        store
                            .commit_terminal(
                                &terminal_state(
                                    &session,
                                    source.execution_epoch,
                                    ObservedExecution::Live
                                ),
                                source.claim_epoch
                            )
                            .await?
                    );
                    let closed = trace(&store, &session, &operation_id).await?;
                    traces.push((admitted, closed));
                }
                anyhow::ensure!(
                    traces[0] == traces[1],
                    "{backend} park={park}: developer and agent traces differ:\n{:?}\n{:?}",
                    traces[0],
                    traces[1]
                );
                checks += 4;
            }

            // The agent capability cannot expand authority, in any dimension,
            // nor act for another session or epoch.
            let (session, source) =
                start_continuation_parent(&store, backend, "initiator-bounds").await?;
            let capability = AgentRequestCapability {
                capability_id: format!("capability:{session}"),
                session_id: session.clone(),
                execution_epoch: source.execution_epoch,
                granted: granted_authority(&source),
                executor_trust_domain: "trust:workstation".to_string(),
            };
            let agent = agent_initiator(&session);
            let policy = ContinuationApprovalPolicy {
                policy_digest: digest('9'),
                approval_required: Vec::new(),
            };
            let decide = |target: &TargetExecutionProfile,
                          capability: &AgentRequestCapability,
                          initiator: &Initiator,
                          trust: Option<&str>| {
                authorize_continuation(
                    "decision",
                    ContinuationAuthorizationRequest {
                        initiator,
                        authority: &RequestAuthority::AgentCapability {
                            capability: Box::new(capability.clone()),
                        },
                        operation_kind: ContinuationOperationKind::ProfileTransition,
                        source_session_id: &session,
                        source_execution_epoch: source.execution_epoch,
                        target_profile: target,
                        target_executor_trust_domain: trust,
                        policy: &policy,
                    },
                )
                .outcome
            };
            let base = profile(ExecutorSelector::Current);
            let mut expansions: Vec<(AuthorityDimension, TargetExecutionProfile)> = Vec::new();
            for dimension in [
                AuthorityDimension::Sandbox,
                AuthorityDimension::Approval,
                AuthorityDimension::Tools,
                AuthorityDimension::Network,
                AuthorityDimension::Filesystem,
                AuthorityDimension::Secrets,
                AuthorityDimension::Resources,
                AuthorityDimension::ProviderAccount,
            ] {
                let mut target = base.clone();
                match dimension {
                    AuthorityDimension::Sandbox => target.sandbox_policy_digest = digest('0'),
                    AuthorityDimension::Approval => target.approval_policy_digest = digest('0'),
                    AuthorityDimension::Tools => target.tool_policy_digest = digest('0'),
                    AuthorityDimension::Network => target.network_policy_digest = digest('0'),
                    AuthorityDimension::Filesystem => target.filesystem_policy_digest = digest('0'),
                    AuthorityDimension::Secrets => target.secret_policy_digest = digest('0'),
                    AuthorityDimension::Resources => target.resource_policy_digest = digest('0'),
                    _ => {
                        target.provider_account_reference =
                            Some("credential-ref:another-account".to_string())
                    }
                }
                expansions.push((dimension, target));
            }
            for (dimension, target) in &expansions {
                anyhow::ensure!(
                    decide(target, &capability, &agent, None)
                        == AuthorizationOutcome::Rejected {
                            refusal: AuthorizationRefusal::AuthorityExpansion {
                                dimensions: vec![*dimension]
                            }
                        },
                    "{backend}: {dimension:?} expansion"
                );
                checks += 1;
            }
            anyhow::ensure!(
                decide(&base, &capability, &agent, Some("trust:cloud"))
                    == AuthorizationOutcome::Rejected {
                        refusal: AuthorizationRefusal::AuthorityExpansion {
                            dimensions: vec![AuthorityDimension::ExecutorTrustDomain]
                        }
                    }
            );
            anyhow::ensure!(
                decide(&base, &capability, &agent, Some("trust:workstation"))
                    == AuthorizationOutcome::Admitted
            );
            let mut stale = capability.clone();
            stale.execution_epoch += 1;
            anyhow::ensure!(matches!(
                decide(&base, &stale, &agent, None),
                AuthorizationOutcome::Rejected {
                    refusal: AuthorizationRefusal::CapabilityEpochStale { .. }
                }
            ));
            let mut foreign = capability.clone();
            foreign.session_id = "another-session".to_string();
            anyhow::ensure!(
                decide(&base, &foreign, &agent, None)
                    == AuthorizationOutcome::Rejected {
                        refusal: AuthorizationRefusal::SessionMismatch
                    }
            );
            anyhow::ensure!(
                decide(
                    &base,
                    &capability,
                    &agent_initiator("another-session"),
                    None
                ) == AuthorizationOutcome::Rejected {
                    refusal: AuthorizationRefusal::SessionMismatch
                }
            );
            // Possession of the session id is not authority.
            let grant_only = authorize_continuation(
                "decision",
                ContinuationAuthorizationRequest {
                    initiator: &agent,
                    authority: &RequestAuthority::SessionControlGrant {
                        grant_id: "grant".to_string(),
                    },
                    operation_kind: ContinuationOperationKind::ProfileTransition,
                    source_session_id: &session,
                    source_execution_epoch: source.execution_epoch,
                    target_profile: &base,
                    target_executor_trust_domain: None,
                    policy: &policy,
                },
            );
            anyhow::ensure!(
                grant_only.outcome
                    == AuthorizationOutcome::Rejected {
                        refusal: AuthorizationRefusal::AuthorityKindMismatch
                    }
            );
            checks += 6;

            // The store refuses an agent-originated expansion or a request
            // for another session even when no decision was consulted.
            for (label, target, request_initiator) in [
                ("sandbox expansion", expansions[0].1.clone(), agent.clone()),
                ("provider account", expansions[7].1.clone(), agent.clone()),
                (
                    "another session",
                    base.clone(),
                    agent_initiator("another-session"),
                ),
            ] {
                let root = unique("bypass-root");
                let mut request =
                    same_executor_profile_transition_admission(&root, &source, target.clone())?;
                let evidence = request.operation.evidence().clone();
                let mut operation = SessionContinuationOperation::new(
                    request.operation.operation_id(),
                    &session,
                    source.execution_epoch,
                    ContinuationOperationKind::ProfileTransition,
                    request_initiator,
                    target,
                )?;
                operation.transition_to(ContinuationOperationState::Preflight, evidence)?;
                request.operation = operation;
                let refused = store.admit_continuation(&request).await;
                anyhow::ensure!(
                    matches!(refused, Err(ah_local_db::Error::Conflict(_))),
                    "{backend}: the store refuses an agent's {label}: {refused:?}"
                );
                checks += 1;
            }
        }
        log.record(format!("{checks} checks"));
        let _ = writeln!(
            std::io::stderr().lock(),
            "initiator authorization equivalence: {checks} checks"
        );
        Ok(())
    }
    .await;
    result.with_context(|| log.hint())
}
