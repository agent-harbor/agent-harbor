// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Manager as spawned sessions (`specs/Manager-Agent.md` § The
//! evaluation scheduler, "Its lifetime: one spawned session per evaluation";
//! operator decision, 2026-11-13). There is no long-lived Manager session:
//! each evaluation spawns a fresh Manager session seeded from the journal,
//! gives it the evaluation's prompt, reads the decision from its reply, and
//! ends it. Nothing an evaluation does reaches a later one except the
//! journal entries it writes.
//!
//! [`SessionSpawnManagerLlm`] is that loop behind the scheduler's
//! [`ManagerLlm`] seam. It builds each spawn's seed and event part from the
//! workspace ([`ManagerContextSource`]), the same way whatever the
//! mechanism, and hands them to a [`ManagerSessionHost`], which decides how
//! a session comes to hold them and how one is ended. The mechanism is
//! chosen per agent (operator decisions, 2026-11-14): a fresh spawn given
//! the seed, a native fork, session-file seeding, an agy in-process fork or
//! rewind, or a proxy-fed baseline. Every mechanism must reach the same
//! caching results, so the choice is not made on cost. [`ManagerMechanisms`]
//! holds the hosts built for each
//! agent, and the Manager uses the first one its agent declares
//! ([`ManagerAgent::declared`]); an agent with none cannot run the Manager
//! (§ The seed, "how a mechanism gets its seed", "which mechanism an agent
//! uses").
//!
//! A spawned session is ended once its reply is read or it ends without one,
//! and also when the evaluation is cancelled: the scheduler cancels one
//! whose Manager did not reply within the claim lifetime (§ How long it
//! waits for the Manager's reply), and dropping
//! [`SessionSpawnManagerLlm::respond`]'s future ends its session
//! ([`EndGuard`]). A session that asks the operator instead (a question, a
//! permission prompt or a login) is kept: the evaluation ends as a deferral
//! and the session's wait stays in the inbox for the operator (§ An
//! evaluation that asks the operator).
//!
//! The session's ended turn is an inbox item like any other's (§ The
//! Manager's own waits, operator ruling of 2026-11-12). From its spawn until
//! it is ended, the evaluation holds every item of the session claimed as
//! the session ([`InboxClaims::hold_session`]), so the scheduler passes its
//! reply over instead of evaluating it in a new spawn, however soon it
//! would plan it.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use ah_manager_agent::decision::{ManagerLlm, ManagerLlmError, ManagerSituation};
use ah_manager_agent::mechanism::{ManagerAgent, Mechanism};
use ah_manager_agent::spawn::{ManagerContextSource, ManagerSpawn};
use ah_rest_api_contract::{SessionEvent, SessionStatus};
use async_trait::async_trait;
use tokio::sync::broadcast;

use crate::conversation_dispatch::reply_text;
use crate::inbox_claims::InboxClaims;

/// The label naming a Manager session's role, on the session's task.
pub const MANAGER_ROLE_LABEL: &str = "ah.manager.role";

/// [`MANAGER_ROLE_LABEL`]'s value on a session spawned to run one
/// evaluation.
pub const EVALUATION_ROLE: &str = "evaluation";

/// [`MANAGER_ROLE_LABEL`]'s value on a session a proxy-fed baseline is
/// started or fed by: never an inbox item, and ended by its host once its
/// turn is answered.
pub const FEED_ROLE: &str = "feed";

/// Whether a session with these task labels is one of a proxy-fed
/// baseline's own ([`FEED_ROLE`]).
pub fn is_feed_session(labels: &HashMap<String, String>) -> bool {
    labels.get(MANAGER_ROLE_LABEL).map(String::as_str) == Some(FEED_ROLE)
}

/// One mechanism that makes Manager sessions for an agent: the server's
/// sessions in production, a scripted stand-in in tests.
#[async_trait]
pub trait ManagerSessionHost: Send + Sync {
    /// Spawn a Manager session whose prompt is `spawn`'s seed and then its
    /// event part ([`ManagerSpawn::prompt`]), labelled [`EVALUATION_ROLE`];
    /// returns its session id. A mechanism that keeps a baseline holding
    /// the seed reads from `spawn.seed.plan` when a rolling restart has
    /// started the prefix over.
    async fn spawn(&self, spawn: &ManagerSpawn) -> anyhow::Result<String>;

