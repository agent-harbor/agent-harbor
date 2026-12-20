// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Manager conversation registry (`specs/Manager-Agent.md` § Manager
//! Conversations, `FM-AREQ45`..`FM-AREQ48`; `specs/REST-Service/API.md`
//! § Manager Conversations).
//!
//! A conversation is a named, durable thread between the operator and the
//! workspace's Manager: its id, title, origin, the conversation it split
//! from, whether it is settled, and its turns. Its state is computed, not
//! stored: settled when it has a settle time, and hidden once that time is
//! older than `manager.conversation-hide-settled-after`. A hidden
//! conversation is never deleted (it stays in the history and reopens on a
//! new message).
//!
//! Storage: one JSON file per conversation in the server's state directory,
//! written atomically on every change and read back whole at start. The
//! spec puts the registry in the server's database; this file store keeps
//! the same API and is the one place to change when the tables land
//! (ux-ledger, 2026-11-18; recorded in the track's questions).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use ah_config_types::duration::parse_config_duration;
use ah_rest_api_contract::areq_ledger::{
    Conversation, ConversationAskedBy, ConversationLastTurn, ConversationLineage,
    ConversationMandate, ConversationOrigin, ConversationOriginEvent, ConversationState,
    ConversationSummary, ConversationTurn, ConversationWaiting, CreateConversationRequest,
    LineageRole, TurnAuthor,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::error::{ServerError, ServerResult};

/// `manager.conversation-hide-settled-after`.
pub const HIDE_SETTLED_AFTER_ENV: &str = "AH_MANAGER_CONVERSATION_HIDE_SETTLED_AFTER";
/// `manager.conversation-summarize-on-expiry` (`specs/Configuration.md`
/// § `[manager]`): summarize a settled conversation before it is hidden
/// (`FM-AREQ48`). Default off.
pub const SUMMARIZE_ON_EXPIRY_ENV: &str = "AH_MANAGER_CONVERSATION_SUMMARIZE_ON_EXPIRY";
const DEFAULT_HIDE_SETTLED_AFTER: Duration = Duration::from_secs(3 * 24 * 3600);
/// A title derived from a first message is cut to this many characters.
const TITLE_MAX_CHARS: usize = 80;
/// The longest asker label a user may relay (`asker`), in characters.
pub const ASKER_LABEL_MAX_CHARS: usize = 200;
/// `lastTurn.preview` is cut to this many characters.
const PREVIEW_MAX_CHARS: usize = 200;

/// The registry's settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationSettings {
    /// Where conversations are kept; `None` keeps them in memory only.
    pub dir: Option<PathBuf>,
    pub hide_settled_after: Duration,
    /// Write a summary before a settled conversation is hidden (`FM-AREQ48`).
    pub summarize_on_expiry: bool,
}

impl Default for ConversationSettings {
    fn default() -> Self {
        Self {
            dir: None,
            hide_settled_after: DEFAULT_HIDE_SETTLED_AFTER,
            summarize_on_expiry: false,
        }
    }
}

impl ConversationSettings {
    /// The hide delay from the environment, `dir` as given. A malformed
    /// value is logged and the default applies.
    pub fn from_env(dir: Option<PathBuf>) -> Self {
        let hide_settled_after = match std::env::var(HIDE_SETTLED_AFTER_ENV) {
            Ok(raw) => parse_config_duration(&raw).ok().filter(|d| !d.is_zero()).unwrap_or_else(|| {
                tracing::warn!(variable = HIDE_SETTLED_AFTER_ENV, value = %raw, "invalid duration; using the default");
                DEFAULT_HIDE_SETTLED_AFTER
            }),
            Err(_) => DEFAULT_HIDE_SETTLED_AFTER,
        };
        let summarize_on_expiry = match std::env::var(SUMMARIZE_ON_EXPIRY_ENV) {
            Ok(raw) => match raw.trim().to_ascii_lowercase().as_str() {
                "1" | "true" | "yes" | "on" => true,
                "0" | "false" | "no" | "off" | "" => false,
                _ => {
                    tracing::warn!(variable = SUMMARIZE_ON_EXPIRY_ENV, value = %raw, "not a boolean; summaries stay off");
                    false
                }
            },
            Err(_) => false,
        };
        Self {
            dir,
            hide_settled_after,
            summarize_on_expiry,
        }
    }
}

/// One conversation as stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Stored {
    id: String,
    /// The tenant (organization) the conversation belongs to. Files written
    /// before conversations were tenant-scoped have none, and belong to the
    /// default tenant, which is every conversation of a single-user server.
    #[serde(default = "default_tenant")]
    tenant: String,
    title: String,
    origin: ConversationOrigin,
    origin_reason: Option<String>,
    /// Who asked an `agent` conversation (FM-AREQ56); `None` for every other
    /// origin. Files written before agents could ask have none.
    #[serde(default)]
    asked_by: Option<ConversationAskedBy>,
    /// The conversation's mandate, fixed at creation.
    #[serde(default)]
    mandate: ConversationMandate,
    /// HOME-22: the event an `event` conversation was started on.
    #[serde(default)]
    origin_event: Option<ConversationOriginEvent>,
    split_from: Option<String>,
    created_at: DateTime<Utc>,
    settled_at: Option<DateTime<Utc>>,
    settle_note: Option<String>,
    summary: Option<String>,
    /// When a summary was last attempted for the current settling, so a
    /// Manager that cannot write one is not asked again every sweep.
    #[serde(default)]
    summary_attempted_at: Option<DateTime<Utc>>,
    /// The operator has read the turns up to this one.
    last_read_seq: u64,
    turns: Vec<ConversationTurn>,
    /// The routing decisions, in the order they were made: which session
    /// served which turn (the `lineage` frames of the conversation's event
    /// stream, `crate::manager_conversation_stream`). Files written before
    /// the stream existed have none.
    #[serde(default)]
    lineage: Vec<ConversationLineage>,
}

fn default_tenant() -> String {
    ah_local_db::TenantId::default().into_string()
}

/// Whose conversations a call may touch: one tenant's (`Some`), or (`None`)
/// every tenant's. `None` is NOT the default tenant: it is for the server's
/// own background work on a conversation id it was handed by a request that
/// already passed the tenant check (the Manager's reply task, until it
/// carries its tenant), and for single-tenant unit tests. No HTTP handler
/// passes `None`: each resolves the caller's tenant (the default tenant when
/// none is attached, which is every request of a single-user server).
pub type Scope<'a> = Option<&'a str>;

impl Stored {
    fn visible_to(&self, scope: Scope<'_>) -> bool {
        scope.is_none_or(|tenant| self.tenant == tenant)
    }

