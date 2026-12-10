// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! When and how the executor acts on a session's completion criteria
//! (`specs/Task-Completion-Criteria.md`). What an evaluation is, and the texts
//! it produces, are `crate::completion_criteria`'s.
//!
//! Two triggers reach here (TCC-AREQ3):
//!
//! - **A turn end** reported by the session's recorder
//!   ([`TaskExecutor::completion_turn_end_hook`], called by the recorder
//!   connection handler once the `turn_ended` park is stored). The agent is
//!   still running: a met verdict fences it and completes the session, a
//!   not-met one is sent to it through its notification queue.
//! - **An exit with status 0** settled by the completion sweep
//!   ([`TaskExecutor::settle_exit_by_criteria`]), before SS-15's wait is
//!   published. A met verdict completes the session; a not-met one is sent to
//!   the queue, the session waits, and a follow-up turn continues it while
//!   attempts remain.
//!
//! Evaluations of one session are serialized by a per-session lock, and each
//! re-reads the session before it acts, so a stop, a cancellation or an
//! earlier completion that won the race is never overwritten.
//!
//! A met verdict of a supervised session is committed as the authorized
//! terminal action `complete` through `SessionObligationStore::commit_terminal`
//! (TCC-AREQ6, Agent Session Supervision §8, SS-14), after the execution is
//! fenced; a refused or lost commit leaves the session in SS-15's wait.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use ah_domain_types::session_supervision::ZERO_EXIT_WITHOUT_PROOF_WAIT_REQUEST;
use ah_domain_types::{
    AuthorizedTerminalAcceptance, DesiredProgress, Initiator, InitiatorKind, ObservedExecution,
    SessionObligationState, TerminalAction, TerminalActionKind, TerminalTransitionEvidence,
};
use ah_rest_api_contract::{
    CompletionCriteria, ExhaustedOutcome, Session, SessionDeliverer, SessionEvent, SessionLogLevel,
    SessionStatus,
};
use async_trait::async_trait;
use sha2::{Digest, Sha256};
use tracing::{info, warn};

use super::{TaskExecutor, tenant_context_for_launch};
use crate::completion_criteria::{
    self, CheckRecord, EvaluationInput, NOT_MET_WAIT_REQUEST, Trigger,
    VALIDATOR_ERROR_WAIT_REQUEST, Verdict,
};
use crate::dependencies::TaskController;
use crate::models::SessionStore;

/// The executor's completion-criteria state that outlives one evaluation.
#[derive(Default)]
pub(crate) struct CompletionGate {
    /// One lock per session, so evaluations of a session never overlap
    /// (TCC-AREQ3).
    locks: std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Sessions being completed, or completed, by a met verdict at a turn
    /// end. The recorder of such a session reports a status for the stop
    /// that fenced it; that status is not published, because the session's
    /// outcome is the completion (TCC-AREQ6 step 1).
    completing: std::sync::Mutex<HashSet<String>>,
}

impl CompletionGate {
    fn lock_for(&self, session_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.locks.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(locks.entry(session_id.to_string()).or_default())
    }

    fn set_completing(&self, session_id: &str, completing: bool) {
        let mut set = self.completing.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if completing {
            set.insert(session_id.to_string());
        } else {
            set.remove(session_id);
        }
    }

    /// Whether a status the recorder of `session_id` reports must not be
    /// published (see [`Self::completing`]).
    pub(crate) fn suppresses_recorder_status(&self, session_id: &str) -> bool {
        self.completing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(session_id)
    }
}

/// How a not-met exit is continued (TCC-AREQ7): by delivering a follow-up
/// turn to the dormant session. A seam so the executor's tests can observe
/// what is asked without relaunching a real agent; production uses
/// [`DeliverContinuation`].
#[async_trait]
pub(crate) trait CompletionContinuation: Send + Sync {
    async fn continue_session(&self, session_id: &str, message: &str) -> anyhow::Result<()>;
}

/// The production continuation: a system message delivered through the
/// unified delivery entry point, which resumes the dormant session the way a
/// rate-limit wake-up does.
struct DeliverContinuation {
    session_store: Arc<dyn SessionStore>,
    controller: Arc<dyn TaskController>,
}