    /// End `session` for good (`cancelled`: a stop leaves a turn end
    /// waiting, as a stopped session can be resumed), which ends its wait,
    /// so its ended turn leaves the inbox. Called once for every session
    /// [`Self::spawn`] returned, whatever the evaluation's outcome, and for
    /// one whose [`Self::spawn`] completes after the evaluation was
    /// cancelled; it must not fail loudly, as it may run after the
    /// evaluation has ended.
    async fn end(&self, session: &str);

    /// The events of `session` from its prompt on. A mechanism that replays
    /// an earlier transcript into the session (a fork or a reconstruction)
    /// must leave the replay out: the reply is read from these events, and
    /// a replayed turn end would be taken for the evaluation's.
    async fn events(&self, session: &str) -> anyhow::Result<Vec<SessionEvent>>;

    /// `session`'s stored status, which may end it without a status event
    /// in its timeline.
    async fn status(&self, session: &str) -> anyhow::Result<Option<SessionStatus>>;

    /// A live feed of `session`'s new events, when the host has one;
    /// without one the reply is polled for.
    async fn subscribe(&self, session: &str) -> Option<broadcast::Receiver<SessionEvent>>;

    /// The server's time, in Unix milliseconds, on the clock the evaluation
    /// scheduler plans by, so the claim on a session's reply lapses on the
    /// scheduler's time line.
    fn now_ms(&self) -> u64;
}

/// The Manager mechanisms built for each agent.
#[derive(Clone, Default)]
pub struct ManagerMechanisms {
    built: HashMap<(ManagerAgent, Mechanism), Arc<dyn ManagerSessionHost>>,
}

/// The Manager's agent has none of the mechanisms it declares built.
#[derive(Debug, Clone, thiserror::Error)]
#[error(
    "no Manager mechanism is built for {agent} (it declares {declared}), so it cannot run the \
     Manager; another agent's mechanism cannot produce its prefix"
)]
pub struct NoManagerMechanism {
    /// The agent.
    pub agent: ManagerAgent,
    /// What it declares, most preferred first.
    pub declared: String,
}

impl ManagerMechanisms {
    /// These mechanisms, with `host` as `agent`'s implementation of
    /// `mechanism` (replacing any it had). One `agent` does not declare is
    /// never used, and is logged as the wiring mistake it is.
    pub fn with(
        mut self,
        agent: ManagerAgent,
        mechanism: Mechanism,
        host: Arc<dyn ManagerSessionHost>,
    ) -> Self {
        if !agent.declared().contains(&mechanism) {
            tracing::warn!(%agent, %mechanism, "a Manager mechanism the agent does not declare is never used");
        }
        self.built.insert((agent, mechanism), host);
        self
    }

    /// The first mechanism `agent` declares that is built for it, with its
    /// host. A mechanism the agent does not declare, or one built for
    /// another agent, never stands in.
    pub fn for_agent(
        &self,
        agent: ManagerAgent,
    ) -> Result<(Mechanism, Arc<dyn ManagerSessionHost>), NoManagerMechanism> {
        agent
            .declared()
            .iter()
            .find_map(|&mechanism| {
                self.built.get(&(agent, mechanism)).map(|host| (mechanism, host.clone()))
            })
            .ok_or_else(|| NoManagerMechanism {
                agent,
                declared: agent
                    .declared()
                    .iter()
                    .map(|mechanism| mechanism.name())
                    .collect::<Vec<_>>()
                    .join(", "),
            })
    }
}

/// How often a reply is polled for when the host has no live feed, and how
/// long a live feed is waited on before the events are read again.
const REPLY_POLL: Duration = Duration::from_millis(200);

/// The scheduler's [`ManagerLlm`] as a Manager session spawned per
/// evaluation: [`ManagerLlm::respond`] spawns it with the prompt, waits until
/// its turn ends, returns its reply ([`reply_text`]), and ends it.
pub struct SessionSpawnManagerLlm {
    /// The Manager's agent's mechanism.
    host: Arc<dyn ManagerSessionHost>,
    /// The server's claims, which the scheduler claims items through.
    claims: InboxClaims,
    /// Where each spawn's seed is read from.
    context: Arc<ManagerContextSource>,
}