    /// The routing decision a Manager turn of `session` reveals, unless one
    /// is already recorded for the turn it answers (the turn router records
    /// its decision when it makes it). The turn it answers is the latest
    /// question (an operator's or an asking agent's turn), or its own `seq`
    /// in a conversation the Manager opened.
    fn record_reply_lineage(&mut self, session: &str, seq: u64, now: DateTime<Utc>) {
        let for_turn = self
            .turns
            .iter()
            .rev()
            .find(|turn| turn.author.is_question())
            .map_or(seq, |turn| turn.seq);
        let replies = || self.lineage.iter().filter(|known| known.role == LineageRole::Reply);
        if replies().any(|known| known.for_turn == for_turn) {
            return;
        }
        let reused = replies().next_back().is_some_and(|last| last.session_id == session);
        self.lineage.push(ConversationLineage {
            session_id: session.to_string(),
            role: LineageRole::Reply,
            for_turn,
            reused,
            at: now,
        });
    }

    /// Whether the session `session_id` asked this conversation.
    fn asked_by_session(&self, session_id: &str) -> bool {
        self.asked_by
            .as_ref()
            .and_then(|asker| asker.session_id.as_deref())
            .is_some_and(|asker| asker == session_id)
    }

    /// The sessions that served this conversation's Manager turns: each
    /// turn's fork and each routing decision's session.
    fn serving_sessions(&self) -> impl Iterator<Item = &str> {
        self.turns
            .iter()
            .filter_map(|turn| turn.fork_session_id.as_deref())
            .chain(self.lineage.iter().map(|entry| entry.session_id.as_str()))
    }

    fn last_activity(&self) -> DateTime<Utc> {
        self.turns.last().map_or(self.created_at, |t| t.at)
    }

    fn state(&self, hide_after: chrono::Duration, now: DateTime<Utc>) -> ConversationState {
        match self.settled_at {
            None => ConversationState::Active,
            Some(at) if now - at >= hide_after => ConversationState::Hidden,
            Some(_) => ConversationState::Settled,
        }
    }
}

/// Which conversations a list shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ListFilter {
    /// What the tree shows: active, and settled not yet hidden.
    #[default]
    Visible,
    Only(ConversationState),
    All,
}

/// Which conversations a list shows by who started them
/// (`GET /api/v1/manager/conversations`, `origin` and `askedBy`). An
/// `agent` conversation is the asking agent's, so the default list leaves
/// it out; `origin=agent` lists every one, and `askedBy` the ones a session
/// asked (`specs/REST-Service/API.md` § `GET /api/v1/manager/conversations`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum AskFilter {
    /// Every conversation but the `agent` ones: the sidebar's list.
    #[default]
    NotAsked,
    /// The `agent` conversations only.
    Asked,
    /// The `agent` conversations the session with this id asked.
    AskedBy(String),
}

impl AskFilter {
    fn admits(&self, stored: &Stored) -> bool {
        match self {
            Self::NotAsked => stored.origin != ConversationOrigin::Agent,
            Self::Asked => stored.origin == ConversationOrigin::Agent,
            Self::AskedBy(session) => stored.asked_by_session(session),
        }
    }
}

/// The registry.
pub struct ConversationStore {
    settings: ConversationSettings,
    hide_after: chrono::Duration,
    conversations: Mutex<BTreeMap<String, Stored>>,
    /// Bumped on every change to any conversation, so a conversation's
    /// event stream wakes when a turn or a routing decision is recorded
    /// ([`Self::subscribe_changes`]).
    changes: tokio::sync::watch::Sender<u64>,
}

impl std::fmt::Debug for ConversationStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConversationStore").field("settings", &self.settings).finish()
    }
}

fn not_found(id: &str) -> ServerError {
    ServerError::NotFound(format!("no conversation `{id}`"))
}

fn first_chars(text: &str, max: usize) -> String {
    let mut out: String = text.chars().take(max).collect();
    if text.chars().count() > max {
        out.push('…');
    }
    out
}

/// A conversation id: `conv_` and 32 lowercase hex digits (a UUIDv7, so ids
/// sort by creation).
fn is_conversation_id(id: &str) -> bool {
    id.strip_prefix("conv_")
        .is_some_and(|hex| hex.len() == 32 && hex.chars().all(|c| c.is_ascii_hexdigit()))
}