#[async_trait]
impl CompletionContinuation for DeliverContinuation {
    async fn continue_session(&self, session_id: &str, message: &str) -> anyhow::Result<()> {
        crate::session_delivery::deliver_to_session(
            Arc::clone(&self.session_store),
            Some(Arc::clone(&self.controller)),
            None,
            session_id,
            SessionStatus::Interrupted,
            message,
            SessionDeliverer::System,
        )
        .await
        .map(|_| ())
        .map_err(|error| anyhow::anyhow!("{error}"))
    }
}

/// The result of committing a met verdict to the obligation.
enum CompletionCommit {
    /// The session has no open managed obligation: nothing to commit.
    Unsupervised,
    /// The obligation is terminal under the action `complete`.
    Committed,
    /// The commit was refused or lost its race (SS-14).
    Refused(String),
}

/// A callback the recorder connection handler runs for each stored turn end.
pub(crate) type TurnEndHook = Arc<dyn Fn(String) + Send + Sync>;

fn now_ms() -> u64 {
    u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or_default()
}

impl TaskExecutor {
    /// Use `continuation` instead of the production delivery (tests).
    #[cfg(test)]
    pub(crate) fn with_completion_continuation(
        mut self,
        continuation: Arc<dyn CompletionContinuation>,
    ) -> Self {
        self.completion_continuation = Some(continuation);
        self
    }

    /// Give the executor the notification store whose queues the sessions'
    /// `ah agent notifications` reads, so a not-met verdict reaches the agent
    /// (TCC-AREQ7). Without one the verdict is still recorded and the session
    /// still continued, and a warning says the agent was not told.
    pub fn with_notification_store(
        mut self,
        store: ah_notification_routing::NotificationStore,
    ) -> Self {
        self.notification_store = Some(store);
        self
    }

    /// The hook the recorder connection handler calls for each stored turn
    /// end: evaluate the session's criteria in the background (TCC-AREQ3).
    pub(crate) fn completion_turn_end_hook(&self) -> TurnEndHook {
        let executor = self.clone_for_background_task();
        Arc::new(move |session_id: String| {
            let executor = Arc::clone(&executor);
            tokio::spawn(async move {
                executor.evaluate_at_turn_end(&session_id).await;
            });
        })
    }

    /// Run one evaluation of `session`'s criteria and record it in the
    /// session's events (TCC-AREQ5). A session with no workspace to evaluate
    /// is a validator error.
    async fn run_completion_evaluation(
        &self,
        session: &Session,
        criteria: &CompletionCriteria,
        trigger: Trigger,
    ) -> CheckRecord {
        let events = self.session_store.get_session_events(&session.id).await.unwrap_or_else(|error| {
            warn!(session_id = %session.id, %error, "could not read the session's events for its completion check");
            Vec::new()
        });
        let history = completion_criteria::history(&events);
        let task_id = self.session_task_id(session).await.ok().flatten();
        let record = match completion_criteria::session_workspace(session) {
            Some(workspace) => {
                completion_criteria::evaluate(EvaluationInput {
                    criteria,
                    session_id: &session.id,
                    task_id: task_id.as_deref(),
                    workspace: &workspace,
                    writable_paths: session
                        .sandbox
                        .as_ref()
                        .map(|sandbox| sandbox.rw_paths.as_slice())
                        .unwrap_or_default(),
                    agent: completion_criteria::agent_label(&session.agent),
                    trigger,
                    history,
                    transcript: &events,
                })
                .await
            }
            None => CheckRecord {
                check_id: format!(
                    "completion-check:{}:{}",
                    session.id,
                    history.evaluations + 1
                ),
                trigger,
                turn: history.evaluations + 1,
                attempt: None,
                max_attempts: criteria.effective_max_attempts(),
                verdict: Verdict::ValidatorError,
                exit_code: None,
                missing_paths: Vec::new(),
                duration_ms: 0,
                report: "the session has no workspace to evaluate".to_string(),
            },
        };
        info!(
            session_id = %session.id,
            trigger = trigger.as_str(),
            turn = record.turn,
            verdict = ?record.verdict,
            "evaluated the session's completion criteria"
        );
        self.record_session_events(&session.id, vec![record.to_event(now_ms())]).await;
        if record.verdict == Verdict::ValidatorError {
            self.record_session_events(
                &session.id,
                vec![SessionEvent::log(
                    SessionLogLevel::Error,
                    format!("completion check could not run: {}", record.report),
                    None,
                    now_ms(),
                )],
            )
            .await;
        }
        record
    }

