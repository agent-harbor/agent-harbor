// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Manager as a session (`specs/Manager-Agent.md` § The evaluation
//! scheduler, the execution model of 2026-11-11): one long-lived
//! **canonical** Manager session, and each evaluation in a **short-lived
//! fork** of it. The scheduler forks the canonical session with the
//! evaluation's prompt, reads the decision from the fork's reply, and
//! discards the fork, so nothing an evaluation does enters the canonical
//! session's history.
//!
//! [`SessionForkManagerLlm`] is that loop behind the scheduler's
//! [`ManagerLlm`] seam. How a fork is made, and how one is discarded, is the
//! [`ManagerSessionHost`]'s: the agent's own fork mechanism in production
//! (`specs/Persistent-Agents.md` § How a fork is made).
//!
//! A fork is discarded whatever the evaluation's outcome, and also when the
//! evaluation is cancelled: the scheduler cancels one whose Manager did not
//! reply within the claim lifetime (§ How long it waits for the Manager's
//! reply), and dropping [`SessionForkManagerLlm::respond`]'s future
//! discards its fork ([`ForkGuard`]).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use ah_manager_agent::decision::{ManagerLlm, ManagerLlmError, ManagerSituation};
use ah_rest_api_contract::{SessionEvent, SessionStatus};
use async_trait::async_trait;
use tokio::sync::broadcast;

use crate::conversation_dispatch::reply_text;

/// The label naming a Manager session's role, on the session's task.
pub const MANAGER_ROLE_LABEL: &str = "ah.manager.role";

/// [`MANAGER_ROLE_LABEL`]'s value on the canonical Manager session.
pub const CANONICAL_ROLE: &str = "canonical";

/// [`MANAGER_ROLE_LABEL`]'s value on a fork that runs one evaluation.
pub const EVALUATION_FORK_ROLE: &str = "evaluation-fork";

/// Whether a session with these task labels is a fork that runs one
/// evaluation. Its ended turn is its reply, which the scheduler reads, so it
/// is not an inbox item: evaluated, it would be evaluated in a new fork whose
/// reply would be an item again (§ The Manager's own waits, "An evaluation
/// fork leaves no ended turn").
pub fn is_evaluation_fork(labels: &HashMap<String, String>) -> bool {
    labels.get(MANAGER_ROLE_LABEL).map(String::as_str) == Some(EVALUATION_FORK_ROLE)
}

/// Where the Manager's sessions run: the server's sessions in production, a
/// scripted stand-in in tests.
#[async_trait]
pub trait ManagerSessionHost: Send + Sync {
    /// Start a fork of the canonical Manager session whose first prompt is
    /// `prompt`, labelled [`EVALUATION_FORK_ROLE`]; returns its session id.
    async fn fork(&self, prompt: &str) -> anyhow::Result<String>;

    /// Stop and discard `fork`. Called once for every fork [`Self::fork`]
    /// returned, whatever the evaluation's outcome, and for one whose
    /// [`Self::fork`] completes after the evaluation was cancelled; it must
    /// not fail loudly, as it may run after the evaluation has ended.
    async fn discard(&self, fork: &str);

    /// The events of `fork` from its prompt on. A fork whose agent replays
    /// its parent's transcript into its own session must leave the replay
    /// out: the reply is read from these events, and a replayed turn end
    /// would be taken for the evaluation's.
    async fn events(&self, fork: &str) -> anyhow::Result<Vec<SessionEvent>>;

    /// `fork`'s stored status, which may end it without a status event in
    /// its timeline.
    async fn status(&self, fork: &str) -> anyhow::Result<Option<SessionStatus>>;

    /// A live feed of `session`'s new events, when the host has one;
    /// without one the reply is polled for.
    async fn subscribe(&self, session: &str) -> Option<broadcast::Receiver<SessionEvent>>;
}

/// How often a reply is polled for when the host has no live feed, and how
/// long a live feed is waited on before the events are read again.
const REPLY_POLL: Duration = Duration::from_millis(200);

/// The scheduler's [`ManagerLlm`] as a fork of the canonical Manager
/// session: [`ManagerLlm::respond`] forks it with the prompt, waits until the
/// fork parks for input, returns its reply ([`reply_text`]), and discards it.
pub struct SessionForkManagerLlm {
    host: Arc<dyn ManagerSessionHost>,
}

impl SessionForkManagerLlm {
    /// The Manager on `host`.
    pub fn new(host: Arc<dyn ManagerSessionHost>) -> Self {
        Self { host }
    }

