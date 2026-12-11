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

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use ah_manager_agent::decision::{
    ConversationReply, ManagerLlm, ManagerLlmError, ManagerSituation, TurnObserver,
};
use ah_manager_agent::mechanism::{ManagerAgent, Mechanism};
use ah_manager_agent::spawn::{ManagerContextSource, ManagerSpawn};
use ah_rest_api_contract::{SessionEvent, SessionStatus};
use async_trait::async_trait;
use tokio::sync::broadcast;

use crate::conversation_dispatch::reply_text;
use crate::inbox_claims::InboxClaims;
use crate::manager_event_forks::{BusyForkPolicy, EventForkSettings};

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

    /// Give `session`, which [`Self::spawn`] made and whose last turn has
    /// ended, `prompt` as its next turn: a live event fork's further event,
    /// or a conversation's next message (`specs/Manager-Agent.md`
    /// § Event forks and their lifetime). Its events from then on follow
    /// those it had. A mechanism that cannot continue a session refuses, and
    /// the turn goes to a fresh session instead.
    async fn continue_turn(&self, session: &str, prompt: &str) -> anyhow::Result<()> {
        let _ = prompt;
        anyhow::bail!("this Manager mechanism cannot give the session {session} a further turn")
    }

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

/// The scheduler's [`ManagerLlm`] as Manager sessions made from the journal
/// (`specs/Manager-Agent.md` FM-AREQ25, FM-AREQ27, § Event forks and their
/// lifetime).
///
/// - **An event** (an evaluation, a wake, a distillation step) with
///   `manager.event-forking-ttl = 0` gets a session of its own, which is
///   ended once its reply is read: the design of 2026-11-13. With a TTL
///   above zero the Manager keeps at most one **live event fork**, which
///   takes further events as new turns while it is younger than the TTL
///   (from its creation), below `manager.max-tokens-in-fork`, and while no
///   other session has added a journal entry since its seed; otherwise the
///   event gets a fresh fork, which becomes the live one. An event for a
///   busy live fork gets a fresh fork (`new-fork`) or waits for it (`queue`).
/// - **A conversation's turn** ([`ManagerLlm::converse`]) stays in the
///   conversation's own session while it is in a live back-and-forth
///   (within `conversation-stickiness-secs` of its last turn, and while its
///   journal has not moved on), at every TTL; otherwise it gets a fresh
///   fork whose kick-off names the conversation. A conversation's session
///   never takes an event, and the live event fork never takes a
///   conversation's turn.
///
/// A kept session is held ([`InboxClaims::hold_session`]) while it lives, so
/// the scheduler never evaluates its ended turn, and a keeper task ends it
/// once it may take no more. Every turn's prompt ends with the journal duty
/// ([`ah_manager_agent::spawn::JOURNAL_DUTY`]); nothing delivers journal
/// entries to a live session.
pub struct SessionSpawnManagerLlm {
    inner: Arc<Inner>,
}

/// What [`SessionSpawnManagerLlm`] shares with its keeper tasks.
struct Inner {
    /// The Manager's agent's mechanism.
    host: Arc<dyn ManagerSessionHost>,
    /// The server's claims, which the scheduler claims items through.
    claims: InboxClaims,
    /// Where each spawn's seed is read from.
    context: Arc<ManagerContextSource>,
    /// How long the sessions live.
    settings: EventForkSettings,
    /// The kept sessions: the live event fork and each conversation's.
    kept: tokio::sync::Mutex<HashMap<Slot, Kept>>,
    /// Signalled whenever a kept session finishes a turn or is let go, for
    /// the events that wait for a busy live fork (`queue`).
    turn_ended: tokio::sync::Notify,
    /// The Manager turns in flight, to tell whose journal entries are whose.
    activity: Activity,
    /// The next [`Kept::generation`].
    generations: AtomicU64,
}

/// Which kept session a slot holds.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Slot {
    /// The live event fork.
    Event,
    /// The session of the Manager conversation with this id.
    Conversation(String),
}

