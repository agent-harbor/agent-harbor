// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon's rate/usage-limit wake-up worker (`RAR-AREQ8`, milestone
//! `RAR5`).
//!
//! When the LLM API proxy waits a limit out on a session's own account and the
//! reset is further away than the agent's client timeout allows a request to be
//! held, it **parks** the session: the session goes `Dormant` (`paused`) with a
//! `SessionWaitingForRateLimitReset` in `park_dormant` mode in its durable log,
//! whose `reset_at_ms` is the scheduled wake-up
//! ([`ah_local_db::park_session_for_rate_limit`]). This worker serves that
//! schedule:
//!
//! - while a parked session is waiting, any agent process this daemon still
//!   runs for it is retired ([`TaskController::park_task`]) — workspace and
//!   history kept — so the session is genuinely `Dormant`;
//! - when the reset arrives it delivers a system continuation through
//!   `Session::deliver` ([`deliver_to_session`]), which resumes the `Dormant`
//!   session through the ordinary continuation path: `ah agent start` re-binds
//!   the session's persisted `associated_account`
//!   ([`ah_local_db::resume_session_account_affinity`]), so the session
//!   continues on the **same** account and its warm prompt cache;
//! - once the session is resumed it records `SessionRateLimitWaitCompleted`
//!   (`resumed_same_account`, or `cancelled` when the account could not be
//!   kept), which ends the wait for every reader of the durable log.
//!
//! A delivery that fails leaves the session parked and due, so the next tick
//! retries it.

use std::sync::Arc;
use std::time::Duration;

use ah_domain_types::RateLimitWaitOutcome;
use ah_local_db::{Database, ParkedRateLimitWait, SessionEventStore, TenantContext, TenantId};
use ah_rest_api_contract::{DURABLE_ACCOUNT_EVENT_CODEC, SessionDeliverer};
use tracing::{debug, info, warn};

use crate::dependencies::TaskController;
use crate::models::SessionStore;

/// How often the worker looks for parked sessions.
pub const RATE_LIMIT_WAKE_POLL_INTERVAL: Duration = Duration::from_secs(5);

/// What one pass did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RateLimitWakeReport {
    /// Parked sessions whose live agent process was retired.
    pub retired: Vec<String>,
    /// Sessions woken (delivered and resumed), with the wait's outcome.
    pub woken: Vec<(String, RateLimitWaitOutcome)>,
    /// Due sessions whose wake-up failed this pass (retried next pass).
    pub failed: Vec<String>,
}

/// The wake-up worker.
#[derive(Clone)]
pub struct RateLimitWakeWorker {
    database: Arc<Database>,
    session_store: Arc<dyn SessionStore>,
    controller: Option<Arc<dyn TaskController>>,
}

impl RateLimitWakeWorker {
    /// A worker over the daemon database and its session lifecycle.
    pub fn new(
        database: Arc<Database>,
        session_store: Arc<dyn SessionStore>,
        controller: Option<Arc<dyn TaskController>>,
    ) -> Self {
        Self {
            database,
            session_store,
            controller,
        }
    }

    /// Poll every [`RATE_LIMIT_WAKE_POLL_INTERVAL`] until the task is aborted.
    pub async fn run(self) {
        let mut interval = tokio::time::interval(RATE_LIMIT_WAKE_POLL_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            let report = self.tick(unix_now_ms()).await;
            if !report.woken.is_empty() || !report.failed.is_empty() || !report.retired.is_empty() {
                debug!(?report, "rate-limit wake-up pass");
            }
        }
    }

    /// One pass at `now_ms`: retire the processes of waiting parked sessions
    /// and wake the due ones.
    pub async fn tick(&self, now_ms: u64) -> RateLimitWakeReport {
        let mut report = RateLimitWakeReport::default();
        let parked =
            match ah_local_db::parked_rate_limit_waits(&self.database, DURABLE_ACCOUNT_EVENT_CODEC)
                .await
            {
                Ok(parked) => parked,
                Err(error) => {
                    warn!(%error, "could not read the parked rate-limit waits");
                    return report;
                }
            };
        for parked in parked {
            if parked.wait.reset_at_ms > now_ms {
                self.keep_dormant(&parked, &mut report).await;
            } else {
                self.wake(&parked, now_ms, &mut report).await;
            }
        }
        report
    }

    async fn keep_dormant(&self, parked: &ParkedRateLimitWait, report: &mut RateLimitWakeReport) {
        let Some(controller) = &self.controller else {
            return;
        };
        match controller.park_task(&parked.session_id).await {
            Ok(true) => {
                info!(
                    session_id = %parked.session_id,
                    account = %parked.wait.account,
                    reset_at_ms = parked.wait.reset_at_ms,
                    "Retired the agent process of a session parked until its rate-limit reset"
                );
                report.retired.push(parked.session_id.clone());
            }
            Ok(false) => {}
            Err(error) => warn!(
                session_id = %parked.session_id,
                error = %format!("{error:#}"),
                "could not retire the agent process of a parked session"
            ),
        }
    }