impl SessionSpawnManagerLlm {
    /// The Manager on `host`, seeded from `context`, holding a session's
    /// reply through `claims`.
    pub fn new(
        host: Arc<dyn ManagerSessionHost>,
        claims: InboxClaims,
        context: Arc<ManagerContextSource>,
    ) -> Self {
        Self {
            host,
            claims,
            context,
        }
    }

    /// The Manager on `agent`, through the first mechanism it declares
    /// that `mechanisms` has built for it; refused when there is none.
    pub fn for_agent(
        mechanisms: &ManagerMechanisms,
        agent: ManagerAgent,
        claims: InboxClaims,
        context: Arc<ManagerContextSource>,
    ) -> Result<Self, NoManagerMechanism> {
        let (mechanism, host) = mechanisms.for_agent(agent)?;
        tracing::info!(%agent, %mechanism, "the Manager's sessions are made by this mechanism");
        Ok(Self::new(host, claims, context))
    }
}

/// How `session`'s turn went: its events once the turn ended (its
/// reply), or the wait it parked on to ask the operator. A session that
/// ends without parking did not reply. The wait is read as the inbox
/// reads it ([`crate::inbox::WaitFold`]).
pub(crate) async fn turn_of(
    host: &dyn ManagerSessionHost,
    session: &str,
) -> Result<Turn, ManagerLlmError> {
    // Subscribe before reading, so an event stored between the read and
    // the wait wakes the wait; the read then sees it.
    let mut live = host.subscribe(session).await;
    loop {
        let events = host.events(session).await.map_err(|error| {
            ManagerLlmError::Provider(format!(
                "could not read the Manager session {session}'s events: {error:#}"
            ))
        })?;
        if let Some(waiting) = crate::inbox::WaitFold::of(&events).waiting() {
            match waiting.kind {
                ah_inbox::InboxItemKind::EndedTurn => return Ok(Turn::Replied(events)),
                kind @ (ah_inbox::InboxItemKind::BlockedQuestion
                | ah_inbox::InboxItemKind::PermissionGate
                | ah_inbox::InboxItemKind::LoginRequest
                | ah_inbox::InboxItemKind::ApprovalRequest
                | ah_inbox::InboxItemKind::BudgetApprovalRequired) => {
                    return Ok(Turn::Asked(kind));
                }
                // Asking for feedback while it works.
                ah_inbox::InboxItemKind::AsyncFeedback => {}
            }
        }
        let stored = host.status(session).await.ok().flatten();
        if let Some(status) = crate::handlers::tasks::latest_session_status(&events)
            .into_iter()
            .chain(stored)
            .find(SessionStatus::is_terminal)
        {
            // A runtime that records its turn's end only as an activity
            // record (an installed `ah` older than the ended-turn wait) still
            // finished the turn: a session that completed with an answer
            // replied. A failed or cancelled one did not, whatever it wrote.
            if status == SessionStatus::Completed && !reply_text(&events).trim().is_empty() {
                return Ok(Turn::Replied(events));
            }
            return Err(ManagerLlmError::Provider(format!(
                "the Manager session {session} ended ({status:?}) without replying"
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

#[async_trait]
impl ManagerLlm for SessionSpawnManagerLlm {
    async fn respond(
        &self,
        _situation: ManagerSituation,
        prompt: &str,
    ) -> Result<String, ManagerLlmError> {
        // Read as the workspace is now, so the entries written since the
        // last spawn are in it; reading runs git, so off the runtime.
        let context = self.context.clone();
        let event = prompt.to_string();
        let spawn = tokio::task::spawn_blocking(move || context.spawn(&event))
            .await
            .map_err(|error| anyhow::anyhow!("the seed task failed: {error}"))
            .and_then(|read| read.map_err(anyhow::Error::from))
            .map_err(|error| {
                ManagerLlmError::Provider(format!(
                    "could not read the Manager's seed from the workspace: {error:#}"
                ))
            })?;
        // The session is spawned in a task of its own, so an evaluation
        // cancelled while it is being spawned still ends it once it exists.
        let host = self.host.clone();
        let mut spawning = PendingSpawn {
            host: self.host.clone(),
            task: Some(tokio::spawn(async move { host.spawn(&spawn).await })),
        };
        let spawned = spawning.task.as_mut().expect("the session is being spawned").await;
        spawning.task = None;
        let session = spawned
            .map_err(|error| anyhow::anyhow!("the spawn task failed: {error}"))
            .and_then(|spawned| spawned)
            .map_err(|error| {
                ManagerLlmError::Provider(format!("could not spawn a Manager session: {error:#}"))
            })?;
        // Held before its turn can end, so the scheduler cannot take its
        // reply first.
        if let Err(held) = self.claims.hold_session(&session, &session, self.host.now_ms()) {
            tracing::warn!(%session, claimant = %held.claimant, "a new Manager session is already held");
        }
        let mut end = EndGuard {
            host: self.host.clone(),
            claims: self.claims.clone(),
            session: Some(session.clone()),
        };
        // The host gives the session's events from its prompt on, so they
        // hold only this evaluation.
        match turn_of(self.host.as_ref(), &session).await? {
            Turn::Replied(events) => Ok(reply_text(&events)),
            Turn::Asked(kind) => {
                // Kept with its wait, which goes to the operator; the hold
                // goes, as the Manager's own questions are not evaluated.
                end.keep();
                Err(ManagerLlmError::Deferred(format!(
                    "the Manager session {session} asked the operator ({kind:?})"
                )))
            }
        }
    }
}

/// How a spawned session's turn went.
pub(crate) enum Turn {
    /// It ended its turn: these are its events, its reply among them.
    Replied(Vec<SessionEvent>),
    /// It parked on a wait of this kind for the operator.
    Asked(ah_inbox::InboxItemKind),
}

/// A session being spawned. Dropped before it exists, because the
/// evaluation was cancelled, it lets the spawn finish and ends the session
/// it made.
struct PendingSpawn {
    host: Arc<dyn ManagerSessionHost>,
    task: Option<tokio::task::JoinHandle<anyhow::Result<String>>>,
}

impl Drop for PendingSpawn {
    fn drop(&mut self) {
        let Some(task) = self.task.take() else {
            return;
        };
        let host = self.host.clone();
        // Dropped inside the runtime that runs the evaluation; see EndGuard.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                if let Ok(Ok(session)) = task.await {
                    host.end(&session).await;
                }
            });
        }
    }
}

/// Ends its session, then releases the session's hold, when dropped: at
/// the end of the evaluation, or when the evaluation's future is dropped
/// because it was cancelled. A kept session ([`Self::keep`]) is only
/// released.
struct EndGuard {
    host: Arc<dyn ManagerSessionHost>,
    claims: InboxClaims,
    session: Option<String>,
}

impl EndGuard {
    /// Keep the session running: release its hold now, and do not end it.
    fn keep(&mut self) {
        if let Some(session) = self.session.take() {
            self.claims.release_session(&session, &session);
        }
    }
}

impl Drop for EndGuard {
    fn drop(&mut self) {
        let Some(session) = self.session.take() else {
            return;
        };
        let host = self.host.clone();
        let claims = self.claims.clone();
        // Drop cannot wait; the end runs on its own. Outside a runtime
        // (which no evaluation runs outside of) there is nothing to run it
        // on, and it is logged; the hold then lapses with the claim
        // lifetime.
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                runtime.spawn(async move {
                    host.end(&session).await;
                    claims.release_session(&session, &session);
                });
            }
            Err(_) => {
                tracing::warn!(%session, "no runtime to end the Manager session on");
            }
        }
    }
}