    /// `fork`'s events once its turn has ended: its reply. A fork that parks
    /// on a question, a permission prompt or a login, or that ends without
    /// parking, did not reply; the wait is read as the inbox reads it
    /// ([`crate::inbox::WaitFold`]).
    async fn reply_of(&self, fork: &str) -> Result<Vec<SessionEvent>, ManagerLlmError> {
        // Subscribe before reading, so an event stored between the read and
        // the wait wakes the wait; the read then sees it.
        let mut live = self.host.subscribe(fork).await;
        loop {
            let events = self.host.events(fork).await.map_err(|error| {
                ManagerLlmError::Provider(format!(
                    "could not read the Manager fork {fork}'s events: {error:#}"
                ))
            })?;
            match crate::inbox::WaitFold::of(&events).waiting().map(|waiting| waiting.kind) {
                Some(ah_inbox::InboxItemKind::EndedTurn) => return Ok(events),
                Some(
                    kind @ (ah_inbox::InboxItemKind::BlockedQuestion
                    | ah_inbox::InboxItemKind::PermissionGate
                    | ah_inbox::InboxItemKind::LoginRequest
                    | ah_inbox::InboxItemKind::ApprovalRequest),
                ) => {
                    return Err(ManagerLlmError::Provider(format!(
                        "the Manager fork {fork} waits on {kind:?} instead of deciding"
                    )));
                }
                // Still working, or asking for feedback while it works.
                Some(ah_inbox::InboxItemKind::AsyncFeedback) | None => {}
            }
            let stored = self.host.status(fork).await.ok().flatten();
            if let Some(status) = crate::handlers::tasks::latest_session_status(&events)
                .into_iter()
                .chain(stored)
                .find(SessionStatus::is_terminal)
            {
                return Err(ManagerLlmError::Provider(format!(
                    "the Manager fork {fork} ended ({status:?}) without replying"
                )));
            }
            match live.as_mut() {
                Some(feed) => {
                    match tokio::time::timeout(REPLY_POLL, feed.recv()).await {
                        // A new event, a lagging feed or a quiet interval:
                        // read the events again.
                        Ok(Ok(_)) | Ok(Err(broadcast::error::RecvError::Lagged(_))) | Err(_) => {}
                        Ok(Err(broadcast::error::RecvError::Closed)) => live = None,
                    }
                }
                None => tokio::time::sleep(REPLY_POLL).await,
            }
        }
    }
}

#[async_trait]
impl ManagerLlm for SessionForkManagerLlm {
    async fn respond(
        &self,
        _situation: ManagerSituation,
        prompt: &str,
    ) -> Result<String, ManagerLlmError> {
        // The fork is made in a task of its own, so an evaluation cancelled
        // while the fork is being made still discards it once it exists.
        let host = self.host.clone();
        let prompt = prompt.to_string();
        let mut making = PendingFork {
            host: self.host.clone(),
            task: Some(tokio::spawn(async move { host.fork(&prompt).await })),
        };
        let made = making.task.as_mut().expect("the fork is being made").await;
        making.task = None;
        let fork = made
            .map_err(|error| anyhow::anyhow!("the fork task failed: {error}"))
            .and_then(|made| made)
            .map_err(|error| {
                ManagerLlmError::Provider(format!("could not fork the Manager session: {error:#}"))
            })?;
        let _discard = ForkGuard {
            host: self.host.clone(),
            fork: Some(fork.clone()),
        };
        // The host gives the fork's events from its prompt on, so they hold
        // only this evaluation.
        let events = self.reply_of(&fork).await?;
        Ok(reply_text(&events))
    }
}

/// A fork being made. Dropped before it is made, because the evaluation was
/// cancelled, it lets the making finish and discards the fork it made.
struct PendingFork {
    host: Arc<dyn ManagerSessionHost>,
    task: Option<tokio::task::JoinHandle<anyhow::Result<String>>>,
}

impl Drop for PendingFork {
    fn drop(&mut self) {
        let Some(task) = self.task.take() else {
            return;
        };
        let host = self.host.clone();
        // Dropped inside the runtime that runs the evaluation; see ForkGuard.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                if let Ok(Ok(fork)) = task.await {
                    host.discard(&fork).await;
                }
            });
        }
    }
}

/// Discards its fork when dropped: at the end of the evaluation, or when the
/// evaluation's future is dropped because it was cancelled.
struct ForkGuard {
    host: Arc<dyn ManagerSessionHost>,
    fork: Option<String>,
}

impl Drop for ForkGuard {
    fn drop(&mut self) {
        let Some(fork) = self.fork.take() else {
            return;
        };
        let host = self.host.clone();
        // Drop cannot wait; the discard runs on its own. Outside a runtime
        // (which no evaluation runs outside of) there is nothing to run it
        // on, and it is logged.
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                runtime.spawn(async move { host.discard(&fork).await });
            }
            Err(_) => {
                tracing::warn!(%fork, "no runtime to discard the Manager fork on");
            }
        }
    }
}