    async fn wake(
        &self,
        parked: &ParkedRateLimitWait,
        now_ms: u64,
        report: &mut RateLimitWakeReport,
    ) {
        let session_id = parked.session_id.as_str();
        let status = match self.session_store.get_session(session_id).await {
            Ok(Some(session)) => session.session.status,
            Ok(None) => {
                warn!(session_id, "parked session not found; cannot wake it");
                report.failed.push(session_id.to_string());
                return;
            }
            Err(error) => {
                warn!(session_id, %error, "could not read a parked session");
                report.failed.push(session_id.to_string());
                return;
            }
        };
        let message = wake_message(&parked.wait.account);
        if let Err(error) = crate::session_delivery::deliver_to_session(
            self.session_store.clone(),
            self.controller.clone(),
            None,
            session_id,
            status,
            &message,
            SessionDeliverer::System,
        )
        .await
        {
            warn!(session_id, %error, "could not resume a session at its rate-limit reset; retrying");
            report.failed.push(session_id.to_string());
            return;
        }

        // The continuation re-bound the persisted account (RAR4); a session
        // that could not keep it was switched inside its policy on resume.
        let tenant = match TenantId::new(parked.org_id.clone()) {
            Ok(org) => TenantContext::new(org),
            Err(error) => {
                warn!(session_id, %error, "parked session has an invalid organization id");
                report.failed.push(session_id.to_string());
                return;
            }
        };
        let store = ah_local_db::SessionStore::for_database(&self.database, &tenant);
        let bound = match store.account_affinity(session_id).await {
            Ok(affinity) => affinity.and_then(|affinity| affinity.associated_account),
            Err(error) => {
                warn!(session_id, %error, "could not read a resumed session's account");
                None
            }
        };
        let outcome = if bound.as_deref() == Some(parked.wait.account.as_str()) {
            RateLimitWaitOutcome::ResumedSameAccount
        } else {
            RateLimitWaitOutcome::Cancelled
        };
        // A resume through `ah agent start` already ended the wait
        // (`resume_session_account_affinity`); a continuation pushed to a live
        // process did not, so end it here.
        let events = SessionEventStore::for_database(&self.database, &parked.org_id);
        let still_waiting = match ah_local_db::active_rate_limit_wait(
            &events,
            DURABLE_ACCOUNT_EVENT_CODEC,
            session_id,
        )
        .await
        {
            Ok(wait) => wait.is_some(),
            Err(error) => {
                warn!(session_id, %error, "could not read a resumed session's wait-out");
                true
            }
        };
        if still_waiting {
            if let Err(error) = ah_local_db::complete_rate_limit_wait(
                &events,
                DURABLE_ACCOUNT_EVENT_CODEC,
                session_id,
                &parked.wait.account,
                outcome,
                now_ms,
            )
            .await
            {
                warn!(session_id, %error, "could not record SessionRateLimitWaitCompleted");
                report.failed.push(session_id.to_string());
                return;
            }
        }
        info!(
            session_id,
            account = %parked.wait.account,
            outcome = outcome.as_str(),
            "Woke a session parked until its rate-limit reset"
        );
        report.woken.push((session_id.to_string(), outcome));
    }
}

/// The system continuation delivered at the reset.
pub fn wake_message(account: &str) -> String {
    format!(
        "The usage limit on account {account} has reset. Continue the task from where you \
         left off."
    )
}