    async fn record_session_events(&self, session_id: &str, events: Vec<SessionEvent>) {
        for event in events {
            if let Err(error) = self.session_store.add_session_event(session_id, event).await {
                warn!(%session_id, %error, "could not record a completion-criteria event");
            }
        }
    }

    /// Publish a settled status: the `events` first (a wait), then the row
    /// and the status event, as the completion sweep publishes one. Nothing
    /// is published over a status that became terminal meanwhile; returns
    /// whether it was published.
    async fn publish_settled_status(
        &self,
        session_id: &str,
        status: SessionStatus,
        events: Vec<SessionEvent>,
    ) -> bool {
        self.publish_settled_status_over(session_id, status, events, false).await
    }

    /// [`Self::publish_settled_status`], which may also replace the
    /// session's own completion wait when `over_wait` is set.
    async fn publish_settled_status_over(
        &self,
        session_id: &str,
        status: SessionStatus,
        events: Vec<SessionEvent>,
        over_wait: bool,
    ) -> bool {
        let mut session = match self.session_store.get_session(session_id).await {
            Ok(Some(session)) => session,
            Ok(None) => return false,
            Err(error) => {
                warn!(%session_id, %error, "could not read the session to settle it");
                return false;
            }
        };
        // Nothing is published over a terminal status, except the session's
        // own completion wait (`interrupted`) when `over_wait` says the
        // criteria now settle it otherwise (TCC-AREQ8).
        let replaces_wait = over_wait && session.session.status == SessionStatus::Interrupted;
        if session.session.status.is_terminal() && !replaces_wait {
            return false;
        }
        self.record_session_events(session_id, events).await;
        session.session.status = status.clone();
        session.session.ended_at = Some(chrono::Utc::now());
        if let Err(error) = self.session_store.update_session(session_id, &session).await {
            warn!(%session_id, %error, "could not publish the session's settled status");
            return false;
        }
        self.record_session_events(session_id, vec![SessionEvent::status(status, now_ms())])
            .await;
        true
    }

    /// Append `completion.unmet` to the session's own queue (TCC-AREQ7).
    async fn notify_criteria_not_met(
        &self,
        session: &Session,
        criteria: &CompletionCriteria,
        record: &CheckRecord,
    ) {
        let Some(store) = self.notification_store.as_ref() else {
            warn!(
                session_id = %session.id,
                "this server has no notification store; the agent is not told its completion \
                 criteria are not met"
            );
            return;
        };
        let mut allowlist = ah_notification_routing::AdmissionAllowlist::new();
        ah_notification_routing::register_completion_unmet_producer(&mut allowlist);
        let queue = ah_notification_routing::AgentEventQueue::new(store.pool().clone(), allowlist);
        let org_id = session
            .org_id
            .clone()
            .unwrap_or_else(|| ah_local_db::DEFAULT_TENANT_ID.to_string());
        let event = ah_notification_routing::completion_unmet_event(
            completion_criteria::notification_summary(
                record,
                criteria.effective_notification_chars(),
            ),
        );
        if let Err(error) = queue.append(&org_id, &session.id, event).await {
            warn!(session_id = %session.id, %error, "could not queue completion.unmet for the agent");
        }
    }