#[cfg(test)]
mod turn_tests {
    //! How [`turn_of`] reads a session that ends without the ended-turn
    //! wait. The host is a stand-in for the session store: it returns fixed
    //! events and a fixed status, which is the whole of what `turn_of` reads.
    use super::*;
    use ah_rest_api_contract::SessionLogLevel;

    struct Ended {
        events: Vec<SessionEvent>,
        status: SessionStatus,
    }

    #[async_trait]
    impl ManagerSessionHost for Ended {
        async fn spawn(&self, _spawn: &ManagerSpawn) -> anyhow::Result<String> {
            anyhow::bail!("not spawned in these tests")
        }
        async fn end(&self, _session: &str) {}
        async fn events(&self, _session: &str) -> anyhow::Result<Vec<SessionEvent>> {
            Ok(self.events.clone())
        }
        async fn status(&self, _session: &str) -> anyhow::Result<Option<SessionStatus>> {
            Ok(Some(self.status.clone()))
        }
        async fn subscribe(&self, _session: &str) -> Option<broadcast::Receiver<SessionEvent>> {
            None
        }
        fn now_ms(&self) -> u64 {
            0
        }
    }

    fn answered(status: SessionStatus) -> Ended {
        Ended {
            events: vec![
                SessionEvent::log(
                    SessionLogLevel::Info,
                    "[session-file:agent] The ledger tracks requirements.".to_string(),
                    None,
                    1,
                ),
                SessionEvent::status(status.clone(), 2),
            ],
            status,
        }
    }