fn unix_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::models::DatabaseSessionStore;
    use ah_domain_types::{
        AccountLineageReason, AgentChoice, AgentSoftware, AgentSoftwareBuild, RateLimitWaitMode,
        SessionAccountAffinity, SessionAccountEvent,
    };
    use ah_rest_api_contract::{
        CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
        SessionStatus,
    };
    use async_trait::async_trait;

    /// A controller that owns a live process per session and consumes
    /// structured continuations, recording what the worker asked of it.
    #[derive(Default)]
    struct ParkingController {
        parked: Mutex<Vec<String>>,
        resumed: Mutex<Vec<String>>,
        delivered: Mutex<Vec<(String, String)>>,
    }

    #[async_trait]
    impl TaskController for ParkingController {
        async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
            Ok(())
        }

        async fn resume_task(&self, session_id: &str) -> anyhow::Result<()> {
            self.resumed.lock().unwrap().push(session_id.to_string());
            Ok(())
        }

        async fn park_task(&self, session_id: &str) -> anyhow::Result<bool> {
            let mut parked = self.parked.lock().unwrap();
            let first = !parked.iter().any(|id| id == session_id);
            parked.push(session_id.to_string());
            Ok(first)
        }

        async fn structured_prompt_ready(&self, _session_id: &str) -> bool {
            true
        }

        async fn send_prompt(
            &self,
            session_id: &str,
            message: &str,
        ) -> Result<(), ah_core::structured_prompt::StructuredPromptDeliveryError> {
            self.delivered
                .lock()
                .unwrap()
                .push((session_id.to_string(), message.to_string()));
            Ok(())
        }
    }

    fn request() -> CreateTaskRequest {
        CreateTaskRequest {
            execution_profile: None,
            budget: None,
            org_id: None,
            project_id: None,
            prompt: "rate-limit park".to_string(),
            repo: RepoConfig {
                mode: RepoMode::None,
                url: None,
                branch: None,
                commit: None,
            },
            runtime: RuntimeConfig {
                runtime_type: RuntimeType::Local,
                devcontainer_path: None,
                resources: None,
            },
            workspace: None,
            workspace_path: None,
            working_copy_mode: None,
            sandbox: None,
            secret_shielding: None,
            sudo: None,
            agents: vec![AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Claude,
                    version: "latest".to_string(),
                },
                model: "sonnet".to_string(),
                count: 1,
                settings: std::collections::HashMap::new(),
                display_name: None,
                acp_stdio_launch_command: None,
                tier: None,
            }],
            llm_provider: None,
            statistics: None,
            delivery: None,
            output: OutputConfig::default(),
            task_executor: None,
            extras: None,
            manager: None,
            labels: std::collections::HashMap::new(),
            webhooks: Vec::new(),
            fleet: None,
            from_snapshot: None,
            context_files: None,
            task_context_files: None,
            with_desktop: None,
            allow_desktop_sharing: false,
            parent_session_id: None,
            requires: Vec::new(),
            origin: None,
            sub_session_launch: None,
        }
    }

    /// A session the proxy parked until its account's reset: the worker
    /// keeps it `Dormant` (retiring its live process) until the reset, then
    /// resumes it through `Session::deliver` on the same account and ends the
    /// wait-out.
    #[tokio::test]
    async fn parked_session_is_kept_dormant_then_woken_on_the_same_account_at_reset() {
        let database = Arc::new(Database::open_in_memory().await.unwrap());
        let rest_store: Arc<dyn SessionStore> =
            Arc::new(DatabaseSessionStore::new(database.clone()));
        let session_id = rest_store.create_session(&request()).await.unwrap().pop().unwrap();
        let mut session = rest_store.get_session(&session_id).await.unwrap().unwrap();
        session.session.status = SessionStatus::Running;
        rest_store.update_session(&session_id, &session).await.unwrap();

        let tenant = TenantContext::default();
        let store = ah_local_db::SessionStore::for_database(&database, &tenant);
        let mut affinity = SessionAccountAffinity::default();
        affinity.bind(
            "company-a-primary",
            Some("anthropic".to_string()),
            AccountLineageReason::Initial,
            1,
        );
        store.record_account_affinity(&session_id, &affinity).await.unwrap();
        let events = SessionEventStore::for_database(&database, tenant.org_id().as_str());
        let reset_at_ms = 1_760_000_600_000;
        assert!(
            ah_local_db::park_session_for_rate_limit(
                &store,
                &events,
                DURABLE_ACCOUNT_EVENT_CODEC,
                &session_id,
                &SessionAccountEvent::SessionWaitingForRateLimitReset {
                    account: "company-a-primary".to_string(),
                    provider: Some("anthropic".to_string()),
                    limit_window: Some("5h".to_string()),
                    reset_at_ms,
                    wait_seconds: 600,
                    mode: RateLimitWaitMode::ParkDormant,
                },
                reset_at_ms - 600_000,
            )
            .await
            .unwrap(),
            "the park moved the live session Dormant"
        );

        let controller = Arc::new(ParkingController::default());
        let worker = RateLimitWakeWorker::new(
            database.clone(),
            rest_store.clone(),
            Some(controller.clone()),
        );

        // Before the reset: the live process is retired, nothing is resumed.
        let report = worker.tick(reset_at_ms - 1).await;
        assert_eq!(report.retired, vec![session_id.clone()]);
        assert!(report.woken.is_empty());
        assert!(controller.delivered.lock().unwrap().is_empty());
        assert_eq!(
            rest_store.get_session(&session_id).await.unwrap().unwrap().session.status,
            SessionStatus::Paused
        );

        // At the reset: resumed through Session::deliver, on the same account.
        let report = worker.tick(reset_at_ms).await;
        assert_eq!(
            report.woken,
            vec![(session_id.clone(), RateLimitWaitOutcome::ResumedSameAccount)]
        );
        assert_eq!(
            controller.resumed.lock().unwrap().clone(),
            vec![session_id.clone()]
        );
        assert_eq!(
            controller.delivered.lock().unwrap().clone(),
            vec![(session_id.clone(), wake_message("company-a-primary"))]
        );
        assert_eq!(
            rest_store.get_session(&session_id).await.unwrap().unwrap().session.status,
            SessionStatus::Running
        );
        assert_eq!(
            store.get(&session_id).await.unwrap().unwrap().associated_account.as_deref(),
            Some("company-a-primary")
        );
        assert!(
            ah_local_db::active_rate_limit_wait(&events, DURABLE_ACCOUNT_EVENT_CODEC, &session_id)
                .await
                .unwrap()
                .is_none(),
            "the wake-up ended the wait-out"
        );

        // Nothing is left to wake.
        assert_eq!(
            worker.tick(reset_at_ms + 60_000).await,
            RateLimitWakeReport::default()
        );
    }
}