    /// Commit the task creator's decision `kind` to the session's obligation
    /// as an authorized terminal action: `complete` for a met verdict
    /// (TCC-AREQ6 step 2), `abandon` for criteria that can no longer be met
    /// under `onExhausted: fail` (TCC-AREQ8). The execution must already be
    /// fenced or gone.
    async fn commit_action(
        &self,
        session: &Session,
        criteria: &CompletionCriteria,
        record: &CheckRecord,
        kind: TerminalActionKind,
    ) -> CompletionCommit {
        let tenant = match tenant_context_for_launch(session) {
            Ok(tenant) => tenant,
            Err(error) => return CompletionCommit::Refused(format!("{error:#}")),
        };
        let store = ah_local_db::SessionObligationStore::for_database(self.db.as_ref(), &tenant);
        let obligation = match store.get(&session.id).await {
            Ok(Some(obligation)) if obligation.is_supervised() => obligation,
            Ok(_) => return CompletionCommit::Unsupervised,
            Err(error) => return CompletionCommit::Refused(error.to_string()),
        };
        // The execution is gone (reaped, or fenced and joined), but a launch
        // that published no live identity (macOS and Windows until M4m and
        // M4w) leaves its consumed launch fence outstanding, and
        // `commit_terminal` refuses every terminal record while one is. The
        // executor holds the evidence that resolves it: it reaped the
        // launcher it spawned under that fence.
        if let Some(fence) = obligation.launch_fence.as_ref().filter(|fence| fence.is_outstanding())
        {
            let resolved = ah_local_db::LaunchFenceAbsenceProof::new(
                fence.execution_epoch(),
                "executor-reaped-launcher",
                record.check_id.clone(),
            )
            .map_err(|error| error.to_string());
            let resolved = match resolved {
                Ok(proof) => store
                    .resolve_current_launch_fence_absent(&session.id, &proof)
                    .await
                    .map_err(|error| error.to_string()),
                Err(error) => Err(error),
            };
            if let Err(error) = resolved {
                return CompletionCommit::Refused(format!(
                    "the launch fence could not be resolved: {error}"
                ));
            }
        }
        let digest = hex::encode(Sha256::digest(
            serde_json::to_vec(criteria).unwrap_or_default(),
        ));
        let action = TerminalAction {
            kind,
            action_id: format!(
                "{}:{}",
                if kind == TerminalActionKind::Complete {
                    "complete"
                } else {
                    "abandon"
                },
                record.check_id
            ),
            authorization_id: format!("completion-criteria:{}:sha256:{digest}", session.id),
            initiator: Initiator {
                kind: InitiatorKind::Policy,
                principal_id: obligation
                    .owner_id
                    .clone()
                    .filter(|owner| !owner.trim().is_empty())
                    .unwrap_or_else(|| "task-creator".to_string()),
                session_id: Some(session.id.clone()),
                granted_scope: "completion-criteria".to_string(),
                request_channel: "completion-criteria".to_string(),
                causation_event_id: record.check_id.clone(),
            },
            source_execution_fenced: true,
        };
        let acceptance = AuthorizedTerminalAcceptance {
            ah_session_id: session.id.clone(),
            accepted_execution_epoch: obligation.execution_epoch,
            accepted_authorization_id: action.authorization_id.clone(),
            action,
            authorization_acceptance_id: format!("acceptance:{}", record.check_id),
            authorization_confirmed: true,
            durable_acceptance_event_id: record.check_id.clone(),
            staleness_decision_id: format!("staleness:{}", record.check_id),
            no_newer_claim_or_input: true,
            publisher_fencing_decision_id: format!("publisher-fence:{}", record.check_id),
            all_publishers_fenced_or_absent: true,
        };
        let state = SessionObligationState::new(
            &session.id,
            obligation.execution_epoch,
            DesiredProgress::Progressing,
            ObservedExecution::Absent,
        )
        .and_then(|mut state| {
            state
                .transition_desired_progress(
                    DesiredProgress::Terminal,
                    Some(TerminalTransitionEvidence::AuthorizedAction { acceptance }),
                )
                .map(|()| state)
        });
        let state = match state {
            Ok(state) => state,
            Err(error) => return CompletionCommit::Refused(error.to_string()),
        };
        match store.commit_terminal(&state, obligation.claim_epoch).await {
            Ok(true) => {
                // The obligation is terminal (SS-2): nothing will recover the
                // session, so its one-off key goes now (Agent Session
                // Supervision §3.1 rule 3, "Deletion"), whatever status the
                // session is published with next.
                self.session_store.forget_session_llm_credential(&session.id).await;
                CompletionCommit::Committed
            }
            Ok(false) => CompletionCommit::Refused(
                "the obligation changed before the commit (a newer claim or epoch won)".to_string(),
            ),
            Err(error) => CompletionCommit::Refused(error.to_string()),
        }
    }

    /// Complete a session whose execution is fenced or gone (TCC-AREQ6 steps
    /// 2 and 3). A refused commit leaves it in SS-15's wait instead.
    async fn complete_by_criteria(
        &self,
        session: &Session,
        criteria: &CompletionCriteria,
        record: &CheckRecord,
    ) -> bool {
        match self
            .commit_action(session, criteria, record, TerminalActionKind::Complete)
            .await
        {
            CompletionCommit::Unsupervised | CompletionCommit::Committed => {
                self.publish_settled_status(&session.id, SessionStatus::Completed, Vec::new())
                    .await
            }
            CompletionCommit::Refused(reason) => {
                warn!(session_id = %session.id, %reason, "the completion commit was refused");
                // SS-15's wait, with the reason it stands for here.
                let events = completion_criteria::wait_events(
                    ZERO_EXIT_WITHOUT_PROOF_WAIT_REQUEST,
                    format!(
                        "completion criteria were met but the terminal commit was refused: \
                         {reason}"
                    ),
                    now_ms(),
                );
                self.publish_settled_status(&session.id, SessionStatus::Interrupted, events)
                    .await;
                false
            }
        }
    }