    #[tokio::test]
    async fn a_completed_session_with_an_answer_replied() {
        let host = answered(SessionStatus::Completed);
        let Turn::Replied(events) = turn_of(&host, "s").await.expect("replied") else {
            panic!("expected a reply");
        };
        assert_eq!(reply_text(&events), "The ledger tracks requirements.");
    }

    #[tokio::test]
    async fn a_failed_session_did_not_reply_whatever_it_wrote() {
        let error = turn_of(&answered(SessionStatus::Failed), "s").await.err().expect("no reply");
        assert!(format!("{error}").contains("without replying"), "{error}");
    }

    #[tokio::test]
    async fn a_completed_session_without_an_answer_did_not_reply() {
        let host = Ended {
            events: vec![SessionEvent::status(SessionStatus::Completed, 1)],
            status: SessionStatus::Completed,
        };
        assert!(turn_of(&host, "s").await.is_err());
    }

    /// A Manager decision longer than the recorder's old 200-character bound
    /// reaches the evaluation whole. The fork's reply is projected into its
    /// session events by the recorder, as a native session's agent message
    /// is (`ah_agents::session_watchers::recorder_ingest`), read back as the
    /// evaluation reads it ([`reply_text`]), and its last JSON object is the
    /// decision ([`ah_manager_agent::decision::ManagerAction::parse`]). With
    /// the 200-character bound the JSON at the reply's end was cut off and
    /// nothing parsed (`specs/AHR-Event-Fusion.md`, the bounded REST
    /// representation).
    #[tokio::test]
    async fn a_long_manager_reply_is_parsed_whole() {
        use ah_agents::session_watchers::{SessionEntryType, SessionFileEvent};
        use ah_manager_agent::decision::{ManagerAction, ManagerActionKind};

        let message = format!("steer {}", "x".repeat(600));
        let reply = format!(
            "{} The leaf is on track. {}",
            "Reasoning about the session. ".repeat(40),
            serde_json::json!({"action": "continue", "message": message})
        );
        assert!(reply.chars().count() > 1_500, "longer than the old bound");
        let native = SessionFileEvent::new(
            "reply".to_string(),
            SessionEntryType::AgentMessage {
                content: reply,
                is_thinking: false,
            },
            0,
            ah_core::observed_events::AgentType::ClaudeCode,
        );
        let projected =
            ah_agents::session_watchers::recorder_ingest::native_session_file_event_to_api_event(
                &native,
            )
            .expect("an agent message is projected");
        let host = Ended {
            events: vec![projected, SessionEvent::status(SessionStatus::Completed, 2)],
            status: SessionStatus::Completed,
        };
        let Turn::Replied(events) = turn_of(&host, "s").await.expect("replied") else {
            panic!("a completed session with an answer replied");
        };
        let action = ManagerAction::parse(&reply_text(&events)).expect("the decision parses");
        assert_eq!(action.action, ManagerActionKind::Continue);
        assert_eq!(action.message.as_deref(), Some(message.as_str()));
    }
}