impl ConversationStore {
    /// The registry, with every conversation stored in `settings.dir` read
    /// back. An unreadable file is logged and skipped, never deleted.
    pub fn open(settings: ConversationSettings) -> Self {
        let mut conversations = BTreeMap::new();
        if let Some(entries) = settings.dir.as_ref().and_then(|dir| std::fs::read_dir(dir).ok()) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().is_none_or(|e| e != "json") {
                    continue;
                }
                match std::fs::read(&path).map_err(|e| e.to_string()).and_then(|bytes| {
                    serde_json::from_slice::<Stored>(&bytes).map_err(|e| e.to_string())
                }) {
                    Ok(stored) if is_conversation_id(&stored.id) => {
                        conversations.insert(stored.id.clone(), stored);
                    }
                    Ok(_) => {
                        tracing::warn!(path = %path.display(), "conversation file with a bad id; skipped")
                    }
                    Err(error) => {
                        tracing::warn!(path = %path.display(), %error, "unreadable conversation; skipped")
                    }
                }
            }
        }
        let hide_after = chrono::Duration::from_std(settings.hide_settled_after)
            .unwrap_or_else(|_| chrono::Duration::days(3));
        Self {
            settings,
            hide_after,
            conversations: Mutex::new(conversations),
            changes: tokio::sync::watch::channel(0).0,
        }
    }

    /// A receiver that sees a new value after every change to any
    /// conversation. A reader re-reads the conversation it follows
    /// ([`Self::stream_view`]); the value itself means nothing.
    pub fn subscribe_changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.changes.subscribe()
    }

    fn changed(&self) {
        self.changes.send_modify(|version| *version = version.wrapping_add(1));
    }

    /// A conversation's turns and routing decisions, for its event stream.
    pub fn stream_view(
        &self,
        scope: Scope<'_>,
        id: &str,
    ) -> ServerResult<(Vec<ConversationTurn>, Vec<ConversationLineage>)> {
        let conversations = self.lock();
        let stored = conversations
            .get(id)
            .filter(|stored| stored.visible_to(scope))
            .ok_or_else(|| not_found(id))?;
        Ok((stored.turns.clone(), stored.lineage.clone()))
    }

    /// Record a routing decision. The same decision recorded twice (the same
    /// session, role and turn) is kept once.
    pub fn record_lineage(
        &self,
        scope: Scope<'_>,
        id: &str,
        entry: ConversationLineage,
    ) -> ServerResult<()> {
        self.update(scope, id, |stored| {
            let known = stored.lineage.iter().any(|known| {
                known.session_id == entry.session_id
                    && known.role == entry.role
                    && known.for_turn == entry.for_turn
            });
            if !known {
                stored.lineage.push(entry);
            }
            Ok(())
        })
    }

    /// Whether a settled conversation is summarized before it is hidden.
    pub fn summarize_on_expiry(&self) -> bool {
        self.settings.summarize_on_expiry
    }

    /// The settled conversations about to be hidden (within `lead` of their
    /// hide time, or past it) that have no summary attempt for this
    /// settling: `(tenant, id)`, oldest settling first.
    pub fn due_for_summary(
        &self,
        lead: chrono::Duration,
        now: DateTime<Utc>,
    ) -> Vec<(String, String)> {
        let mut due: Vec<(DateTime<Utc>, String, String)> = self
            .lock()
            .values()
            .filter(|stored| stored.summary_attempted_at.is_none())
            .filter_map(|stored| {
                let settled = stored.settled_at?;
                (now >= settled + self.hide_after - lead)
                    .then(|| (settled, stored.tenant.clone(), stored.id.clone()))
            })
            .collect();
        due.sort();
        due.into_iter().map(|(_, tenant, id)| (tenant, id)).collect()
    }

    /// Record a summary attempt for `id`: its text when the Manager wrote
    /// one, or only the attempt when it could not.
    pub fn record_summary(
        &self,
        scope: Scope<'_>,
        id: &str,
        summary: Option<&str>,
        now: DateTime<Utc>,
    ) -> ServerResult<()> {
        self.update(scope, id, |stored| {
            stored.summary_attempted_at = Some(now);
            if let Some(text) = summary.map(str::trim).filter(|t| !t.is_empty()) {
                stored.summary = Some(text.to_string());
            }
            Ok(())
        })
    }

    pub fn hide_settled_after(&self) -> Duration {
        self.settings.hide_settled_after
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Stored>> {
        self.conversations.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn save(&self, stored: &Stored) -> ServerResult<()> {
        let Some(dir) = &self.settings.dir else {
            return Ok(());
        };
        write_atomically(dir, &format!("{}.json", stored.id), stored).map_err(|error| {
            ServerError::Internal(format!(
                "could not save conversation {}: {error}",
                stored.id
            ))
        })
    }

    fn summary(
        &self,
        stored: &Stored,
        waiting: &dyn Fn(&str) -> u64,
        now: DateTime<Utc>,
    ) -> ConversationSummary {
        let state = stored.state(self.hide_after, now);
        ConversationSummary {
            id: stored.id.clone(),
            title: stored.title.clone(),
            origin: stored.origin,
            origin_reason: stored.origin_reason.clone(),
            asked_by: stored.asked_by.clone(),
            mandate: stored.mandate,
            origin_event: stored.origin_event.clone(),
            split_from: stored.split_from.clone(),
            state,
            created_at: stored.created_at,
            last_activity_at: stored.last_activity(),
            settled_at: stored.settled_at,
            settle_note: stored.settle_note.clone(),
            hides_at: stored.settled_at.map(|at| at + self.hide_after),
            unread: stored
                .turns
                .iter()
                .any(|t| t.seq > stored.last_read_seq && t.author != TurnAuthor::Operator),
            turn_count: stored.turns.len() as u64,
            last_turn: stored.turns.last().map(|t| ConversationLastTurn {
                seq: t.seq,
                author: t.author,
                preview: first_chars(&t.text, PREVIEW_MAX_CHARS),
                at: t.at,
            }),
            waiting: ConversationWaiting {
                proposed_areqs: waiting(&stored.id),
                feedback_requests: 0,
            },
            summary: stored.summary.clone(),
            // The session that answered the latest Manager turn: the one the
            // conversation's next message goes to while it is in a live
            // back-and-forth (FM-AREQ27).
            current_session_id: stored
                .turns
                .iter()
                .rev()
                .find(|t| t.author == TurnAuthor::Manager)
                .and_then(|t| t.fork_session_id.clone()),
        }
    }

    /// The conversations `filter` selects: active ones by latest activity,
    /// then settled ones by latest settle, then hidden ones.
    pub fn list(
        &self,
        scope: Scope<'_>,
        filter: ListFilter,
        asked: &AskFilter,
        waiting: &dyn Fn(&str) -> u64,
        now: DateTime<Utc>,
    ) -> Vec<ConversationSummary> {
        let conversations = self.lock();
        let mut items: Vec<ConversationSummary> = conversations
            .values()
            .filter(|stored| stored.visible_to(scope) && asked.admits(stored))
            .map(|stored| self.summary(stored, waiting, now))
            .filter(|s| match filter {
                ListFilter::Visible => s.state != ConversationState::Hidden,
                ListFilter::Only(state) => s.state == state,
                ListFilter::All => true,
            })
            .collect();
        let rank = |s: &ConversationSummary| match s.state {
            ConversationState::Active => 0,
            ConversationState::Settled => 1,
            ConversationState::Hidden => 2,
        };
        items.sort_by(|a, b| {
            rank(a).cmp(&rank(b)).then_with(|| match a.state {
                ConversationState::Active => b.last_activity_at.cmp(&a.last_activity_at),
                _ => b.settled_at.cmp(&a.settled_at),
            })
        });
        items
    }

    /// One conversation with all its turns.
    pub fn get(
        &self,
        scope: Scope<'_>,
        id: &str,
        waiting: &dyn Fn(&str) -> u64,
        now: DateTime<Utc>,
    ) -> ServerResult<Conversation> {
        let conversations = self.lock();
        let stored = conversations
            .get(id)
            .filter(|stored| stored.visible_to(scope))
            .ok_or_else(|| not_found(id))?;
        Ok(Conversation {
            summary: self.summary(stored, waiting, now),
            turns: stored.turns.clone(),
        })
    }

    /// Whether the conversation exists.
    /// The operator's first message of each conversation the operator
    /// started that `scope` sees, with when it was sent (the composer's
    /// prompt history).
    /// The session that answered conversation `id`'s latest Manager turn
    /// (its summary's `current_session_id`), without building the summary:
    /// the inbox reads it for every AREQ awaiting approval on every read.
    pub fn current_session_id(&self, scope: Scope<'_>, id: &str) -> Option<String> {
        let conversations = self.lock();
        let stored = conversations.get(id).filter(|stored| stored.visible_to(scope))?;
        stored
            .turns
            .iter()
            .rev()
            .find(|t| t.author == TurnAuthor::Manager)
            .and_then(|t| t.fork_session_id.clone())
    }

    pub fn first_operator_messages(&self, scope: Scope<'_>) -> Vec<(String, DateTime<Utc>)> {
        self.lock()
            .values()
            .filter(|stored| stored.visible_to(scope))
            .filter_map(|stored| stored.turns.first())
            .filter(|turn| turn.author == TurnAuthor::Operator)
            .map(|turn| (turn.text.clone(), turn.at))
            .collect()
    }

    pub fn exists(&self, scope: Scope<'_>, id: &str) -> bool {
        self.lock().get(id).is_some_and(|stored| stored.visible_to(scope))
    }

    /// Whether conversation `id` exists in `scope` and the session
    /// `session_id` asked it: the only conversations a session's capability
    /// token reaches (`specs/REST-Service/API.md` § `POST
    /// /api/v1/manager/conversations`, "A session asks").
    pub fn asked_by(&self, scope: Scope<'_>, id: &str, session_id: &str) -> bool {
        self.lock()
            .get(id)
            .is_some_and(|stored| stored.visible_to(scope) && stored.asked_by_session(session_id))
    }

    /// Whether conversation `id` is an `agent` conversation, whose turns
    /// without a Manager author are the asker's. `None` when `scope` holds
    /// no conversation `id`.
    pub fn is_asked(&self, scope: Scope<'_>, id: &str) -> Option<bool> {
        self.lock()
            .get(id)
            .filter(|stored| stored.visible_to(scope))
            .map(|stored| stored.origin == ConversationOrigin::Agent)
    }

    /// The sessions that served a Manager turn of an `agent` conversation,
    /// in every tenant (session ids are unique). Such a session's turn waits
    /// on the asking agent, not on the operator, so its ended turn is never
    /// an inbox item (`specs/Manager-Agent.md` § Questions from the command
    /// line, "An agent asks"). The Manager serves each conversation in its
    /// own session (`crate::manager_session`), so a session in this set
    /// serves no operator conversation.
    pub fn sessions_answering_agents(&self) -> std::collections::HashSet<String> {
        self.lock()
            .values()
            .filter(|stored| stored.origin == ConversationOrigin::Agent)
            .flat_map(|stored| stored.serving_sessions().map(str::to_string))
            .collect()
    }

    /// Start a conversation whose first turn is `request.message` by `author`.
    /// An `agent` conversation is started with [`Self::create_asked`], which
    /// names its asker; here `origin: agent` and `asker` are refused.
    pub fn create(
        &self,
        tenant: &str,
        request: CreateConversationRequest,
        author: TurnAuthor,
        now: DateTime<Utc>,
    ) -> ServerResult<Conversation> {
        if request.origin == Some(ConversationOrigin::Agent) || request.asker.is_some() {
            return Err(ServerError::BadRequest(
                "an `agent` conversation is asked by a session with its capability token, or \
                 relayed by a user with `asker`"
                    .into(),
            ));
        }
        if author == TurnAuthor::Agent {
            return Err(ServerError::BadRequest(
                "an agent's question starts an `agent` conversation".into(),
            ));
        }
        self.insert(tenant, request, author, None, now)
    }

    /// Start the `agent` conversation `asked_by` asks, whose first turn is
    /// the asker's question (`specs/Manager-Agent.md` § Questions from the
    /// command line, "An agent asks"). The body's `origin` and `asker` are
    /// ignored: the caller resolved the asker from the credential (a
    /// session's token) or from `asker` (a user's relay).
    pub fn create_asked(
        &self,
        tenant: &str,
        mut request: CreateConversationRequest,
        asked_by: ConversationAskedBy,
        now: DateTime<Utc>,
    ) -> ServerResult<Conversation> {
        let asked_by = match (asked_by.session_id, asked_by.label) {
            (Some(session), None) if !session.trim().is_empty() => ConversationAskedBy {
                session_id: Some(session),
                label: None,
            },
            (None, Some(label)) => {
                let label = label.trim();
                if label.is_empty() || label.chars().count() > ASKER_LABEL_MAX_CHARS {
                    return Err(ServerError::BadRequest(format!(
                        "`asker` is a label of 1 to {ASKER_LABEL_MAX_CHARS} characters"
                    )));
                }
                ConversationAskedBy {
                    session_id: None,
                    label: Some(label.to_string()),
                }
            }
            _ => {
                return Err(ServerError::Internal(
                    "an agent conversation names exactly one asker: a session or a label".into(),
                ));
            }
        };
        if request.split_from.is_some() || request.origin_event.is_some() {
            return Err(ServerError::BadRequest(
                "an `agent` conversation takes neither `splitFrom` nor `originEvent`".into(),
            ));
        }
        request.origin = Some(ConversationOrigin::Agent);
        request.asker = None;
        self.insert(tenant, request, TurnAuthor::Agent, Some(asked_by), now)
    }

    fn insert(
        &self,
        tenant: &str,
        request: CreateConversationRequest,
        author: TurnAuthor,
        asked_by: Option<ConversationAskedBy>,
        now: DateTime<Utc>,
    ) -> ServerResult<Conversation> {
        let message = request.message.trim();
        if message.is_empty() {
            return Err(ServerError::BadRequest(
                "a conversation starts with a message".into(),
            ));
        }
        let origin = request.origin.unwrap_or(ConversationOrigin::Operator);
        match (origin, &request.split_from) {
            (ConversationOrigin::Split, None) => {
                return Err(ServerError::BadRequest(
                    "a split conversation names `splitFrom`".into(),
                ));
            }
            (ConversationOrigin::Split, Some(from)) if !self.exists(Some(tenant), from) => {
                return Err(ServerError::BadRequest(format!(
                    "`splitFrom` names no conversation: `{from}`"
                )));
            }
            (ConversationOrigin::Split, Some(_)) => {}
            (_, Some(_)) => {
                return Err(ServerError::BadRequest(
                    "`splitFrom` is only for origin `split`".into(),
                ));
            }
            (_, None) => {}
        }
        let origin_event = match request.origin_event {
            Some(_) if origin != ConversationOrigin::Event => {
                return Err(ServerError::BadRequest(
                    "`originEvent` is only for origin `event`".into(),
                ));
            }
            Some(event) if event.title.trim().is_empty() || event.kind.trim().is_empty() => {
                return Err(ServerError::BadRequest(
                    "`originEvent` names its `kind` and `title`".into(),
                ));
            }
            Some(event) => Some(ConversationOriginEvent {
                kind: event.kind.trim().to_string(),
                title: first_chars(event.title.trim(), TITLE_MAX_CHARS * 2),
                url: event.url.map(|u| u.trim().to_string()).filter(|u| !u.is_empty()),
                at: event.at,
            }),
            None => None,
        };
        let title = request
            .title
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| {
                first_chars(
                    message.lines().next().unwrap_or(message).trim(),
                    TITLE_MAX_CHARS,
                )
            });
        let stored = Stored {
            id: format!("conv_{}", uuid::Uuid::now_v7().simple()),
            tenant: tenant.to_string(),
            title,
            origin,
            origin_reason: request.origin_reason.filter(|r| !r.trim().is_empty()),
            asked_by,
            mandate: request.mandate.unwrap_or_default(),
            origin_event,
            split_from: request.split_from,
            created_at: now,
            settled_at: None,
            settle_note: None,
            summary: None,
            summary_attempted_at: None,
            // The operator has read what they wrote themselves.
            last_read_seq: u64::from(author == TurnAuthor::Operator),
            turns: vec![ConversationTurn {
                seq: 1,
                author,
                text: message.to_string(),
                at: now,
                fork_session_id: None,
            }],
            lineage: Vec::new(),
        };
        self.save(&stored)?;
        let conversation = Conversation {
            summary: self.summary(&stored, &|_| 0, now),
            turns: stored.turns.clone(),
        };
        self.lock().insert(stored.id.clone(), stored);
        self.changed();
        Ok(conversation)
    }

    fn update<T>(
        &self,
        scope: Scope<'_>,
        id: &str,
        change: impl FnOnce(&mut Stored) -> ServerResult<T>,
    ) -> ServerResult<T> {
        let mut conversations = self.lock();
        let stored = conversations
            .get_mut(id)
            .filter(|stored| stored.visible_to(scope))
            .ok_or_else(|| not_found(id))?;
        let mut updated = stored.clone();
        let result = change(&mut updated)?;
        self.save(&updated)?;
        *stored = updated;
        drop(conversations);
        self.changed();
        Ok(result)
    }

    /// Append a turn. A turn in a settled or hidden conversation makes it
    /// active again (`FM-AREQ46`); an operator's turn marks everything
    /// before it read.
    pub fn post_turn(
        &self,
        scope: Scope<'_>,
        id: &str,
        author: TurnAuthor,
        text: &str,
        fork_session_id: Option<String>,
        now: DateTime<Utc>,
    ) -> ServerResult<ConversationTurn> {
        let text = text.trim();
        if text.is_empty() {
            return Err(ServerError::BadRequest("a turn has text".into()));
        }
        self.update(scope, id, |stored| {
            let turn = ConversationTurn {
                seq: stored.turns.len() as u64 + 1,
                author,
                text: text.to_string(),
                at: now,
                fork_session_id,
            };
            if let (TurnAuthor::Manager, Some(session)) = (author, &turn.fork_session_id) {
                stored.record_reply_lineage(session, turn.seq, now);
            }
            stored.turns.push(turn.clone());
            stored.settled_at = None;
            stored.settle_note = None;
            if author == TurnAuthor::Operator {
                stored.last_read_seq = turn.seq;
            }
            Ok(turn)
        })
    }

    /// Settle a conversation, unless something in it still waits on the
    /// operator (`waiting_on_operator`, by key), which is a `409` naming it.
    pub fn settle(
        &self,
        scope: Scope<'_>,
        id: &str,
        note: Option<String>,
        waiting_on_operator: &[String],
        now: DateTime<Utc>,
    ) -> ServerResult<()> {
        if !waiting_on_operator.is_empty() {
            if !self.exists(scope, id) {
                return Err(not_found(id));
            }
            return Err(ServerError::Conflict(format!(
                "conversation `{id}` still has proposed AREQs waiting on the operator: {}",
                waiting_on_operator.join(", ")
            )));
        }
        self.update(scope, id, |stored| {
            if stored.settled_at.is_none() {
                stored.settled_at = Some(now);
                // A new settling is summarized anew (FM-AREQ48).
                stored.summary_attempted_at = None;
            }
            stored.settle_note = note.filter(|n| !n.trim().is_empty());
            Ok(())
        })
    }

    pub fn reopen(&self, scope: Scope<'_>, id: &str) -> ServerResult<()> {
        self.update(scope, id, |stored| {
            stored.settled_at = None;
            stored.settle_note = None;
            Ok(())
        })
    }

    /// Mark the turns up to `seq` (default: the last) read.
    pub fn mark_read(&self, scope: Scope<'_>, id: &str, seq: Option<u64>) -> ServerResult<()> {
        self.update(scope, id, |stored| {
            let last = stored.turns.len() as u64;
            let seq = seq.unwrap_or(last);
            if seq > last {
                return Err(ServerError::BadRequest(format!(
                    "turn {seq} does not exist (last is {last})"
                )));
            }
            stored.last_read_seq = stored.last_read_seq.max(seq);
            Ok(())
        })
    }

    pub fn rename(&self, scope: Scope<'_>, id: &str, title: &str) -> ServerResult<()> {
        let title = title.trim();
        if title.is_empty() {
            return Err(ServerError::BadRequest("a title cannot be empty".into()));
        }
        self.update(scope, id, |stored| {
            stored.title = title.to_string();
            Ok(())
        })
    }

    /// The turns, oldest first: after `after_seq`, at or after `since`, and
    /// only the last `last` of those.
    pub fn turns(
        &self,
        scope: Scope<'_>,
        id: &str,
        last: Option<usize>,
        since: Option<DateTime<Utc>>,
        after_seq: Option<u64>,
    ) -> ServerResult<Vec<ConversationTurn>> {
        let conversations = self.lock();
        let stored = conversations
            .get(id)
            .filter(|stored| stored.visible_to(scope))
            .ok_or_else(|| not_found(id))?;
        let selected: Vec<ConversationTurn> = stored
            .turns
            .iter()
            .filter(|t| after_seq.is_none_or(|after| t.seq > after))
            .filter(|t| since.is_none_or(|since| t.at >= since))
            .cloned()
            .collect();
        let skip = last.map_or(0, |n| selected.len().saturating_sub(n));
        Ok(selected.into_iter().skip(skip).collect())
    }
}