    /// End a session whose criteria can no longer be met automatically, under
    /// `onExhausted: fail` (TCC-AREQ8): its creator decided in advance that
    /// such work has failed. A supervised session's obligation is closed by
    /// the authorized terminal action `abandon` first; a refused commit leaves
    /// it in SS-15's wait. The execution is gone (this runs at an exit).
    async fn fail_by_criteria(
        &self,
        session: &Session,
        criteria: &CompletionCriteria,
        record: &CheckRecord,
        reason: String,
    ) -> bool {
        match self.commit_action(session, criteria, record, TerminalActionKind::Abandon).await {
            CompletionCommit::Unsupervised | CompletionCommit::Committed => {
                let events = vec![SessionEvent::error(reason, now_ms())];
                self.publish_settled_status_over(&session.id, SessionStatus::Failed, events, true)
                    .await
            }
            CompletionCommit::Refused(refusal) => {
                warn!(session_id = %session.id, %refusal, "the abandonment commit was refused");
                let events = completion_criteria::wait_events(
                    ZERO_EXIT_WITHOUT_PROOF_WAIT_REQUEST,
                    format!("{reason}; the terminal commit was refused: {refusal}"),
                    now_ms(),
                );
                self.publish_settled_status_over(
                    &session.id,
                    SessionStatus::Interrupted,
                    events,
                    true,
                )
                .await;
                false
            }
        }
    }

    /// Settle the exit with status 0 of a session that declared criteria
    /// (TCC-AREQ3 trigger 2): evaluate them, then complete the session, or
    /// publish its wait and continue it.
    pub(super) async fn settle_exit_by_criteria(
        self: Arc<Self>,
        session_id: &str,
        criteria: CompletionCriteria,
    ) {
        let lock = self.completion_gate.lock_for(session_id);
        let _guard = lock.lock().await;
        let session = match self.session_store.get_session(session_id).await {
            Ok(Some(session)) if !session.session.status.is_terminal() => session.session,
            Ok(_) => return,
            Err(error) => {
                warn!(%session_id, %error, "could not read the session whose exit is settled");
                return;
            }
        };
        let record = self
            .run_completion_evaluation(&session, &criteria, Trigger::ExecutionExit)
            .await;
        match record.verdict {
            Verdict::Met => {
                self.complete_by_criteria(&session, &criteria, &record).await;
            }
            Verdict::NotMet => {
                if record.notifies_agent() {
                    self.notify_criteria_not_met(&session, &criteria, &record).await;
                }
                if !record.continues_after_exit()
                    && criteria.effective_on_exhausted() == ExhaustedOutcome::Fail
                {
                    self.fail_by_criteria(&session, &criteria, &record, record.wait_reason()).await;
                    return;
                }
                let events = completion_criteria::wait_events(
                    NOT_MET_WAIT_REQUEST,
                    record.wait_reason(),
                    now_ms(),
                );
                let waiting = self
                    .publish_settled_status(session_id, SessionStatus::Interrupted, events)
                    .await;
                if waiting && record.continues_after_exit() {
                    self.continue_after_not_met(&session, &criteria, &record).await;
                }
            }
            Verdict::ValidatorError => {
                if criteria.effective_on_exhausted() == ExhaustedOutcome::Fail {
                    self.fail_by_criteria(&session, &criteria, &record, record.wait_reason()).await;
                    return;
                }
                let events = completion_criteria::wait_events(
                    VALIDATOR_ERROR_WAIT_REQUEST,
                    record.wait_reason(),
                    now_ms(),
                );
                self.publish_settled_status(session_id, SessionStatus::Interrupted, events)
                    .await;
            }
        }
    }