/// A session kept for further turns.
#[derive(Debug, Clone)]
struct Kept {
    /// Its session id.
    session: String,
    /// Which keeping of a session this is, so a turn or a keeper that
    /// outlived it does not act on its successor.
    generation: u64,
    /// When it was made, on the host's clock.
    created_ms: u64,
    /// When its last turn ended (its creation, before one has).
    last_turn_ms: u64,
    /// The journal entries it knows: its seed's, then those it wrote itself.
    entries: BTreeSet<String>,
    /// Its context's size in tokens, as last measured.
    tokens: u64,
    /// Whether a turn is running in it.
    busy: bool,
}

impl SessionSpawnManagerLlm {
    /// The Manager on `host`, seeded from `context`, holding a session's
    /// reply through `claims`, with the default lifetimes: one fresh fork
    /// per event ([`EventForkSettings::default`]).
    pub fn new(
        host: Arc<dyn ManagerSessionHost>,
        claims: InboxClaims,
        context: Arc<ManagerContextSource>,
    ) -> Self {
        Self::with_settings(host, claims, context, EventForkSettings::default())
    }

    /// [`Self::new`] with the sessions living as `settings` say.
    pub fn with_settings(
        host: Arc<dyn ManagerSessionHost>,
        claims: InboxClaims,
        context: Arc<ManagerContextSource>,
        settings: EventForkSettings,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                host,
                claims,
                context,
                settings,
                kept: tokio::sync::Mutex::new(HashMap::new()),
                turn_ended: tokio::sync::Notify::new(),
                activity: Activity::default(),
                generations: AtomicU64::new(1),
            }),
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
        Self::for_agent_with(
            mechanisms,
            agent,
            claims,
            context,
            EventForkSettings::default(),
        )
    }

    /// [`Self::for_agent`] with the sessions living as `settings` say.
    pub fn for_agent_with(
        mechanisms: &ManagerMechanisms,
        agent: ManagerAgent,
        claims: InboxClaims,
        context: Arc<ManagerContextSource>,
        settings: EventForkSettings,
    ) -> Result<Self, NoManagerMechanism> {
        let (mechanism, host) = mechanisms.for_agent(agent)?;
        tracing::info!(
            %agent,
            %mechanism,
            event_forking_ttl_secs = settings.ttl.as_secs(),
            max_tokens_in_fork = settings.max_tokens_in_fork,
            busy_fork_policy = %settings.busy_fork_policy,
            "the Manager's sessions are made by this mechanism"
        );
        Ok(Self::with_settings(host, claims, context, settings))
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
    turn_from(host, session, 0).await
}