fn write_atomically(dir: &Path, name: &str, value: &impl Serialize) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let bytes = serde_json::to_vec_pretty(value).map_err(std::io::Error::other)?;
    let tmp = dir.join(format!(".{name}.tmp"));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, dir.join(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEFAULT_TENANT: &str = "00000000-0000-0000-0000-000000000000";

    fn at(minutes: i64) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-11-18T09:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
            + chrono::Duration::minutes(minutes)
    }

    fn create(store: &ConversationStore, message: &str, now: DateTime<Utc>) -> String {
        store
            .create(
                DEFAULT_TENANT,
                CreateConversationRequest {
                    message: message.into(),
                    title: None,
                    origin: None,
                    split_from: None,
                    origin_reason: None,
                    origin_event: None,
                    mandate: None,
                    asker: None,
                },
                TurnAuthor::Operator,
                now,
            )
            .unwrap()
            .summary
            .id
    }

    fn store(dir: Option<PathBuf>) -> ConversationStore {
        ConversationStore::open(ConversationSettings {
            dir,
            hide_settled_after: Duration::from_secs(3 * 24 * 3600),
            summarize_on_expiry: false,
        })
    }

    #[test]
    fn a_settled_conversation_is_due_for_a_summary_just_before_it_hides() {
        let store = store(None);
        let id = create(&store, "summarize me", at(0));
        let lead = chrono::Duration::hours(1);
        let three_days = 3 * 24 * 60;
        // Active: never due.
        assert!(store.due_for_summary(lead, at(three_days + 10)).is_empty());
        store.settle(None, &id, None, &[], at(0)).unwrap();
        // Hidden at three days; due from an hour before.
        assert!(store.due_for_summary(lead, at(three_days - 61)).is_empty());
        assert_eq!(
            store.due_for_summary(lead, at(three_days - 30)),
            vec![(DEFAULT_TENANT.to_string(), id.clone())]
        );
        // Summarized once per settling.
        store
            .record_summary(
                None,
                &id,
                Some("What was asked and decided."),
                at(three_days - 30),
            )
            .unwrap();
        assert!(store.due_for_summary(lead, at(three_days)).is_empty());
        let read = store.get(None, &id, &|_| 0, at(three_days)).unwrap();
        assert_eq!(
            read.summary.summary.as_deref(),
            Some("What was asked and decided.")
        );
        // An attempt that wrote nothing is not retried either.
        let other = create(&store, "nothing to say", at(0));
        store.settle(None, &other, None, &[], at(0)).unwrap();
        store.record_summary(None, &other, None, at(three_days - 30)).unwrap();
        assert!(store.due_for_summary(lead, at(three_days)).is_empty());
        // Reopened and settled again: due again for the new settling.
        store.reopen(None, &id).unwrap();
        store.settle(None, &id, None, &[], at(three_days + 5)).unwrap();
        assert!(store.due_for_summary(lead, at(three_days + 6)).is_empty());
        assert_eq!(store.due_for_summary(lead, at(2 * three_days)).len(), 1);
    }

    #[test]
    fn prompt_history_lists_only_the_callers_tenants_operator_messages() {
        let store = store(None);
        let request = |message: &str| CreateConversationRequest {
            message: message.into(),
            title: None,
            origin: None,
            split_from: None,
            origin_reason: None,
            origin_event: None,
            mandate: None,
            asker: None,
        };
        store.create("org-a", request("mine"), TurnAuthor::Operator, at(0)).unwrap();
        store.create("org-b", request("theirs"), TurnAuthor::Operator, at(1)).unwrap();
        // A conversation the Manager started is no operator prompt.
        store
            .create(
                "org-a",
                request("from the manager"),
                TurnAuthor::Manager,
                at(2),
            )
            .unwrap();

        let mine: Vec<String> = store
            .first_operator_messages(Some("org-a"))
            .into_iter()
            .map(|(t, _)| t)
            .collect();
        assert_eq!(mine, ["mine"]);
        let theirs: Vec<String> = store
            .first_operator_messages(Some("org-b"))
            .into_iter()
            .map(|(t, _)| t)
            .collect();
        assert_eq!(theirs, ["theirs"]);
        assert!(store.first_operator_messages(Some("org-c")).is_empty());
    }

    #[test]
    fn manager_conversation_settle_sinks_hides_and_reopens() {
        let store = store(None);
        let a = create(&store, "First\nsecond line", at(0));
        let b = create(&store, "Other topic", at(1));
        store.post_turn(None, &a, TurnAuthor::Manager, "reply", None, at(2)).unwrap();

        let visible = store.list(
            None,
            ListFilter::Visible,
            &AskFilter::NotAsked,
            &|_| 0,
            at(3),
        );
        assert_eq!(
            visible.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            vec![&a, &b]
        );
        assert_eq!(visible[0].title, "First");
        assert!(visible[0].unread, "a Manager turn is unread");
        assert!(!visible[1].unread, "the operator's own turn is read");

        // Settling sinks it below the active ones.
        store.settle(None, &a, Some("done".into()), &[], at(4)).unwrap();
        let visible = store.list(
            None,
            ListFilter::Visible,
            &AskFilter::NotAsked,
            &|_| 0,
            at(5),
        );
        assert_eq!(visible[0].id, b);
        assert_eq!(visible[1].state, ConversationState::Settled);
        assert_eq!(visible[1].hides_at, Some(at(4) + chrono::Duration::days(3)));

        // After the hide delay it leaves the tree but not the history.
        let later = at(4) + chrono::Duration::days(3);
        assert_eq!(
            store
                .list(
                    None,
                    ListFilter::Visible,
                    &AskFilter::NotAsked,
                    &|_| 0,
                    later
                )
                .len(),
            1
        );
        let hidden = store.list(
            None,
            ListFilter::Only(ConversationState::Hidden),
            &AskFilter::NotAsked,
            &|_| 0,
            later,
        );
        assert_eq!(hidden[0].id, a);
        assert_eq!(store.get(None, &a, &|_| 0, later).unwrap().turns.len(), 2);

        // A new message reopens it.
        store
            .post_turn(
                None,
                &a,
                TurnAuthor::Operator,
                "one more thing",
                None,
                later,
            )
            .unwrap();
        let reopened = store.get(None, &a, &|_| 0, later).unwrap();
        assert_eq!(reopened.summary.state, ConversationState::Active);
        assert!(reopened.summary.settle_note.is_none());
    }

    #[test]
    fn an_event_conversation_keeps_its_origin_event_and_others_refuse_one() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(Some(dir.path().to_path_buf()));
        let event = ConversationOriginEvent {
            kind: " release-gate ".into(),
            title: "Release gate failed on macOS · 0.6.17".into(),
            url: Some("https://ci.example.test/run/1".into()),
            at: Some(at(1)),
        };
        let request = |origin, origin_event| CreateConversationRequest {
            message: "The gate failed.".into(),
            title: None,
            origin: Some(origin),
            split_from: None,
            origin_reason: Some("The release gate failed.".into()),
            origin_event,
            mandate: None,
            asker: None,
        };
        let created = store
            .create(
                DEFAULT_TENANT,
                request(ConversationOrigin::Event, Some(event.clone())),
                TurnAuthor::Manager,
                at(0),
            )
            .unwrap();
        let kept = created.summary.origin_event.clone().unwrap();
        assert_eq!(kept.kind, "release-gate");
        assert_eq!(kept.url.as_deref(), Some("https://ci.example.test/run/1"));
        // It survives a restart, and the wire form is camelCase `originEvent`.
        let reopened = ConversationStore::open(ConversationSettings {
            dir: Some(dir.path().to_path_buf()),
            ..ConversationSettings::default()
        });
        let read = reopened.get(None, &created.summary.id, &|_| 0, at(2)).unwrap();
        assert_eq!(read.summary.origin_event, Some(kept));
        let json = serde_json::to_value(&read).unwrap();
        assert_eq!(
            json["originEvent"]["title"],
            "Release gate failed on macOS · 0.6.17"
        );

        assert!(matches!(
            store.create(
                DEFAULT_TENANT,
                request(ConversationOrigin::Schedule, Some(event.clone())),
                TurnAuthor::Manager,
                at(0)
            ),
            Err(ServerError::BadRequest(_))
        ));
        let untitled = ConversationOriginEvent {
            title: " ".into(),
            ..event
        };
        assert!(matches!(
            store.create(
                DEFAULT_TENANT,
                request(ConversationOrigin::Event, Some(untitled)),
                TurnAuthor::Manager,
                at(0)
            ),
            Err(ServerError::BadRequest(_))
        ));
    }

    #[test]
    fn settle_is_refused_while_a_proposed_areq_waits() {
        let store = store(None);
        let a = create(&store, "x", at(0));
        let error = store.settle(None, &a, None, &["proposal:p".to_string()], at(1)).unwrap_err();
        assert!(matches!(error, ServerError::Conflict(message) if message.contains("proposal:p")));
        assert_eq!(
            store.get(None, &a, &|_| 1, at(1)).unwrap().summary.waiting.proposed_areqs,
            1
        );
        assert!(matches!(
            store.settle(None, "conv_missing", None, &["k".into()], at(1)),
            Err(ServerError::NotFound(_))
        ));
    }

    #[test]
    fn split_conversations_name_an_existing_parent() {
        let store = store(None);
        let parent = create(&store, "parent", at(0));
        let request = |split_from: Option<String>| CreateConversationRequest {
            message: "child".into(),
            title: Some("Child".into()),
            origin: Some(ConversationOrigin::Split),
            split_from,
            origin_reason: None,
            origin_event: None,
            mandate: None,
            asker: None,
        };
        assert!(store.create(DEFAULT_TENANT, request(None), TurnAuthor::Manager, at(1)).is_err());
        assert!(
            store
                .create(
                    DEFAULT_TENANT,
                    request(Some("conv_nope".into())),
                    TurnAuthor::Manager,
                    at(1)
                )
                .is_err()
        );
        let child = store
            .create(
                DEFAULT_TENANT,
                request(Some(parent.clone())),
                TurnAuthor::Manager,
                at(1),
            )
            .unwrap();
        assert_eq!(child.summary.split_from.as_deref(), Some(parent.as_str()));
        assert!(
            child.summary.unread,
            "a Manager-started conversation is unread"
        );
    }

    #[test]
    fn turns_filter_by_seq_time_and_count_and_mark_read_is_bounded() {
        let store = store(None);
        let a = create(&store, "1", at(0));
        for n in 2..=5 {
            store
                .post_turn(
                    None,
                    &a,
                    TurnAuthor::Manager,
                    &n.to_string(),
                    Some(format!("ses-{n}")),
                    at(n),
                )
                .unwrap();
        }
        let seqs =
            |turns: Vec<ConversationTurn>| turns.into_iter().map(|t| t.seq).collect::<Vec<_>>();
        assert_eq!(
            seqs(store.turns(None, &a, Some(2), None, None).unwrap()),
            vec![4, 5]
        );
        assert_eq!(
            seqs(store.turns(None, &a, None, Some(at(4)), None).unwrap()),
            vec![4, 5]
        );
        assert_eq!(
            seqs(store.turns(None, &a, None, None, Some(3)).unwrap()),
            vec![4, 5]
        );
        assert!(store.mark_read(None, &a, Some(9)).is_err());
        store.mark_read(None, &a, None).unwrap();
        assert!(!store.get(None, &a, &|_| 0, at(6)).unwrap().summary.unread);
    }

    #[test]
    fn conversations_survive_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let first = store(Some(dir.path().to_path_buf()));
        let a = create(&first, "persist me", at(0));
        first.settle(None, &a, None, &[], at(1)).unwrap();
        std::fs::write(dir.path().join("junk.json"), "{").unwrap();
        let second = store(Some(dir.path().to_path_buf()));
        let restored = second.get(None, &a, &|_| 0, at(2)).unwrap();
        assert_eq!(restored.summary.state, ConversationState::Settled);
        assert_eq!(restored.turns[0].text, "persist me");
        assert_eq!(
            second.list(None, ListFilter::All, &AskFilter::NotAsked, &|_| 0, at(2)).len(),
            1
        );
    }

    /// A conversation belongs to the tenant that created it: another tenant
    /// cannot list, read, change or split it, and a file stored before the
    /// registry was tenant-scoped belongs to the default tenant.
    #[test]
    fn a_conversation_belongs_to_its_tenant() {
        let store = ConversationStore::open(ConversationSettings::default());
        let request = |message: &str| CreateConversationRequest {
            message: message.into(),
            title: None,
            origin: None,
            split_from: None,
            origin_reason: None,
            origin_event: None,
            mandate: None,
            asker: None,
        };
        let a = "11111111-1111-1111-1111-111111111111";
        let b = "22222222-2222-2222-2222-222222222222";
        let id = store
            .create(a, request("mine"), TurnAuthor::Operator, at(0))
            .unwrap()
            .summary
            .id;
        assert!(store.get(Some(a), &id, &|_| 0, at(1)).is_ok());
        assert!(store.get(None, &id, &|_| 0, at(1)).is_ok());
        assert!(store.get(Some(b), &id, &|_| 0, at(1)).is_err());
        assert!(
            store
                .list(
                    Some(b),
                    ListFilter::All,
                    &AskFilter::NotAsked,
                    &|_| 0,
                    at(1)
                )
                .is_empty()
        );
        assert_eq!(
            store
                .list(
                    Some(a),
                    ListFilter::All,
                    &AskFilter::NotAsked,
                    &|_| 0,
                    at(1)
                )
                .len(),
            1
        );
        assert!(store.turns(Some(b), &id, None, None, None).is_err());
        assert!(store.post_turn(Some(b), &id, TurnAuthor::Operator, "x", None, at(2)).is_err());
        assert!(store.settle(Some(b), &id, None, &[], at(2)).is_err());
        assert!(store.settle(Some(b), &id, None, &["k".into()], at(2)).is_err());
        assert!(store.reopen(Some(b), &id).is_err());
        assert!(store.mark_read(Some(b), &id, None).is_err());
        assert!(store.rename(Some(b), &id, "t").is_err());
        let mut split = request("split");
        split.origin = Some(ConversationOrigin::Split);
        split.split_from = Some(id.clone());
        assert!(store.create(b, split, TurnAuthor::Operator, at(3)).is_err());
        assert_eq!(
            store.get(Some(a), &id, &|_| 0, at(4)).unwrap().turns.len(),
            1
        );

        // A file from before tenant scoping has no tenant: the default one.
        let dir = tempfile::tempdir().unwrap();
        let legacy = format!("conv_{}", "0".repeat(32));
        let mut json = serde_json::to_value(Stored {
            id: legacy.clone(),
            tenant: String::new(),
            title: "old".into(),
            origin: ConversationOrigin::Operator,
            origin_reason: None,
            asked_by: None,
            mandate: ConversationMandate::Answer,
            origin_event: None,
            split_from: None,
            created_at: at(0),
            settled_at: None,
            settle_note: None,
            summary: None,
            summary_attempted_at: None,
            last_read_seq: 0,
            turns: vec![],
            lineage: Vec::new(),
        })
        .unwrap();
        json.as_object_mut().unwrap().remove("tenant");
        std::fs::write(dir.path().join(format!("{legacy}.json")), json.to_string()).unwrap();
        let store = ConversationStore::open(ConversationSettings {
            dir: Some(dir.path().to_path_buf()),
            ..Default::default()
        });
        assert!(store.get(Some(DEFAULT_TENANT), &legacy, &|_| 0, at(1)).is_ok());
        assert!(store.get(Some(a), &legacy, &|_| 0, at(1)).is_err());
    }

    /// An agent's question (`specs/Manager-Agent.md` FM-AREQ56) is an
    /// `agent` conversation naming its asker: left out of the default list,
    /// listed by `origin=agent` and by its asking session, reachable by that
    /// session alone, and the sessions that answered it are known so the
    /// inbox can leave their ended turns out. The ordinary `create` refuses
    /// to make one.
    #[test]
    fn an_agent_conversation_names_its_asker_and_is_listed_only_when_asked_for() {
        let store = store(None);
        let operator = create(&store, "the operator's", at(0));
        let request = |message: &str| CreateConversationRequest {
            message: message.into(),
            title: None,
            origin: Some(ConversationOrigin::Operator),
            split_from: None,
            origin_reason: None,
            origin_event: None,
            mandate: None,
            asker: Some("ignored".into()),
        };
        let by_session = |session: &str| ConversationAskedBy {
            session_id: Some(session.into()),
            label: None,
        };
        let asked = store
            .create_asked(DEFAULT_TENANT, request("why?"), by_session("ses-a"), at(1))
            .unwrap();
        assert_eq!(asked.summary.origin, ConversationOrigin::Agent);
        assert_eq!(asked.summary.asked_by, Some(by_session("ses-a")));
        assert_eq!(asked.summary.mandate, ConversationMandate::Answer);
        assert_eq!(asked.turns[0].author, TurnAuthor::Agent);
        let relayed = store
            .create_asked(
                DEFAULT_TENANT,
                request("relayed"),
                ConversationAskedBy {
                    session_id: None,
                    label: Some("  fleet-ask  ".into()),
                },
                at(2),
            )
            .unwrap();
        assert_eq!(
            relayed.summary.asked_by.and_then(|asker| asker.label).as_deref(),
            Some("fleet-ask")
        );

        let ids = |filter: &AskFilter| {
            store
                .list(None, ListFilter::All, filter, &|_| 0, at(3))
                .into_iter()
                .map(|summary| summary.id)
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&AskFilter::NotAsked), vec![operator.clone()]);
        assert_eq!(
            ids(&AskFilter::Asked),
            vec![relayed.summary.id.clone(), asked.summary.id.clone()]
        );
        assert_eq!(
            ids(&AskFilter::AskedBy("ses-a".into())),
            vec![asked.summary.id.clone()]
        );
        assert!(ids(&AskFilter::AskedBy("ses-b".into())).is_empty());

        assert!(store.asked_by(None, &asked.summary.id, "ses-a"));
        assert!(!store.asked_by(None, &asked.summary.id, "ses-b"));
        assert!(!store.asked_by(None, &operator, "ses-a"));
        assert!(!store.asked_by(Some("another-tenant"), &asked.summary.id, "ses-a"));
        assert_eq!(store.is_asked(None, &asked.summary.id), Some(true));
        assert_eq!(store.is_asked(None, &operator), Some(false));

        // The sessions that answered an agent conversation, and only those.
        store
            .post_turn(
                None,
                &asked.summary.id,
                TurnAuthor::Manager,
                "because",
                Some("fork-a".into()),
                at(4),
            )
            .unwrap();
        store
            .post_turn(
                None,
                &operator,
                TurnAuthor::Manager,
                "hello",
                Some("fork-o".into()),
                at(4),
            )
            .unwrap();
        let answering = store.sessions_answering_agents();
        assert!(answering.contains("fork-a"), "{answering:?}");
        assert!(!answering.contains("fork-o"), "{answering:?}");
        // The reply's lineage names the agent's question as the turn it serves.
        let (_, lineage) = store.stream_view(None, &asked.summary.id).unwrap();
        assert_eq!(lineage[0].for_turn, 1);

        // An agent conversation is made only with its asker.
        let mut claimed = request("claims to be an agent");
        claimed.asker = None;
        claimed.origin = Some(ConversationOrigin::Agent);
        assert!(store.create(DEFAULT_TENANT, claimed, TurnAuthor::Operator, at(5)).is_err());
        assert!(
            store
                .create(
                    DEFAULT_TENANT,
                    request("relay"),
                    TurnAuthor::Operator,
                    at(5)
                )
                .is_err()
        );
        assert!(
            store
                .create_asked(
                    DEFAULT_TENANT,
                    request("empty label"),
                    ConversationAskedBy {
                        session_id: None,
                        label: Some(" ".into())
                    },
                    at(5),
                )
                .is_err()
        );
    }
}