    /// Continue a session whose exit did not meet its criteria with a
    /// follow-up turn (TCC-AREQ7). Runs in the background: the delivery
    /// relaunches the agent, which must not hold up the caller.
    async fn continue_after_not_met(
        self: &Arc<Self>,
        session: &Session,
        criteria: &CompletionCriteria,
        record: &CheckRecord,
    ) {
        let message =
            completion_criteria::continuation_message(record, criteria.effective_follow_up_chars());
        let continuation: Arc<dyn CompletionContinuation> = match &self.completion_continuation {
            Some(continuation) => Arc::clone(continuation),
            None => {
                let controller: Arc<dyn TaskController> = self.clone_for_background_task();
                let session_store: Arc<dyn SessionStore> = self.session_store.clone();
                Arc::new(DeliverContinuation {
                    session_store,
                    controller,
                })
            }
        };
        let executor = Arc::clone(self);
        let session = session.clone();
        let criteria = criteria.clone();
        let record = record.clone();
        tokio::spawn(async move {
            let Err(error) = continuation.continue_session(&session.id, &message).await else {
                return;
            };
            let error = format!("{error:#}");
            warn!(
                session_id = %session.id,
                %error,
                "could not continue a session whose completion criteria are not met"
            );
            // It waits for the manager, unless its creator asked for criteria
            // that cannot be met to fail the session (TCC-AREQ8).
            if criteria.effective_on_exhausted() == ExhaustedOutcome::Fail {
                let lock = executor.completion_gate.lock_for(&session.id);
                let _guard = lock.lock().await;
                executor
                    .fail_by_criteria(
                        &session,
                        &criteria,
                        &record,
                        format!("the follow-up turn could not be delivered: {error}"),
                    )
                    .await;
            }
        });
    }

    /// Evaluate a live session's criteria at a turn end (TCC-AREQ3 trigger
    /// 1).
    pub(crate) async fn evaluate_at_turn_end(self: Arc<Self>, session_id: &str) {
        let lock = self.completion_gate.lock_for(session_id);
        let _guard = lock.lock().await;
        let (session, criteria) = match self.session_store.get_session(session_id).await {
            // A single-turn session's turn ends with its exit, which is
            // evaluated then (TCC-AREQ3 trigger 2); evaluating the turn end
            // too would count one hand-back twice.
            Ok(Some(internal)) if internal.non_interactive() => return,
            Ok(Some(internal)) if !internal.session.status.is_terminal() => {
                match internal.completion_criteria {
                    Some(criteria) => (internal.session, criteria),
                    None => return,
                }
            }
            Ok(_) => return,
            Err(error) => {
                warn!(%session_id, %error, "could not read the session at its turn end");
                return;
            }
        };
        let inputs_before = self.user_input_count(session_id).await;
        let record = self.run_completion_evaluation(&session, &criteria, Trigger::TurnEnd).await;
        match record.verdict {
            Verdict::Met => {
                // Input that arrived while the check ran started a new turn:
                // completing now would cut it off (§8 staleness).
                if self.user_input_count(session_id).await != inputs_before {
                    info!(%session_id, "input arrived during the completion check; not completed");
                    return;
                }
                if !self.running_tasks.read().await.contains_key(session_id) {
                    self.record_session_events(
                        session_id,
                        vec![SessionEvent::log(
                            SessionLogLevel::Warn,
                            "completion criteria met, but this executor did not launch the \
                             session's agent and cannot stop it; the session is not completed"
                                .to_string(),
                            None,
                            now_ms(),
                        )],
                    )
                    .await;
                    return;
                }
                self.completion_gate.set_completing(session_id, true);
                if let Err(error) = self.retire_owned_agent_process(session_id).await {
                    warn!(%session_id, error = %format!("{error:#}"), "could not fence the agent of a completed session");
                    self.completion_gate.set_completing(session_id, false);
                    return;
                }
                let completed = self.complete_by_criteria(&session, &criteria, &record).await;
                if !completed {
                    self.completion_gate.set_completing(session_id, false);
                }
            }
            Verdict::NotMet => {
                if record.notifies_agent() {
                    self.notify_criteria_not_met(&session, &criteria, &record).await;
                }
            }
            Verdict::ValidatorError => {}
        }
    }

    async fn user_input_count(&self, session_id: &str) -> usize {
        self.session_store
            .get_session_events(session_id)
            .await
            .map(|events| {
                events
                    .iter()
                    .filter(|event| matches!(event, SessionEvent::UserInput(_)))
                    .count()
            })
            .unwrap_or_default()
    }
}