/// [`turn_of`] for the turn whose events start at index `from` of the
/// session's events: a later turn of a kept session, whose earlier turns'
/// ends and replies are not this turn's. A replied turn's events are this
/// turn's only.
pub(crate) async fn turn_from(
    host: &dyn ManagerSessionHost,
    session: &str,
    from: usize,
) -> Result<Turn, ManagerLlmError> {
    // Subscribe before reading, so an event stored between the read and
    // the wait wakes the wait; the read then sees it.
    let mut live = host.subscribe(session).await;
    loop {
        let all = host.events(session).await.map_err(|error| {
            ManagerLlmError::Provider(format!(
                "could not read the Manager session {session}'s events: {error:#}"
            ))
        })?;
        let events = all.get(from..).unwrap_or_default();
        if let Some(waiting) = crate::inbox::WaitFold::of(events).waiting() {
            match waiting.kind {
                ah_inbox::InboxItemKind::EndedTurn => return Ok(Turn::Replied(events.to_vec())),
                kind @ (ah_inbox::InboxItemKind::BlockedQuestion
                | ah_inbox::InboxItemKind::PermissionGate
                | ah_inbox::InboxItemKind::LoginRequest
                | ah_inbox::InboxItemKind::LoginExpired
                | ah_inbox::InboxItemKind::ApprovalRequest
                | ah_inbox::InboxItemKind::BudgetApprovalRequired
                | ah_inbox::InboxItemKind::SecurityApproval
                | ah_inbox::InboxItemKind::InteractiveCommand) => {
                    return Ok(Turn::Asked(kind));
                }
                // Asking for feedback, or for an AREQ's approval, while it
                // works; a call's verdict listed on it asks nothing of it, and
                // a note is no session's.
                ah_inbox::InboxItemKind::AsyncFeedback
                | ah_inbox::InboxItemKind::AreqApproval
                | ah_inbox::InboxItemKind::CallVerdict
                | ah_inbox::InboxItemKind::UnreviewedNote => {}
            }
        }
        let stored = host.status(session).await.ok().flatten();
        if let Some(status) = crate::handlers::tasks::latest_session_status(&all)
            .into_iter()
            .chain(stored)
            .find(SessionStatus::is_terminal)
        {
            // A runtime that records its turn's end only as an activity
            // record (an installed `ah` older than the ended-turn wait) still
            // finished the turn: a session that completed with an answer
            // replied. A failed or cancelled one did not, whatever it wrote.
            if status == SessionStatus::Completed && !reply_text(events).trim().is_empty() {
                return Ok(Turn::Replied(events.to_vec()));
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

/// The size of a session's context after a turn whose events are `events`:
/// the last main request's input (uncached, cached and cache-written) and
/// output, as the proxy or the transcript reported it; `None` when the turn
/// reported no usage.
fn context_tokens(events: &[SessionEvent]) -> Option<u64> {
    events.iter().rev().find_map(|event| {
        let usage = match event {
            SessionEvent::LlmUsage(usage)
                if usage.role.is_empty()
                    || usage.role.as_slice()
                        == ah_rest_api_contract::LLM_USAGE_ROLE_MAIN.as_bytes() =>
            {
                usage.usage.as_deref()
            }
            SessionEvent::LlmRequest(request) => request.usage.as_deref(),
            _ => None,
        }?;
        let sum = [
            usage.input_tokens,
            usage.cache_read_input_tokens,
            usage.cache_creation_input_tokens,
            usage.output_tokens,
        ]
        .into_iter()
        .flatten()
        .sum::<u64>();
        (sum > 0).then_some(sum)
    })
}

/// The token estimate of `text`, as the seed measures its window.
fn estimated_tokens(text: &str) -> u64 {
    u64::try_from(ah_manager_agent::seed::estimate_tokens(text)).unwrap_or(u64::MAX)
}

#[async_trait]
impl ManagerLlm for SessionSpawnManagerLlm {
    async fn respond(
        &self,
        situation: ManagerSituation,
        prompt: &str,
    ) -> Result<String, ManagerLlmError> {
        // A conversation message that comes without its conversation is
        // answered by a session of its own, as an event at TTL 0 is: it may
        // go to neither the live event fork nor a conversation's session.
        let message = matches!(
            situation,
            ManagerSituation::ChannelMessage | ManagerSituation::PersonalAssistantMessage
        );
        // Each path is boxed: their state machines nest, and a caller that
        // polls this future on a small stack (a test's runtime, a spawned
        // evaluation) would overflow it.
        if message || self.inner.settings.ttl.is_zero() {
            return Box::pin(self.inner.one_off(prompt)).await.map(|(text, _)| text);
        }
        Box::pin(self.inner.event(prompt)).await
    }

    async fn converse(
        &self,
        conversation: &str,
        kickoff: &str,
        follow_up: &str,
    ) -> Result<ConversationReply, ManagerLlmError> {
        let observer = ah_manager_agent::decision::NoTurnObserver;
        Box::pin(self.inner.converse(conversation, kickoff, follow_up, &observer)).await
    }

    async fn converse_observed(
        &self,
        conversation: &str,
        kickoff: &str,
        follow_up: &str,
        observer: &dyn TurnObserver,
    ) -> Result<ConversationReply, ManagerLlmError> {
        Box::pin(self.inner.converse(conversation, kickoff, follow_up, observer)).await
    }
}

impl Inner {
    /// The spawn of `prompt`, read from the workspace as it is now, so the
    /// entries written since the last spawn are in it; reading runs git, so
    /// off the runtime.
    async fn read_spawn(&self, prompt: &str) -> Result<ManagerSpawn, ManagerLlmError> {
        let context = self.context.clone();
        let event = prompt.to_string();
        tokio::task::spawn_blocking(move || context.spawn(&event))
            .await
            .map_err(|error| anyhow::anyhow!("the seed task failed: {error}"))
            .and_then(|read| read.map_err(anyhow::Error::from))
            .map_err(|error| {
                ManagerLlmError::Provider(format!(
                    "could not read the Manager's seed from the workspace: {error:#}"
                ))
            })
    }

    /// The journal entries in the workspace now.
    async fn read_entries(&self) -> anyhow::Result<BTreeSet<String>> {
        let context = self.context.clone();
        tokio::task::spawn_blocking(move || context.entries())
            .await
            .map_err(|error| anyhow::anyhow!("the journal read failed: {error}"))?
            .map_err(anyhow::Error::from)
    }

    /// Spawn a session for `spawn` and hold it. The session is spawned in a
    /// task of its own, so a turn cancelled while it is being spawned still
    /// ends it once it exists.
    async fn start(&self, spawn: ManagerSpawn) -> Result<String, ManagerLlmError> {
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
        self.hold(&session);
        Ok(session)
    }

    /// Hold every item of `session` for the session itself, or renew the
    /// hold.
    fn hold(&self, session: &str) {
        if let Err(held) = self.claims.hold_session(session, session, self.host.now_ms()) {
            tracing::warn!(%session, claimant = %held.claimant, "a Manager session is already held");
        }
    }

    /// One session for `prompt`, ended once its reply is read: an event at
    /// TTL 0, and a conversation message outside a back-and-forth.
    async fn one_off(&self, prompt: &str) -> Result<(String, String), ManagerLlmError> {
        Box::pin(self.one_off_observed(prompt, None)).await
    }

    /// [`Self::one_off`], telling `observer` its session once it exists.
    async fn one_off_observed(
        &self,
        prompt: &str,
        observer: Option<&dyn TurnObserver>,
    ) -> Result<(String, String), ManagerLlmError> {
        let spawn = self.read_spawn(prompt).await?;
        let _turn = self.activity.enter();
        let session = self.start(spawn).await?;
        if let Some(observer) = observer {
            observer.serving(&session, false);
        }
        let mut end = EndGuard {
            host: self.host.clone(),
            claims: self.claims.clone(),
            session: Some(session.clone()),
        };
        // The host gives the session's events from its prompt on, so they
        // hold only this turn.
        match turn_of(self.host.as_ref(), &session).await? {
            Turn::Replied(events) => Ok((reply_text(&events), session)),
            Turn::Asked(kind) => {
                // Kept with its wait, which goes to the operator; the hold
                // goes, as the Manager's own questions are not evaluated.
                end.keep();
                Err(asked(&session, kind))
            }
        }
    }

    /// Whether `kept`, in `slot`, may take another turn at `now_ms`, its
    /// journal aside: an event fork younger than the TTL and below the token
    /// limit; a conversation's session within the stickiness window of its
    /// last turn.
    fn takes_turns(&self, slot: &Slot, kept: &Kept, now_ms: u64) -> bool {
        match slot {
            Slot::Event => {
                now_ms.saturating_sub(kept.created_ms) < millis(self.settings.ttl)
                    && kept.tokens < self.settings.max_tokens_in_fork
            }
            Slot::Conversation(_) => {
                now_ms.saturating_sub(kept.last_turn_ms)
                    < millis(self.settings.conversation_stickiness)
            }
        }
    }

    /// An event at a TTL above zero: to the live event fork when it takes
    /// it, else to a fresh fork, which becomes the live one.
    async fn event(self: &Arc<Self>, prompt: &str) -> Result<String, ManagerLlmError> {
        loop {
            let mut kept = self.kept.lock().await;
            let now = self.host.now_ms();
            if let Some(fork) = kept.get(&Slot::Event) {
                let takes = self.takes_turns(&Slot::Event, fork, now);
                if fork.busy {
                    if takes && self.settings.busy_fork_policy == BusyForkPolicy::Queue {
                        // Registered before the lock is let go, so a turn
                        // that ends meanwhile still wakes this one.
                        let ended = self.turn_ended.notified();
                        tokio::pin!(ended);
                        ended.as_mut().enable();
                        drop(kept);
                        ended.await;
                        continue;
                    }
                    // `new-fork`: a fresh fork, below, takes the slot; the
                    // busy one is ended once its turn is over.
                } else if !takes {
                    let retired = kept.remove(&Slot::Event).expect("the fork is there");
                    drop(kept);
                    self.let_go(retired.session);
                    continue;
                } else {
                    let session = fork.session.clone();
                    let known = fork.entries.clone();
                    match self.read_entries().await {
                        Ok(now_entries) if now_entries.is_subset(&known) => {
                            let fork = kept.get_mut(&Slot::Event).expect("the fork is there");
                            fork.busy = true;
                            let generation = fork.generation;
                            drop(kept);
                            return Box::pin(self.later_turn(
                                Slot::Event,
                                session,
                                generation,
                                prompt,
                            ))
                            .await;
                        }
                        read => {
                            if let Err(error) = read {
                                tracing::warn!(%session, error = %format!("{error:#}"), "could not read the journal; the live event fork is retired");
                            } else {
                                tracing::info!(%session, "the journal has moved on; the live event fork is retired");
                            }
                            let retired = kept.remove(&Slot::Event).expect("the fork is there");
                            drop(kept);
                            self.let_go(retired.session);
                            continue;
                        }
                    }
                }
            }
            drop(kept);
            return Box::pin(self.first_turn(Slot::Event, prompt, None))
                .await
                .map(|(text, _)| text);
        }
    }

    /// A conversation's turn: in its session while it is in a live
    /// back-and-forth, else in a fresh fork given the kick-off.
    ///
    /// Where the turn goes is decided by the turn router
    /// ([`crate::manager_turn_router::decide`]), and `observer` is told the
    /// session that serves it as soon as that session is chosen or started.
    async fn converse(
        self: &Arc<Self>,
        conversation: &str,
        kickoff: &str,
        follow_up: &str,
        observer: &dyn TurnObserver,
    ) -> Result<ConversationReply, ManagerLlmError> {
        use crate::manager_turn_router::{Fresh, LiveSession, Route, decide, needs_journal};
        let slot = Slot::Conversation(conversation.to_string());
        let mut kept = self.kept.lock().await;
        let now = self.host.now_ms();
        let stickiness = self.settings.conversation_stickiness;
        let live = kept.get(&slot).map(|current| LiveSession {
            last_turn_ms: current.last_turn_ms,
            busy: current.busy,
            knows: &current.entries,
        });
        // The journal is read only when it decides.
        let journal = if needs_journal(live, now, stickiness) {
            self.read_entries().await.ok()
        } else {
            None
        };
        let route = decide(live, now, stickiness, journal.as_ref());
        match route {
            Route::Keep => {
                let current = kept.get_mut(&slot).expect("a kept session was decided on");
                current.busy = true;
                let (session, generation) = (current.session.clone(), current.generation);
                drop(kept);
                observer.serving(&session, true);
                let prompt = format!("{follow_up}{}", ah_manager_agent::spawn::JOURNAL_DUTY);
                let text =
                    Box::pin(self.later_turn(slot, session.clone(), generation, &prompt)).await?;
                return Ok(ConversationReply {
                    text,
                    session: Some(session),
                });
            }
            Route::Fresh(Fresh::Busy) => {
                // The operator wrote again before the last turn was
                // answered: this turn is answered beside it, from the
                // kick-off, which holds both messages.
                drop(kept);
                let (text, session) =
                    Box::pin(self.one_off_observed(kickoff, Some(observer))).await?;
                return Ok(ConversationReply {
                    text,
                    session: Some(session),
                });
            }
            Route::Fresh(Fresh::NoSession) => drop(kept),
            Route::Fresh(why @ (Fresh::Quiet | Fresh::JournalMoved)) => {
                let session = kept.remove(&slot).expect("a live session was decided on").session;
                drop(kept);
                tracing::info!(%session, conversation, ?why, "the conversation's session is let go; a fresh fork takes its next turn");
                self.let_go(session);
            }
        }
        let (text, session) = Box::pin(self.first_turn(slot, kickoff, Some(observer))).await?;
        Ok(ConversationReply {
            text,
            session: Some(session),
        })
    }

    /// The first turn of a session kept in `slot`: a fresh fork for
    /// `prompt`, which takes the slot. A session the slot held before is
    /// ended now when it is idle, or when its turn is over.
    async fn first_turn(
        self: &Arc<Self>,
        slot: Slot,
        prompt: &str,
        observer: Option<&dyn TurnObserver>,
    ) -> Result<(String, String), ManagerLlmError> {
        let spawn = self.read_spawn(prompt).await?;
        let entries = spawn.entries.clone();
        let tokens = estimated_tokens(&spawn.prompt());
        let turn = self.activity.enter();
        let session = self.start(spawn).await?;
        if let Some(observer) = observer {
            observer.serving(&session, false);
        }
        let generation = self.generations.fetch_add(1, Ordering::Relaxed);
        let now = self.host.now_ms();
        let replaced = self.kept.lock().await.insert(
            slot.clone(),
            Kept {
                session: session.clone(),
                generation,
                created_ms: now,
                last_turn_ms: now,
                entries,
                tokens,
                busy: true,
            },
        );
        if let Some(replaced) = replaced.filter(|replaced| !replaced.busy) {
            self.let_go(replaced.session);
        }
        self.keep_alive(slot.clone(), generation);
        let text = Box::pin(self.run_turn(slot, session.clone(), generation, 0, turn)).await?;
        Ok((text, session))
    }

    /// A later turn of the session kept in `slot`, given `prompt`. The
    /// caller marked it busy. A session whose mechanism cannot take a
    /// further turn is let go, and the turn goes to a fresh fork.
    async fn later_turn(
        self: &Arc<Self>,
        slot: Slot,
        session: String,
        generation: u64,
        prompt: &str,
    ) -> Result<String, ManagerLlmError> {
        self.hold(&session);
        let turn = self.activity.enter();
        let given = match &slot {
            Slot::Event => self.context.later_event(prompt),
            Slot::Conversation(_) => prompt.to_string(),
        };
        let from = match self.host.events(&session).await {
            Ok(events) => Ok(events.len()),
            Err(error) => Err(error),
        };
        let delivered = match from {
            Ok(from) => self.host.continue_turn(&session, &given).await.map(|()| from),
            Err(error) => Err(error),
        };
        match delivered {
            Ok(from) => Box::pin(self.run_turn(slot, session, generation, from, turn)).await,
            Err(error) => {
                tracing::warn!(%session, error = %format!("{error:#}"), "the kept Manager session cannot take a further turn; a fresh fork takes it");
                drop(turn);
                self.release(&slot, generation, &session, Release::End).await;
                let first = match &slot {
                    // The event's own prompt, as an event's first turn gets it.
                    Slot::Event => prompt.to_string(),
                    // A conversation's follow-up is no kick-off; the caller's
                    // fresh-fork path is retried with the kick-off instead.
                    Slot::Conversation(_) => {
                        return Err(ManagerLlmError::Provider(format!(
                            "the Manager session {session} could not take the conversation's next \
                             turn: {error:#}"
                        )));
                    }
                };
                Box::pin(self.first_turn(slot, &first, None)).await.map(|(text, _)| text)
            }
        }
    }

    /// Wait for the turn of `session` in `slot` whose events start at
    /// `from`, then keep the session for further turns or let it go.
    /// Dropped before the turn ends (its evaluation was cancelled), the
    /// session is let go.
    async fn run_turn(
        self: &Arc<Self>,
        slot: Slot,
        session: String,
        generation: u64,
        from: usize,
        turn: ActiveTurn,
    ) -> Result<String, ManagerLlmError> {
        let mut guard = TurnGuard {
            inner: self.clone(),
            slot: slot.clone(),
            generation,
            session: session.clone(),
            armed: true,
        };
        let outcome = turn_from(self.host.as_ref(), &session, from).await;
        guard.armed = false;
        match outcome {
            Err(error) => {
                self.release(&slot, generation, &session, Release::End).await;
                Err(error)
            }
            Ok(Turn::Asked(kind)) => {
                // The session waits for the operator: it is no longer kept
                // for the Manager's turns, and keeps its wait.
                self.release(&slot, generation, &session, Release::Keep).await;
                Err(asked(&session, kind))
            }
            Ok(Turn::Replied(events)) => {
                let text = reply_text(&events);
                let overlapped = turn.overlapped();
                drop(turn);
                let entries = self.read_entries().await;
                self.turn_ended(
                    &slot, generation, &session, &events, &text, entries, overlapped,
                )
                .await;
                Ok(text)
            }
        }
    }

    /// Record a replied turn of the session kept in `slot`, and keep it for
    /// another or let it go. Its own journal entries are added to what it
    /// knows; an entry it cannot be sure it wrote itself (another Manager
    /// turn ran beside it) means its journal has moved on.
    #[allow(clippy::too_many_arguments)]
    async fn turn_ended(
        &self,
        slot: &Slot,
        generation: u64,
        session: &str,
        events: &[SessionEvent],
        reply: &str,
        entries: anyhow::Result<BTreeSet<String>>,
        overlapped: bool,
    ) {
        let mut kept = self.kept.lock().await;
        let now = self.host.now_ms();
        let Some(current) = kept.get_mut(slot).filter(|current| current.generation == generation)
        else {
            // Another session took the slot while this turn ran: nothing
            // keeps this one.
            drop(kept);
            self.let_go(session.to_string());
            self.turn_ended.notify_waiters();
            return;
        };
        current.busy = false;
        current.last_turn_ms = now;
        current.tokens = context_tokens(events)
            .unwrap_or_else(|| current.tokens.saturating_add(estimated_tokens(reply)));
        let moved_on = match entries {
            Ok(entries) => {
                let new = !entries.is_subset(&current.entries);
                if !new || !overlapped {
                    current.entries = entries;
                }
                new && overlapped
            }
            Err(error) => {
                tracing::warn!(session = %current.session, error = %format!("{error:#}"), "could not read the journal after a turn");
                true
            }
        };
        if moved_on || !self.takes_turns(slot, current, now) {
            let retired = kept.remove(slot).expect("the session is there");
            drop(kept);
            self.let_go(retired.session);
        } else {
            drop(kept);
        }
        self.turn_ended.notify_waiters();
    }

    /// Stop keeping the session of `slot`'s turn `generation`: let it go
    /// (ended, its hold released), or, with [`Release::Keep`], leave it
    /// running for the operator with its hold released. Its slot is emptied
    /// if it still holds it.
    async fn release(&self, slot: &Slot, generation: u64, session: &str, mode: Release) {
        {
            let mut kept = self.kept.lock().await;
            if kept.get(slot).is_some_and(|current| current.generation == generation) {
                kept.remove(slot);
            }
        }
        match mode {
            Release::End => self.let_go(session.to_string()),
            Release::Keep => {
                self.claims.release_session(session, session);
            }
        }
        self.turn_ended.notify_waiters();
    }

    /// End `session` and then release its hold, on a task of its own: the
    /// caller does not wait for the agent to stop.
    fn let_go(&self, session: String) {
        let host = self.host.clone();
        let claims = self.claims.clone();
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                runtime.spawn(async move {
                    host.end(&session).await;
                    claims.release_session(&session, &session);
                });
            }
            Err(_) => tracing::warn!(%session, "no runtime to end the Manager session on"),
        }
    }

    /// Keep the session of `slot`'s turn `generation` alive while it may
    /// take turns: renew its hold before it lapses, and let it go once it
    /// is idle past its lifetime (an event fork's TTL from its creation, a
    /// conversation's stickiness from its last turn). A session that took
    /// the slot later has its own keeper.
    fn keep_alive(self: &Arc<Self>, slot: Slot, generation: u64) {
        let inner = Arc::downgrade(self);
        let renew = (self.claims.lifetime() / 2).max(Duration::from_secs(1));
        tokio::spawn(async move {
            loop {
                let wait = {
                    let Some(inner) = inner.upgrade() else { return };
                    let kept = inner.kept.lock().await;
                    let Some(current) =
                        kept.get(&slot).filter(|current| current.generation == generation)
                    else {
                        return;
                    };
                    let now = inner.host.now_ms();
                    let ends_at = match &slot {
                        Slot::Event => {
                            current.created_ms.saturating_add(millis(inner.settings.ttl))
                        }
                        Slot::Conversation(_) => current
                            .last_turn_ms
                            .saturating_add(millis(inner.settings.conversation_stickiness)),
                    };
                    if !current.busy && now >= ends_at {
                        let session = current.session.clone();
                        drop(kept);
                        inner.release(&slot, generation, &session, Release::End).await;
                        return;
                    }
                    inner.hold(&current.session);
                    Duration::from_millis(ends_at.saturating_sub(now)).clamp(KEEPER_MIN_WAIT, renew)
                };
                tokio::time::sleep(wait).await;
            }
        });
    }
}

/// How [`Inner::release`] stops keeping a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Release {
    /// End it: its turn failed, its turn was cancelled, or it may take no
    /// more turns.
    End,
    /// Leave it running with its wait for the operator.
    Keep,
}

/// The shortest wait of a keeper: an idle session past its lifetime is let
/// go within this, even when the host's clock moved without real time
/// passing.
const KEEPER_MIN_WAIT: Duration = Duration::from_millis(200);

/// `duration` in milliseconds, saturating.
fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// The deferral of a turn whose session asked the operator.
fn asked(session: &str, kind: ah_inbox::InboxItemKind) -> ManagerLlmError {
    ManagerLlmError::Deferred(format!(
        "the Manager session {session} asked the operator ({kind:?})"
    ))
}

/// The Manager turns in flight. A turn that ran while another did cannot
/// tell its own journal entries from the other's.
#[derive(Default)]
struct Activity {
    turns: Arc<std::sync::Mutex<HashMap<u64, bool>>>,
    next: AtomicU64,
}

impl Activity {
    /// A turn begins; it is over when the returned value is dropped.
    fn enter(&self) -> ActiveTurn {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let mut turns = self.turns.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let others = !turns.is_empty();
        if others {
            turns.values_mut().for_each(|overlapped| *overlapped = true);
        }
        turns.insert(id, others);
        ActiveTurn {
            turns: self.turns.clone(),
            id,
        }
    }
}

/// A Manager turn in flight ([`Activity::enter`]).
struct ActiveTurn {
    turns: Arc<std::sync::Mutex<HashMap<u64, bool>>>,
    id: u64,
}

impl ActiveTurn {
    /// Whether another Manager turn ran at any time during this one.
    fn overlapped(&self) -> bool {
        self.turns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&self.id)
            .copied()
            .unwrap_or(false)
    }
}

impl Drop for ActiveTurn {
    fn drop(&mut self) {
        self.turns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.id);
    }
}

/// Lets a kept session go when its turn's future is dropped before the
/// turn ended (the evaluation was cancelled): what it was doing is lost,
/// so it may take no further turn.
struct TurnGuard {
    inner: Arc<Inner>,
    slot: Slot,
    generation: u64,
    session: String,
    armed: bool,
}

impl Drop for TurnGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let inner = self.inner.clone();
        let slot = self.slot.clone();
        let generation = self.generation;
        let session = std::mem::take(&mut self.session);
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                inner.release(&slot, generation, &session, Release::End).await;
            });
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
