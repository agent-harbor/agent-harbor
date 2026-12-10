// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The server's index of recorded sessions (`specs/Fleet-Session-Archive.md`
//! §4 "Index"; milestone FSA5).
//!
//! A recorded session, live or imported, has one entry in the encrypted chat
//! history store: a `chat_sessions` row of kind `coding` whose sealed payload
//! holds the session's whole content as turns. It carries the session's
//! tenant (`org_id`, migration `20261028000100_chat_history_session_index`),
//! and every function here names the tenant it reads or writes. This store
//! keeps no search index beside the row (SDS30): a search here verifies the
//! tenant's most recent entries, and the file-backed stores search through
//! FTS5 (`crate::history::fts_session_index`).
//!
//! This module stores, searches and excerpts entries. What goes into an entry
//! (which events, how a tool call is rendered, which metadata a recording
//! states) is decided by the server that reads the recordings
//! (`ah-rest-server` `session_index`); this module bounds it
//! ([`SESSION_INDEX_MAX_TEXT_BYTES`] and the per-kind limits of
//! [`IndexedTurnKind::max_chars`]) so an entry stays under the store's
//! payload bound ([`MAX_UNCOMPRESSED_PAYLOAD_BYTES`]).
//!
//! # Entry layout
//!
//! Turn 0 is the session's metadata ([`IndexedTurnKind::Metadata`]), turn 1
//! the pull requests the session is linked to
//! ([`IndexedTurnKind::LinkedPullRequest`]), turn 2 every URL found anywhere in
//! the session ([`IndexedTurnKind::Urls`], including URLs in text that was
//! truncated away), and turns 3 onwards the session's events in recording
//! order. The kind of every turn is kept in the payload
//! (`index_turn_kinds`, one character per turn), because ranking depends on
//! it. The newest recording event an entry holds is kept as well
//! (`index_last_event_idx`), so an append never indexes an event twice.
//!
//! # Every query runs on the caller's connection
//!
//! The functions take a connection, normally the request's signed tenant
//! transaction (`Database::begin_tenant_tx`): on hosted PostgreSQL both tables
//! are under forced row-level security keyed by `org_id`. SQL is written once
//! with `?` placeholders and passed through [`crate::dialect::portable_conn`].
//!
//! # Ranking
//!
//! A session matches a query when the whole query (case-insensitive, runs of
//! whitespace equal) occurs in one of its turns or its title (a *phrase*
//! match), when one turn contains every query word, or, weakest, when every
//! query word occurs somewhere in the session. Each match is classified by
//! where it was found ([`MatchTier`]): in what the session *created* (the
//! input of a call that opened a pull request, or the pull request the session
//! is linked to), in what it *authored* (messages, thinking, tool inputs,
//! metadata), or in what it only *observed* (tool output, logs, the URL
//! list). The best match decides the rank: tier first, a phrase before words,
//! then how often the query occurs in turns of that tier, then the most
//! recently updated session. So the session that created a pull request ranks
//! ahead of sessions that merely listed it.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use sqlx::Row;

use super::*;
use crate::dialect::portable_conn;
use crate::history::segments::ClassMask;

/// The `profile_name` of every session-index entry, as the coding sessions
/// [`EncryptedChatHistoryStore::index_coding_session`] writes have.
pub const SESSION_INDEX_PROFILE: &str = "coding";

/// The `session_kind` of every session-index entry: its row's column and the
/// kind its blobs are sealed under (`seal_entry`).
const SESSION_INDEX_KIND: SessionKind = SessionKind::Coding;

/// The most text one entry holds (bytes of turn content). Events past it are
/// counted as indexed but leave no text; the entry is marked truncated.
pub const SESSION_INDEX_MAX_TEXT_BYTES: usize = 16 * 1024 * 1024;

/// The most URLs the URL turn of one entry lists.
pub const SESSION_INDEX_MAX_URLS: usize = 4_096;

/// The most candidate sessions one search ranks (the SDS8 store decrypts and
/// verifies the tenant's most recently updated entries; the index stores read
/// their classes from the index); a search with more candidates ranks the
/// most recently updated ones and says it was truncated.
pub const SESSION_SEARCH_MAX_CANDIDATES: usize = 2_000;

/// The sessions a query without a single indexable word (only stop words or
/// one-letter words) scans, most recently updated first.
pub const SESSION_SEARCH_SCAN_WITHOUT_TOKENS: usize = 500;

/// Characters of context on each side of a match in a snippet.
const SNIPPET_CHARS: usize = 200;

/// The most index rows one transaction of a rebuild in batches writes
/// (Fleet-Session-Archive.md §4 "How a rebuild writes"): the FTS5 store's
/// segment rows (`crate::history::fts_session_index`). In transactions of
/// this size SQLite's one writer is free again after each of them (tens of
/// milliseconds on a fast disk). An entry of this store is one row
/// ([`EncryptedChatHistoryStore::replace_session_index_in_batches`]).
pub const SESSION_INDEX_WRITE_BATCH_ROWS: usize = 1_000;

/// The recording sequence an entry row carries while a rebuild in batches is
/// writing it: older than any recording (whose sequences start at 0), so a
/// replacement that stops part-way is rebuilt by the next catch-up.
pub const PENDING_SOURCE_SEQ: i64 = -1;

/// The turn holding the session's metadata.
pub const METADATA_TURN: u32 = 0;
/// The turn listing the pull requests the session is linked to.
pub const LINKED_PULL_REQUEST_TURN: u32 = 1;
/// The turn listing every URL found in the session.
pub const URLS_TURN: u32 = 2;
/// The first turn that holds an event.
pub const FIRST_EVENT_TURN: u32 = 3;

const URLS_HEADER: &str = "URLs found in this session:";
const LINKED_PULL_REQUESTS_HEADER: &str = "Pull requests this session is linked to:";

/// Payload metadata keys of an entry.
mod keys {
    pub const SESSION_KIND: &str = "session_kind";
    pub const TASK_ID: &str = "task_id";
    pub const WORKING_DIR: &str = "working_dir";
    pub const AHR_PATH: &str = "ahr_path";
    pub const TURN_KINDS: &str = "index_turn_kinds";
    pub const LAST_EVENT_IDX: &str = "index_last_event_idx";
    pub const TEXT_BYTES: &str = "index_text_bytes";
    pub const TRUNCATED: &str = "index_truncated";
    pub const AGENT_VERSION: &str = "agent_version";
    pub const REPOSITORY: &str = "repository";
    pub const BRANCH: &str = "branch";
    pub const ORIGIN_NODE: &str = "origin_node";
    pub const ORIGIN_HOST: &str = "origin_host";
    pub const NATIVE_SESSION_ID: &str = "native_session_id";
    pub const NATIVE_PATH: &str = "native_path";
    /// Written by entries built before FSA10, which marked an imported
    /// session; no longer read, and removed whenever such an entry is
    /// written again. Provenance is the origin and native fields above.
    pub const RETIRED_IMPORTED: &str = "imported";
}

/// What one turn of an entry holds. Its one-letter code is what the payload
/// stores (`index_turn_kinds`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IndexedTurnKind {
    /// The session's metadata (title, agent, model, cwd, repository, branch,
    /// origin).
    Metadata,
    /// The pull requests the session is linked to (a Claude Code `pr-link`).
    LinkedPullRequest,
    /// Every URL found anywhere in the session.
    Urls,
    /// A user message.
    UserMessage,
    /// An assistant message.
    AssistantMessage,
    /// Assistant thinking.
    Thinking,
    /// A tool call: its tool name and input.
    ToolCall,
    /// A tool call that opens a pull request (`gh pr create`, a POST to a
    /// repository's `pulls`, a `create_pull_request` tool).
    PullRequestCall,
    /// A tool's output.
    ToolResult,
    /// A log line, an error, or a native record the import carried raw.
    Log,
}

impl IndexedTurnKind {
    /// The one-letter code stored in `index_turn_kinds`.
    pub const fn code(self) -> char {
        match self {
            Self::Metadata => 'm',
            Self::LinkedPullRequest => 'P',
            Self::Urls => 'U',
            Self::UserMessage => 'u',
            Self::AssistantMessage => 'a',
            Self::Thinking => 't',
            Self::ToolCall => 'c',
            Self::PullRequestCall => 'p',
            Self::ToolResult => 'r',
            Self::Log => 'l',
        }
    }

    /// The kind a code stands for.
    pub const fn from_code(code: char) -> Option<Self> {
        Some(match code {
            'm' => Self::Metadata,
            'P' => Self::LinkedPullRequest,
            'U' => Self::Urls,
            'u' => Self::UserMessage,
            'a' => Self::AssistantMessage,
            't' => Self::Thinking,
            'c' => Self::ToolCall,
            'p' => Self::PullRequestCall,
            'r' => Self::ToolResult,
            'l' => Self::Log,
            _ => return None,
        })
    }

    /// Where a match in a turn of this kind ranks.
    pub const fn tier(self) -> MatchTier {
        match self {
            Self::PullRequestCall | Self::LinkedPullRequest => MatchTier::Created,
            Self::Metadata
            | Self::UserMessage
            | Self::AssistantMessage
            | Self::Thinking
            | Self::ToolCall => MatchTier::Authored,
            Self::Urls | Self::ToolResult | Self::Log => MatchTier::Observed,
        }
    }

    /// The chat role the turn is stored with, for readers of the chat history
    /// that know nothing of kinds.
    pub const fn role(self) -> ChatRole {
        match self {
            Self::UserMessage => ChatRole::User,
            Self::AssistantMessage | Self::Thinking | Self::ToolCall | Self::PullRequestCall => {
                ChatRole::Assistant
            }
            Self::ToolResult => ChatRole::Tool,
            Self::Metadata | Self::LinkedPullRequest | Self::Urls | Self::Log => ChatRole::System,
        }
    }

    /// The most characters a turn of this kind keeps. Tool output keeps its
    /// head and its tail ([`truncate_middle`]), everything else its head.
    pub const fn max_chars(self) -> usize {
        match self {
            Self::Metadata | Self::LinkedPullRequest => 16 * 1024,
            Self::Urls => 1024 * 1024,
            Self::UserMessage | Self::AssistantMessage | Self::Thinking => 32 * 1024,
            Self::ToolCall | Self::PullRequestCall => 32 * 1024,
            Self::ToolResult => 3 * 1024,
            Self::Log => 2 * 1024,
        }
    }

    /// A label for people (`ah session show --around`).
    pub const fn label(self) -> &'static str {
        match self {
            Self::Metadata => "metadata",
            Self::LinkedPullRequest => "linked pull request",
            Self::Urls => "urls",
            Self::UserMessage => "user",
            Self::AssistantMessage => "assistant",
            Self::Thinking => "thinking",
            Self::ToolCall => "tool call",
            Self::PullRequestCall => "tool call (creates a pull request)",
            Self::ToolResult => "tool result",
            Self::Log => "log",
        }
    }
}

/// Where a match was found, from weakest to strongest (see the module docs).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchTier {
    /// Every query word occurs in the session, but no turn holds them all.
    Scattered = 0,
    /// Tool output, logs, raw records, the URL list.
    Observed = 1,
    /// Messages, thinking, tool inputs, metadata, the title.
    Authored = 2,
    /// A call that opened a pull request, or the session's linked pull request.
    Created = 3,
}

/// What an entry says about its session. Every field but `title`, `agent`
/// and the times is optional, and an append merges what it states
/// ([`Self::merge_from`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionIndexMetadata {
    pub title: String,
    /// The agent that ran the session (`claude-code`, `codex`, …); the row's
    /// `provider`.
    pub agent: String,
    pub agent_version: Option<String>,
    pub model: Option<String>,
    pub working_directory: Option<String>,
    pub repository: Option<String>,
    pub branch: Option<String>,
    /// The executor the session ran on or was imported from.
    pub origin_node: Option<String>,
    /// That machine's host name.
    pub origin_host: Option<String>,
    /// The session's id in its agent's own store, where its provenance
    /// states one (an imported session's).
    pub native_session_id: Option<String>,
    /// The session's file or store path on its machine, where its provenance
    /// states one.
    pub native_path: Option<String>,
    pub task_id: Option<String>,
    /// The server's recording of the session.
    pub ahr_path: Option<String>,
    /// When the session started (RFC 3339).
    pub created_at: String,
    /// The latest activity the entry knows of (RFC 3339).
    pub updated_at: String,
    /// The pull requests the session is linked to.
    pub pull_requests: Vec<String>,
}

impl SessionIndexMetadata {
    /// Take every value `newer` states. The title and agent change only to a
    /// non-empty value, the start only to an earlier time, the update only to
    /// a later one; linked pull requests accumulate.
    pub fn merge_from(&mut self, newer: &Self) {
        fn take(slot: &mut Option<String>, value: &Option<String>) {
            if let Some(value) = value.as_ref().filter(|v| !v.trim().is_empty()) {
                *slot = Some(value.clone());
            }
        }
        if !newer.title.trim().is_empty() {
            self.title = newer.title.clone();
        }
        if !newer.agent.trim().is_empty() {
            self.agent = newer.agent.clone();
        }
        take(&mut self.agent_version, &newer.agent_version);
        take(&mut self.model, &newer.model);
        take(&mut self.working_directory, &newer.working_directory);
        take(&mut self.repository, &newer.repository);
        take(&mut self.branch, &newer.branch);
        take(&mut self.origin_node, &newer.origin_node);
        take(&mut self.origin_host, &newer.origin_host);
        take(&mut self.native_session_id, &newer.native_session_id);
        take(&mut self.native_path, &newer.native_path);
        take(&mut self.task_id, &newer.task_id);
        take(&mut self.ahr_path, &newer.ahr_path);
        if !newer.created_at.trim().is_empty()
            && (self.created_at.trim().is_empty() || earlier(&newer.created_at, &self.created_at))
        {
            self.created_at = newer.created_at.clone();
        }
        if !newer.updated_at.trim().is_empty()
            && (self.updated_at.trim().is_empty() || earlier(&self.updated_at, &newer.updated_at))
        {
            self.updated_at = newer.updated_at.clone();
        }
        for url in &newer.pull_requests {
            if !self.pull_requests.contains(url) {
                self.pull_requests.push(url.clone());
            }
        }
    }

    /// The text of the metadata turn.
    pub fn render(&self) -> String {
        let mut lines = vec![format!("Session: {}", self.title)];
        let mut push = |label: &str, value: &Option<String>| {
            if let Some(value) = value.as_ref().filter(|v| !v.trim().is_empty()) {
                lines.push(format!("{label}: {value}"));
            }
        };
        let agent = match &self.agent_version {
            Some(version) if !version.trim().is_empty() => format!("{} {version}", self.agent),
            _ => self.agent.clone(),
        };
        push("Agent", &Some(agent));
        push("Model", &self.model);
        push("Working directory", &self.working_directory);
        push("Repository", &self.repository);
        push("Branch", &self.branch);
        let origin = match (&self.origin_node, &self.origin_host) {
            (Some(node), Some(host)) if node != host => Some(format!("{node} ({host})")),
            (Some(node), _) => Some(node.clone()),
            (None, Some(host)) => Some(host.clone()),
            (None, None) => None,
        };
        push("Origin", &origin);
        push("Native session", &self.native_session_id);
        push("Native path", &self.native_path);
        lines.join("\n")
    }

    fn render_pull_requests(&self) -> String {
        if self.pull_requests.is_empty() {
            return String::new();
        }
        let mut text = LINKED_PULL_REQUESTS_HEADER.to_string();
        for url in &self.pull_requests {
            text.push('\n');
            text.push_str(url);
        }
        text
    }

    fn write_extra(&self, extra: &mut BTreeMap<String, String>) {
        let mut put = |key: &str, value: &Option<String>| match value {
            Some(value) if !value.trim().is_empty() => {
                extra.insert(key.to_string(), value.clone());
            }
            _ => {
                extra.remove(key);
            }
        };
        put(keys::TASK_ID, &self.task_id);
        put(keys::WORKING_DIR, &self.working_directory);
        put(keys::AHR_PATH, &self.ahr_path);
        put(keys::AGENT_VERSION, &self.agent_version);
        put(keys::REPOSITORY, &self.repository);
        put(keys::BRANCH, &self.branch);
        put(keys::ORIGIN_NODE, &self.origin_node);
        put(keys::ORIGIN_HOST, &self.origin_host);
        put(keys::NATIVE_SESSION_ID, &self.native_session_id);
        put(keys::NATIVE_PATH, &self.native_path);
        extra.remove(keys::RETIRED_IMPORTED);
    }

    fn read_back(session: &DecryptedChatSession) -> Self {
        let extra = &session.payload.extra_metadata;
        let get = |key: &str| extra.get(key).filter(|v| !v.is_empty()).cloned();
        let pull_requests = session
            .payload
            .turns
            .get(LINKED_PULL_REQUEST_TURN as usize)
            .map(|turn| listed_lines(&turn.content, LINKED_PULL_REQUESTS_HEADER))
            .unwrap_or_default();
        Self {
            title: session.payload.title.clone(),
            agent: session.provider.clone(),
            agent_version: get(keys::AGENT_VERSION),
            model: session.payload.model.clone(),
            working_directory: get(keys::WORKING_DIR),
            repository: get(keys::REPOSITORY),
            branch: get(keys::BRANCH),
            origin_node: get(keys::ORIGIN_NODE),
            origin_host: get(keys::ORIGIN_HOST),
            native_session_id: get(keys::NATIVE_SESSION_ID),
            native_path: get(keys::NATIVE_PATH),
            task_id: get(keys::TASK_ID),
            ahr_path: get(keys::AHR_PATH),
            created_at: session.created_at.clone(),
            updated_at: session.updated_at.clone(),
            pull_requests,
        }
    }
}

/// Whether timestamp `a` is strictly earlier than `b`; an unparseable `b` is
/// later than any `a` that parses.
fn earlier(a: &str, b: &str) -> bool {
    match (parse_chat_timestamp(a), parse_chat_timestamp(b)) {
        (Some(a), Some(b)) => a < b,
        (Some(_), None) => true,
        _ => false,
    }
}

/// The lines after `header` in a listing turn.
fn listed_lines(text: &str, header: &str) -> Vec<String> {
    text.strip_prefix(header)
        .map(|rest| {
            rest.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// One event of a session, as the server rendered it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionIndexEntry {
    /// The recording event it came from (`event_idx` of its AHR record);
    /// `None` for text that is not a recording event (a task prompt).
    pub event_idx: Option<u32>,
    pub kind: IndexedTurnKind,
    /// The text; bounded here by [`IndexedTurnKind::max_chars`].
    pub text: String,
    /// When it happened (RFC 3339).
    pub created_at: Option<String>,
}

/// A session's whole entry, replacing whatever the index held for it
/// ([`EncryptedChatHistoryStore::replace_session_index`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionIndexDocument {
    pub org_id: String,
    pub session_id: String,
    pub metadata: SessionIndexMetadata,
    pub entries: Vec<SessionIndexEntry>,
    /// Every URL found anywhere in the session, in order of first sight.
    pub urls: Vec<String>,
    /// The recording's acknowledged sequence the entry covers.
    pub source_seq: i64,
}

/// An entry rendered and sealed, ready to be written
/// ([`EncryptedChatHistoryStore::prepare_session_index`]).
pub struct PreparedSessionIndex {
    pub(crate) org_id: String,
    pub(crate) session_id: String,
    pub(crate) payload: ChatConversationPayload,
    /// The SDS8 store's sealed row; `None` for an entry the SDS3 store
    /// prepared, which it frames when it writes.
    pub(crate) sealed: Option<SealedEntry>,
    pub(crate) source_seq: i64,
}

impl PreparedSessionIndex {
    /// The SDS8 store's sealed row, or the error of an entry another store
    /// prepared.
    fn sealed(&self) -> ChatHistoryResult<&SealedEntry> {
        self.sealed.as_ref().ok_or_else(|| {
            ChatHistoryError::InvalidArgument(
                "this entry was prepared by another chat-session store".to_string(),
            )
        })
    }

    /// The turns the entry holds.
    pub fn turn_count(&self) -> usize {
        self.payload.turns.len()
    }
}

impl std::fmt::Debug for PreparedSessionIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedSessionIndex")
            .field("org_id", &self.org_id)
            .field("session_id", &self.session_id)
            .field("turns", &self.payload.turns.len())
            .finish_non_exhaustive()
    }
}

/// Events to add to an existing entry
/// ([`EncryptedChatHistoryStore::append_session_index`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionIndexAppend {
    pub org_id: String,
    pub session_id: String,
    /// Merged into the stored metadata ([`SessionIndexMetadata::merge_from`]).
    pub metadata: SessionIndexMetadata,
    /// Entries whose `event_idx` is at or below the newest one the entry
    /// holds are skipped: an event is never indexed twice.
    pub entries: Vec<SessionIndexEntry>,
    pub urls: Vec<String>,
    /// The recording's acknowledged sequence after these events.
    pub source_seq: i64,
}

/// What [`EncryptedChatHistoryStore::append_session_index`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionIndexAppendOutcome {
    /// The events were added (`added` of them were new).
    Appended { added: usize },
    /// The session has no entry yet; build it whole instead.
    Missing,
    /// The entry changed while this append read it; read it again.
    Conflict,
}

/// A session whose entry is missing or older than its recording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionIndexBacklogItem {
    pub session_id: String,
    /// Whether the session has a `sessions` row; a single-user server also
    /// indexes the recordings it holds without one (its own recorder's).
    pub has_session_row: bool,
    /// The recording's acknowledged sequence, 0 without a recording.
    pub acknowledged_seq: i64,
}

/// Which sessions a backlog query returns
/// ([`EncryptedChatHistoryStore::session_index_backlog_scoped`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionIndexBacklogScope {
    /// Every session whose entry is missing or older than its recording:
    /// what a search must cover.
    MissingOrStale,
    /// Only the sessions without an entry row: what a listing of the
    /// entries cannot show. A stale entry is listed as it is.
    Missing,
}

impl SessionIndexBacklogScope {
    /// The predicate on the entry `c` and the recording `r`, after the
    /// tenant's own condition.
    const fn entry_predicate(self) -> &'static str {
        match self {
            Self::MissingOrStale => {
                "(c.session_id IS NULL OR c.index_source_seq IS NULL \
                 OR COALESCE(r.acknowledged_seq, 0) > c.index_source_seq)"
            }
            Self::Missing => "c.session_id IS NULL",
        }
    }
}

/// A session search ([`EncryptedChatHistoryStore::search_session_index`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionIndexQuery {
    pub query: String,
    /// Only sessions of this agent (the entry's `provider`).
    pub agent: Option<String>,
    pub limit: usize,
}

/// One session that matched.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionIndexHit {
    pub session_id: String,
    /// In `[0, 1)`: `(2 × tier + phrase + saturation of the occurrence count)
    /// / 8`, so the tier decides first and a phrase beats words within it.
    pub score: f32,
    pub tier: MatchTier,
    /// The whole query occurred as written (case and whitespace aside).
    pub phrase: bool,
    pub matched_turn_index: Option<u32>,
    pub matched_kind: Option<IndexedTurnKind>,
    pub snippet: String,
    pub metadata: SessionIndexMetadata,
}

/// The ranked result of a search.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SessionIndexSearch {
    pub hits: Vec<SessionIndexHit>,
    /// How many candidate entries the search considered: the SDS8 store
    /// counts those it decrypted and verified; the index stores read the
    /// candidates in recency order and stop at the cap, so they count at
    /// most [`SESSION_SEARCH_MAX_CANDIDATES`] + 1 (more than the cap means
    /// [`Self::truncated`]).
    pub candidates: usize,
    /// More entries were candidates than [`SESSION_SEARCH_MAX_CANDIDATES`].
    pub truncated: bool,
    /// The index features the store searched with
    /// (`specs/Encrypted-Chat-History-Database.md`, "Index features are
    /// configurable"); empty from a store that predates them.
    pub features: Vec<crate::history::HistoryIndexFeature>,
    /// The parts of the query the store could not serve fully
    /// ([`crate::history::segments::unserved_parts`]).
    pub unserved: Vec<crate::history::UnservedQueryPart>,
    /// Did-you-mean suggestions for query words no entry holds, from the
    /// vocabulary (`vocabulary-trigrams` only).
    pub suggestions: Vec<String>,
}

/// One turn of an excerpt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionExcerptTurn {
    pub turn_index: u32,
    pub kind: IndexedTurnKind,
    pub created_at: Option<String>,
    /// The turn's text, shortened around the match when it is the match.
    pub text: String,
    /// Whether this turn holds the match.
    pub matched: bool,
}

/// The turns around one match.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionExcerptWindow {
    pub matched_turn_index: u32,
    pub tier: MatchTier,
    pub phrase: bool,
    pub turns: Vec<SessionExcerptTurn>,
}

/// The excerpts of one session around a query
/// ([`EncryptedChatHistoryStore::session_index_excerpt`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionIndexExcerpt {
    pub metadata: SessionIndexMetadata,
    /// Every turn that matched, in turn order.
    pub total_matches: usize,
    pub windows: Vec<SessionExcerptWindow>,
}

/// Shorten `text` to `max_chars`: the head of most kinds, the head and the
/// tail of tool output, with the number of characters left out between.
pub fn truncate_for_index(kind: IndexedTurnKind, text: &str) -> String {
    let max = kind.max_chars();
    let count = text.chars().count();
    if count <= max {
        return text.to_string();
    }
    if kind == IndexedTurnKind::ToolResult {
        return truncate_middle(text, max * 2 / 3, max / 3);
    }
    let head: String = text.chars().take(max).collect();
    format!("{head} … [{} characters not indexed]", count - max)
}

/// The first `head` and the last `tail` characters of `text`, with the number
/// of characters left out between them.
pub fn truncate_middle(text: &str, head: usize, tail: usize) -> String {
    let count = text.chars().count();
    if count <= head + tail {
        return text.to_string();
    }
    let first: String = text.chars().take(head).collect();
    let last: String = text.chars().skip(count - tail).collect();
    format!(
        "{first} … [{} characters not indexed] … {last}",
        count - head - tail
    )
}

/// Every `http(s)://` URL in `text`, in order, without trailing punctuation.
/// A URL ends at whitespace, a quote, an angle bracket, a closing bracket or
/// a backslash (an escaped quote in JSON).
pub fn extract_urls(text: &str) -> Vec<String> {
    let mut urls = Vec::new();
    let bytes = text.as_bytes();
    let mut search_from = 0usize;
    while let Some(found) = find_url_start(&text[search_from..]) {
        let start = search_from + found;
        let mut end = start;
        while end < bytes.len() {
            let b = bytes[end];
            if b.is_ascii_whitespace()
                || matches!(
                    b,
                    b'"' | b'\'' | b'<' | b'>' | b')' | b']' | b'}' | b'\\' | b'`'
                )
            {
                break;
            }
            end += 1;
        }
        // `end` stops only at ASCII bytes, so it is a char boundary.
        let mut url = &text[start..end];
        url = url.trim_end_matches(['.', ',', ';', ':', '!', '?']);
        let scheme_len = if url.starts_with("https://") { 8 } else { 7 };
        if url.len() > scheme_len {
            urls.push(url.to_string());
        }
        search_from = end.max(start + 1);
        if search_from >= text.len() {
            break;
        }
        while !text.is_char_boundary(search_from) {
            search_from += 1;
        }
    }
    urls
}

fn find_url_start(text: &str) -> Option<usize> {
    let http = text.find("http://");
    let https = text.find("https://");
    match (http, https) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// Lowercase `text` and turn every run of whitespace into one space.
fn normalize_for_match(text: &str) -> String {
    collapse_whitespace(&text.to_lowercase())
}

/// Turn every run of whitespace into one space, trimmed.
fn collapse_whitespace(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pending_space = false;
    for ch in text.chars() {
        if ch.is_whitespace() {
            pending_space = !out.is_empty();
        } else {
            if pending_space {
                out.push(' ');
                pending_space = false;
            }
            out.push(ch);
        }
    }
    out
}

/// A query, prepared once per search.
pub(crate) struct QueryPlan {
    /// The whole query, normalized.
    pub(crate) phrase: String,
    /// Its distinct words, as [`tokenize_words`] yields them.
    pub(crate) words: Vec<String>,
    /// For each word, its identifier parts joined by spaces when it has
    /// several and the store indexes identifier parts
    /// (`crate::history::identifiers`); a word then also matches text whose
    /// identifiers spell the same parts in another case style
    /// (`SessionArchive` for `session_archive`). Empty when the store does
    /// not index identifier parts, which leaves the matching as it was.
    part_phrases: Vec<Option<String>>,
}

impl QueryPlan {
    pub(crate) fn new(query: &str) -> Self {
        let mut words = tokenize_words(query);
        let mut seen = BTreeSet::new();
        words.retain(|w| seen.insert(w.clone()));
        Self {
            phrase: normalize_for_match(query),
            words,
            part_phrases: Vec::new(),
        }
    }

    /// The plan of `query` for a store with `features`: with identifier
    /// parts, each word also matches its parts in another case style.
    pub(crate) fn for_features(
        query: &str,
        features: crate::history::HistoryIndexFeatures,
    ) -> Self {
        let mut plan = Self::new(query);
        if features.identifier_parts {
            plan.part_phrases = crate::history::segments::word_probes(query, &plan.words, features)
                .into_iter()
                .map(|probe| probe.part_phrase)
                .collect();
            if plan.part_phrases.iter().all(Option::is_none) {
                plan.part_phrases.clear();
            }
        }
        plan
    }

    /// Whether some word has an identifier phrase.
    fn has_part_phrases(&self) -> bool {
        !self.part_phrases.is_empty()
    }

    /// Whether every word occurs in `normalized`, or (identifier parts) its
    /// parts in `parts`, the text's [`crate::history::identifiers::parts_normalized`].
    fn every_word_in(&self, normalized: &str, parts: Option<&str>) -> bool {
        !self.words.is_empty()
            && self.words.iter().enumerate().all(|(i, w)| {
                normalized.contains(w.as_str())
                    || match (self.part_phrases.get(i).and_then(Option::as_deref), parts) {
                        (Some(phrase), Some(parts)) => parts.contains(phrase),
                        _ => false,
                    }
            })
    }

    /// `Some(true)` for a phrase match in `normalized`, `Some(false)` when
    /// every word occurs in it, else `None`.
    fn match_text(&self, normalized: &str) -> Option<bool> {
        if !self.phrase.is_empty() && normalized.contains(&self.phrase) {
            return Some(true);
        }
        if self.every_word_in(normalized, None) {
            return Some(false);
        }
        None
    }

    /// [`Self::match_text`] of `original` (normalized as `normalized`),
    /// with the words' identifier phrases.
    fn match_text_in(&self, normalized: &str, original: &str) -> Option<bool> {
        if !self.has_part_phrases() {
            return self.match_text(normalized);
        }
        if !self.phrase.is_empty() && normalized.contains(&self.phrase) {
            return Some(true);
        }
        let parts = crate::history::identifiers::parts_normalized(original);
        self.every_word_in(normalized, Some(&parts)).then_some(false)
    }

    /// The text a snippet is centred on.
    fn needle(&self) -> &str {
        if self.phrase.is_empty() {
            self.words.first().map(String::as_str).unwrap_or("")
        } else {
            &self.phrase
        }
    }

    /// How often the query occurs in `normalized`.
    fn occurrences(&self, normalized: &str) -> usize {
        let needle = self.needle();
        if needle.is_empty() {
            return 0;
        }
        normalized.matches(needle).count()
    }
}

/// The best match of one session.
struct SessionMatch {
    tier: MatchTier,
    phrase: bool,
    turn_index: Option<u32>,
    kind: Option<IndexedTurnKind>,
    occurrences: usize,
    snippet_source: String,
}

/// The kind of every turn of a decrypted entry.
fn turn_kinds(session: &DecryptedChatSession) -> Vec<IndexedTurnKind> {
    payload_turn_kinds(&session.payload)
}

/// The kind of every turn of `payload`: the kinds an entry records
/// ([`keys::TURN_KINDS`]), else the kind of the turn's role (a chat record's
/// turns, an entry from before kinds were recorded).
pub(crate) fn payload_turn_kinds(payload: &ChatConversationPayload) -> Vec<IndexedTurnKind> {
    let codes: Vec<char> = payload
        .extra_metadata
        .get(keys::TURN_KINDS)
        .map(|codes| codes.chars().collect())
        .unwrap_or_default();
    payload
        .turns
        .iter()
        .enumerate()
        .map(|(i, turn)| {
            codes
                .get(i)
                .copied()
                .and_then(IndexedTurnKind::from_code)
                .unwrap_or(match turn.role {
                    ChatRole::User => IndexedTurnKind::UserMessage,
                    ChatRole::Assistant => IndexedTurnKind::AssistantMessage,
                    ChatRole::Tool => IndexedTurnKind::ToolResult,
                    ChatRole::System => IndexedTurnKind::Log,
                })
        })
        .collect()
}

fn best_match(session: &DecryptedChatSession, plan: &QueryPlan) -> Option<SessionMatch> {
    let kinds = turn_kinds(session);
    let mut best: Option<SessionMatch> = None;
    // Within a tier and match kind, a turn of the session's own events beats
    // the URL list, which only repeats what an event already holds.
    let rank = |m: &SessionMatch| {
        (
            m.tier,
            m.phrase,
            m.kind != Some(IndexedTurnKind::Urls),
            m.occurrences,
        )
    };
    let mut consider = |candidate: SessionMatch| {
        let better = match &best {
            None => true,
            Some(current) => rank(&candidate) > rank(current),
        };
        if better {
            best = Some(candidate);
        }
    };

    let title = normalize_for_match(&session.payload.title);
    if let Some(phrase) = plan.match_text_in(&title, &session.payload.title) {
        consider(SessionMatch {
            tier: MatchTier::Authored,
            phrase,
            turn_index: None,
            kind: Some(IndexedTurnKind::Metadata),
            occurrences: plan.occurrences(&title),
            snippet_source: session.payload.title.clone(),
        });
    }
    // Occurrences add up over the turns of a tier, so a session that keeps
    // working on what the query names outranks one that mentions it once.
    let mut per_tier: BTreeMap<MatchTier, usize> = BTreeMap::new();
    let mut session_text = String::new();
    let mut session_parts = String::new();
    for (turn, kind) in session.payload.turns.iter().zip(kinds.iter().copied()) {
        let normalized = normalize_for_match(&turn.content);
        if let Some(phrase) = plan.match_text_in(&normalized, &turn.content) {
            let occurrences = plan.occurrences(&normalized);
            *per_tier.entry(kind.tier()).or_default() += occurrences;
            consider(SessionMatch {
                tier: kind.tier(),
                phrase,
                turn_index: Some(turn.turn_index),
                kind: Some(kind),
                occurrences,
                snippet_source: turn.content.clone(),
            });
        }
        if !plan.words.is_empty() {
            session_text.push_str(&normalized);
            session_text.push(' ');
            if plan.has_part_phrases() {
                session_parts.push_str(&crate::history::identifiers::parts_normalized(
                    &turn.content,
                ));
                session_parts.push(' ');
            }
        }
    }
    if let Some(found) = best.as_mut() {
        found.occurrences = per_tier.get(&found.tier).copied().unwrap_or(found.occurrences);
        return best;
    }
    session_text.push_str(&title);
    let scattered = if plan.has_part_phrases() {
        session_parts.push_str(&crate::history::identifiers::parts_normalized(
            &session.payload.title,
        ));
        plan.every_word_in(&session_text, Some(&session_parts))
    } else {
        plan.every_word_in(&session_text, None)
    };
    if scattered {
        let first = plan.words.first().map(String::as_str).unwrap_or_default();
        let source = session
            .payload
            .turns
            .iter()
            .find(|turn| turn.content.to_lowercase().contains(first))
            .map(|turn| turn.content.clone())
            .unwrap_or_else(|| session.payload.title.clone());
        return Some(SessionMatch {
            tier: MatchTier::Scattered,
            phrase: false,
            turn_index: None,
            kind: None,
            occurrences: 1,
            snippet_source: source,
        });
    }
    None
}

fn score(found: &SessionMatch) -> f32 {
    let occurrences = found.occurrences as f32;
    let saturation = occurrences / (occurrences + 1.2);
    (2.0 * found.tier as u8 as f32 + f32::from(u8::from(found.phrase)) + saturation) / 8.0
}

/// A snippet of `text` around `needle` (already normalized).
fn snippet_around(text: &str, needle: &str, window: usize) -> String {
    let display = collapse_whitespace(text);
    if needle.is_empty() {
        return truncate_chars(&display, window);
    }
    extract_snippet(&display, needle, window)
}

/// Whether `session` is a candidate for `plan` by the session index's lookup
/// rule, which the SDS3 and PostgreSQL stores follow with their full-text
/// indexes (`crate::history::segments`): a query word of three or more
/// characters needs each of its 3-grams among the 3-grams of the entry's
/// words, a shorter one needs the whole word. The SDS8 store keeps no index
/// (SDS30), so it applies the rule to the entries it scanned, before ranking
/// verifies phrases and substrings.
fn meets_candidate_rule(session: &DecryptedChatSession, plan: &QueryPlan) -> bool {
    let mut words = BTreeSet::new();
    let mut trigrams = BTreeSet::new();
    let texts = std::iter::once(session.payload.title.as_str())
        .chain(session.payload.turns.iter().map(|turn| turn.content.as_str()));
    for text in texts {
        for word in tokenize_words(text) {
            trigrams.extend(extract_word_trigrams(&word));
            words.insert(word);
        }
    }
    plan.words.iter().all(|word| {
        let grams = extract_word_trigrams(word);
        if grams.is_empty() {
            words.contains(word)
        } else {
            grams.iter().all(|gram| trigrams.contains(gram))
        }
    })
}

/// The `chat_sessions` columns `decrypt_session_row` reads.
const ENTRY_COLUMNS: &str = "session_id, session_kind, provider, profile_name, account_email, \
     task_id, provider_conversation_id, origin_kind, surface, in_agent_shell, incognito, \
     ahr_session_id, ahr_path, turn_count, uncompressed_bytes, compressed_bytes, aead_alg, \
     schema_version, created_at, updated_at, account_key, encrypted_summary_blob, \
     encrypted_payload_blob, content_hash";

impl EncryptedChatHistoryStore {
    /// Open the store for the session index over a migrated SQLite
    /// database: [`Self::open_with_key_source`], whose schema steps are
    /// no-ops on a migrated database and still serve an unmigrated one.
    ///
    /// Over PostgreSQL the session index is the history content store's
    /// (`crate::history::PgSessionIndex`, FSA12): since migration
    /// `20261120000100_history_content_store` this build no longer uses this
    /// store's sealed tables there (they stay only for earlier releases), so
    /// it is refused.
    ///
    /// # Errors
    ///
    /// [`ChatHistoryError::KeyUnavailable`] without a master key,
    /// [`ChatHistoryError::DatabaseOpen`] over PostgreSQL, or the database
    /// error.
    pub async fn open_for_session_index(
        pool: AnyPool,
        keys: std::sync::Arc<dyn ChatHistoryKeySource>,
    ) -> ChatHistoryResult<Self> {
        if crate::db_time::backend_is_postgres(&pool).await? {
            return Err(ChatHistoryError::DatabaseOpen(
                "the session index over PostgreSQL is the history content store's \
                 (ah_local_db::history::PgSessionIndex); the sealed index is SQLite's"
                    .to_string(),
            ));
        }
        Self::open_with_key_source(pool, keys).await
    }

    /// Render and seal the entry `doc` describes, without touching
    /// the database: the CPU-bound half of a rebuild, which a server runs on
    /// its blocking pool rather than an async worker (Fleet-Session-Archive.md
    /// §4 "How a rebuild writes").
    ///
    /// # Errors
    ///
    /// The serialization or sealing error.
    pub fn prepare_session_index(
        &self,
        doc: &SessionIndexDocument,
    ) -> ChatHistoryResult<PreparedSessionIndex> {
        let payload = entry_payload(doc);
        let sealed = self.seal_entry(&doc.session_id, &doc.metadata.agent, &payload)?;
        Ok(PreparedSessionIndex {
            org_id: doc.org_id.clone(),
            session_id: doc.session_id.clone(),
            payload,
            sealed: Some(sealed),
            source_seq: doc.source_seq,
        })
    }

    /// Replace the entry of `doc.session_id` with `doc`, on `conn` (normally
    /// the tenant's signed transaction), in that one transaction. A server
    /// writes a rebuild with [`Self::replace_session_index_in_batches`]
    /// instead, which never holds the database's writer for a whole entry.
    ///
    /// # Errors
    ///
    /// The database error, or [`ChatHistoryError::InvalidArgument`] when the
    /// session id holds another tenant's entry (never overwritten).
    pub async fn replace_session_index(
        &self,
        conn: &mut sqlx::AnyConnection,
        doc: &SessionIndexDocument,
    ) -> ChatHistoryResult<()> {
        // Prepared (and so sealed) before the write, which takes the write
        // lock (#676).
        let prepared = self.prepare_session_index(doc)?;
        self.write_entry_row(
            conn,
            &prepared.org_id,
            &prepared.session_id,
            &prepared.payload,
            prepared.sealed()?,
            prepared.source_seq,
            None,
        )
        .await
    }

    /// Replace the entry `prepared` describes in signed tenant transactions
    /// on `db` (Fleet-Session-Archive.md §4 "How a rebuild writes"):
    ///
    /// 1. the entry row is written, marked as covering no recording sequence
    ///    ([`PENDING_SOURCE_SEQ`]);
    /// 2. the recording sequence the entry covers is set, unless the entry
    ///    changed meanwhile: a live append to a pending entry keeps it
    ///    pending ([`Self::append_session_index`]), so the next catch-up
    ///    rebuilds it.
    ///
    /// An entry of this store is its one row, with no index rows beside it
    /// (SDS30), so there is nothing to batch and `_batch_rows` bounds
    /// nothing. The pending mark is the protocol the FTS5 store's rebuild in
    /// batches follows (`Fts5HistoryStore::replace_entry_in_batches`), so
    /// with either store a replacement that stops between its transactions
    /// leaves an entry the next catch-up rebuilds. The caller serializes
    /// replacements of one session (a server rebuilds one entry at a time,
    /// `SessionIndexService::rebuild_turn` in `ah-rest-server`).
    ///
    /// # Errors
    ///
    /// The database error, or [`ChatHistoryError::InvalidArgument`] when the
    /// session id holds another tenant's entry (never overwritten; nothing is
    /// written).
    pub async fn replace_session_index_in_batches(
        &self,
        db: &crate::Database,
        prepared: &PreparedSessionIndex,
        _batch_rows: usize,
    ) -> ChatHistoryResult<()> {
        let org_id = prepared.org_id.as_str();
        let session_id = prepared.session_id.as_str();
        let sealed = prepared.sealed()?;
        let mut tx = begin_tenant_tx(db, org_id).await?;
        self.write_entry_row(
            tx.as_mut(),
            org_id,
            session_id,
            &prepared.payload,
            sealed,
            PENDING_SOURCE_SEQ,
            None,
        )
        .await?;
        tx.commit().await?;
        let mut tx = begin_tenant_tx(db, org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            "UPDATE chat_sessions SET index_source_seq = ? \
             WHERE session_id = ? AND org_id = ? AND content_hash = ?",
        );
        sqlx::query(&sql)
            .bind(prepared.source_seq)
            .bind(session_id)
            .bind(org_id)
            .bind(&sealed.content_hash)
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// [`Self::append_session_index`] in `append.org_id`'s tenant
    /// transactions of `db`, reading again after a lost compare-and-set, at
    /// most `attempts` times; [`SessionIndexAppendOutcome::Conflict`] when
    /// every attempt lost. This is how a live session's
    /// `recording/append` adds its frames (Fleet-Session-Archive.md §4
    /// "When", "Never twice").
    ///
    /// # Errors
    ///
    /// The database, decryption or sealing error.
    pub async fn append_session_index_retrying(
        &self,
        db: &crate::Database,
        append: &SessionIndexAppend,
        attempts: usize,
    ) -> ChatHistoryResult<SessionIndexAppendOutcome> {
        for _attempt in 0..attempts.max(1) {
            // The read runs in a transaction of its own, which only fetches
            // the sealed row and is rolled back at once: on SQLite, a
            // transaction that read first cannot be promoted to a writer while
            // another connection writes (SQLITE_BUSY, without waiting on
            // busy_timeout) or after it has committed (SQLITE_BUSY_SNAPSHOT);
            // State-Persistence.md "Concurrency and Locking". Decrypting,
            // merging and sealing then run with no transaction
            // open, so neither SQLite's only writer nor a read snapshot (which
            // keeps the WAL from being checkpointed past it) is held while an
            // entry of many megabytes is resealed (FSA13).
            let stored = {
                let mut tx = begin_tenant_tx(db, &append.org_id).await?;
                let stored =
                    read_entry_row(tx.as_mut(), &append.org_id, &append.session_id).await?;
                tx.rollback().await?;
                stored
            };
            let Some(stored) = stored else {
                return Ok(SessionIndexAppendOutcome::Missing);
            };
            let prepared = self.build_session_index_append(append, &stored)?;
            // The write's first statement is the compare-and-set UPDATE: it
            // takes the writer at once, and waits for it on busy_timeout. An
            // entry changed since the read fails it, and the append reads
            // again (Fleet-Session-Archive.md §4 "Never twice").
            let mut tx = begin_tenant_tx(db, &append.org_id).await?;
            let outcome = self.write_session_index_append(tx.as_mut(), append, &prepared).await?;
            if matches!(outcome, SessionIndexAppendOutcome::Appended { .. }) {
                tx.commit().await?;
                return Ok(outcome);
            }
            // A lost compare-and-set has already taken SQLite's writer: give
            // it back before the next read rather than when the dropped
            // transaction's rollback happens to run.
            tx.rollback().await?;
        }
        Ok(SessionIndexAppendOutcome::Conflict)
    }

    /// Add events to the entry of `append.session_id`.
    ///
    /// The entry is read and written back with a compare-and-set on its
    /// content hash, so two appends never lose each other's events
    /// ([`SessionIndexAppendOutcome::Conflict`]: read again). Only events
    /// newer than the newest one the entry holds are added.
    ///
    /// An entry that a rebuild in batches is still writing, or whose rebuild
    /// stopped part-way ([`PENDING_SOURCE_SEQ`]), stays marked pending: the
    /// rebuild's content may not hold every event the recording has.
    /// Marking it covered would hide it from catch-up for good; kept
    /// pending, the next catch-up rebuilds it (Fleet-Session-Archive.md §4
    /// "How a rebuild writes").
    ///
    /// This reads and then writes on `conn`. Inside a SQLite transaction
    /// that fails at once under a concurrent writer; a server, whose writers
    /// are concurrent, appends with [`Self::append_session_index_retrying`].
    ///
    /// # Errors
    ///
    /// The database, decryption or sealing error.
    pub async fn append_session_index(
        &self,
        conn: &mut sqlx::AnyConnection,
        append: &SessionIndexAppend,
    ) -> ChatHistoryResult<SessionIndexAppendOutcome> {
        let Some(stored) = read_entry_row(conn, &append.org_id, &append.session_id).await? else {
            return Ok(SessionIndexAppendOutcome::Missing);
        };
        let prepared = self.build_session_index_append(append, &stored)?;
        self.write_session_index_append(conn, append, &prepared).await
    }

    /// Build what an append writes back to the entry `stored`: decrypt it,
    /// add the new events and reseal it. Touches no database, so it runs
    /// with no transaction open.
    fn build_session_index_append(
        &self,
        append: &SessionIndexAppend,
        stored_row: &StoredEntryRow,
    ) -> ChatHistoryResult<PreparedSessionIndexAppend> {
        let stored = self.decrypt_session_row(&stored_row.row)?;
        let content_hash = stored_row.content_hash.clone();
        let stored_seq = stored_row.source_seq;
        let (payload, added, source_seq) = append_payload(append, &stored, stored_seq);
        let sealed = self.seal_entry(
            &append.session_id,
            &payload_agent(&payload, &stored),
            &payload,
        )?;
        Ok(PreparedSessionIndexAppend {
            source_seq,
            payload,
            sealed,
            expected_hash: content_hash,
            expected_source_seq: stored_seq,
            added,
        })
    }

    /// Write `prepared` back: the entry row by a compare-and-set on the
    /// content hash it was read with (the statement that takes SQLite's
    /// writer).
    /// [`SessionIndexAppendOutcome::Conflict`] when the entry changed since.
    async fn write_session_index_append(
        &self,
        conn: &mut sqlx::AnyConnection,
        append: &SessionIndexAppend,
        prepared: &PreparedSessionIndexAppend,
    ) -> ChatHistoryResult<SessionIndexAppendOutcome> {
        let written = self
            .write_entry_row(
                conn,
                &append.org_id,
                &append.session_id,
                &prepared.payload,
                &prepared.sealed,
                prepared.source_seq,
                Some((&prepared.expected_hash, prepared.expected_source_seq)),
            )
            .await;
        match written {
            Ok(()) => Ok(SessionIndexAppendOutcome::Appended {
                added: prepared.added,
            }),
            Err(ChatHistoryError::InvalidArgument(_)) => Ok(SessionIndexAppendOutcome::Conflict),
            Err(other) => Err(other),
        }
    }

    /// Remove the entry of `session_id` (a re-import, which truncates the
    /// recording).
    ///
    /// # Errors
    ///
    /// The database error.
    pub async fn delete_session_index(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
    ) -> ChatHistoryResult<()> {
        let sql = portable_conn(
            conn,
            "DELETE FROM chat_sessions WHERE session_id = ? AND org_id = ?",
        );
        sqlx::query(&sql).bind(session_id).bind(org_id).execute(&mut *conn).await?;
        Ok(())
    }

    /// The decrypted entry of `session_id` in `org_id`, if any.
    ///
    /// # Errors
    ///
    /// The database or decryption error.
    pub async fn session_index_entry(
        &self,
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
    ) -> ChatHistoryResult<Option<DecryptedChatSession>> {
        Ok(self.read_entry(conn, org_id, session_id).await?.map(|(entry, _, _)| entry))
    }

    /// The sessions of `org_id` whose entry is missing or older than their
    /// recording, most recently started first; with
    /// `include_rowless_recordings` (a single-user server) also the
    /// recordings without a session row.
    ///
    /// # Errors
    ///
    /// The database error.
    pub async fn session_index_backlog(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        include_rowless_recordings: bool,
        limit: usize,
    ) -> ChatHistoryResult<Vec<SessionIndexBacklogItem>> {
        Self::session_index_backlog_scoped(
            conn,
            org_id,
            include_rowless_recordings,
            SessionIndexBacklogScope::MissingOrStale,
            limit,
        )
        .await
    }

    /// [`Self::session_index_backlog`], restricted to `scope`, in the same
    /// order.
    ///
    /// # Errors
    ///
    /// The database error.
    pub async fn session_index_backlog_scoped(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        include_rowless_recordings: bool,
        scope: SessionIndexBacklogScope,
        limit: usize,
    ) -> ChatHistoryResult<Vec<SessionIndexBacklogItem>> {
        let limit = i64::try_from(limit.max(1)).unwrap_or(i64::MAX);
        let entry_predicate = scope.entry_predicate();
        // `sessions.org_id` is a `uuid` on PostgreSQL and text on SQLite;
        // compared as text in both.
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT s.id AS session_id, COALESCE(r.acknowledged_seq, 0) AS acknowledged_seq \
                 FROM sessions s \
                 LEFT JOIN recordings_index r ON r.session_id = s.id \
                 LEFT JOIN chat_sessions c \
                        ON c.session_id = s.id AND c.org_id = CAST(s.org_id AS TEXT) \
                 WHERE CAST(s.org_id AS TEXT) = ? \
                   AND {entry_predicate} \
                 ORDER BY s.started_at DESC, s.id ASC \
                 LIMIT ?"
            ),
        );
        let rows = sqlx::query(&sql).bind(org_id).bind(limit).fetch_all(&mut *conn).await?;
        let mut items = Vec::with_capacity(rows.len());
        for row in &rows {
            items.push(SessionIndexBacklogItem {
                session_id: row.try_get("session_id")?,
                has_session_row: true,
                acknowledged_seq: row.try_get("acknowledged_seq")?,
            });
        }
        if include_rowless_recordings && (items.len() as i64) < limit {
            let rest = limit - items.len() as i64;
            // `COALESCE` in the shared predicate is a no-op here:
            // `recordings_index.acknowledged_seq` is `NOT NULL`.
            let sql = portable_conn(
                conn,
                &format!(
                    "SELECT r.session_id AS session_id, r.acknowledged_seq AS acknowledged_seq \
                     FROM recordings_index r \
                     LEFT JOIN sessions s ON s.id = r.session_id \
                     LEFT JOIN chat_sessions c ON c.session_id = r.session_id AND c.org_id = ? \
                     WHERE s.id IS NULL \
                       AND {entry_predicate} \
                     ORDER BY r.session_id ASC \
                     LIMIT ?"
                ),
            );
            let rows = sqlx::query(&sql).bind(org_id).bind(rest).fetch_all(&mut *conn).await?;
            for row in &rows {
                items.push(SessionIndexBacklogItem {
                    session_id: row.try_get("session_id")?,
                    has_session_row: false,
                    acknowledged_seq: row.try_get("acknowledged_seq")?,
                });
            }
        }
        Ok(items)
    }

    /// Search the session index of `org_id` and rank what matched (see the
    /// module docs).
    ///
    /// The candidates are the tenant's most recently updated entries: at most
    /// [`SESSION_SEARCH_MAX_CANDIDATES`] (more is [`SessionIndexSearch::truncated`]),
    /// or the most recent [`SESSION_SEARCH_SCAN_WITHOUT_TOKENS`] for a query
    /// without a single indexable word. This store keeps no index (SDS30), so
    /// every candidate is decrypted and verified against the query.
    ///
    /// # Errors
    ///
    /// The database or decryption error.
    pub async fn search_session_index(
        &self,
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        query: &SessionIndexQuery,
    ) -> ChatHistoryResult<SessionIndexSearch> {
        let plan = QueryPlan::new(query.query.trim());
        if plan.phrase.is_empty() {
            return Ok(SessionIndexSearch {
                features: crate::history::HistoryIndexFeatures::default().features(),
                ..SessionIndexSearch::default()
            });
        }
        let (rows, truncated): (Vec<sqlx::any::AnyRow>, bool) = if plan.words.is_empty() {
            (
                recent_entries(conn, org_id, SESSION_SEARCH_SCAN_WITHOUT_TOKENS).await?,
                false,
            )
        } else {
            let mut rows = recent_entries(conn, org_id, SESSION_SEARCH_MAX_CANDIDATES + 1).await?;
            let truncated = rows.len() > SESSION_SEARCH_MAX_CANDIDATES;
            rows.truncate(SESSION_SEARCH_MAX_CANDIDATES);
            (rows, truncated)
        };
        let candidates = rows.len();
        let mut sessions = rows
            .iter()
            .map(|row| self.decrypt_session_row(row))
            .collect::<ChatHistoryResult<Vec<_>>>()?;
        sessions.retain(|session| meets_candidate_rule(session, &plan));
        Ok(SessionIndexSearch {
            hits: rank_session_hits(sessions, &plan, query),
            candidates,
            truncated,
            // Verification matches words and substrings: the default
            // features.
            features: crate::history::HistoryIndexFeatures::default().features(),
            unserved: Vec::new(),
            suggestions: Vec::new(),
        })
    }

    /// The turns of `session_id` around the first `max_windows` turns that
    /// match `query`, with `context` turns on each side. `None` when the
    /// session has no entry in `org_id`.
    ///
    /// # Errors
    ///
    /// The database or decryption error.
    pub async fn session_index_excerpt(
        &self,
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
        query: &str,
        context: usize,
        max_windows: usize,
    ) -> ChatHistoryResult<Option<SessionIndexExcerpt>> {
        let Some((session, _, _)) = self.read_entry(conn, org_id, session_id).await? else {
            return Ok(None);
        };
        Ok(Some(excerpt_of(&session, query, context, max_windows)))
    }

    /// Read the entry of `session_id` in `org_id` with its content hash and
    /// its `index_source_seq` (0 when NULL).
    async fn read_entry(
        &self,
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
    ) -> ChatHistoryResult<Option<(DecryptedChatSession, Vec<u8>, i64)>> {
        let Some(stored) = read_entry_row(conn, org_id, session_id).await? else {
            return Ok(None);
        };
        Ok(Some((
            self.decrypt_session_row(&stored.row)?,
            stored.content_hash,
            stored.source_seq,
        )))
    }

    /// Seal an entry's summary and payload under the session's key.
    fn seal_entry(
        &self,
        session_id: &str,
        provider: &str,
        payload: &ChatConversationPayload,
    ) -> ChatHistoryResult<SealedEntry> {
        let payload_json = serde_json::to_vec(payload)?;
        let content_hash = hmac_sha256(self.keys.payload_aead_key().as_bytes(), &payload_json);
        let summary = entry_summary(payload);
        let summary_json = serde_json::to_vec(&summary)?;
        let dek = self.keys.conversation_dek(session_id);
        let cipher = ChatAeadCipher::Aes256Gcm;
        let origin_kind = ChatOrigin::Human {
            surface: ChatSurface::Cli,
        }
        .origin_kind_str();
        // The `session_kind` `write_entry_row` writes to the row's column.
        let session_kind = SESSION_INDEX_KIND.as_str();
        let summary_aad = build_session_aad(
            "summary",
            session_id,
            origin_kind,
            session_kind,
            provider,
            1,
        );
        let payload_aad = build_session_aad(
            "payload",
            session_id,
            origin_kind,
            session_kind,
            provider,
            1,
        );
        let (summary_blob, _) =
            compress_and_encrypt_bytes(cipher, &dek, &summary_json, &summary_aad)?;
        let (payload_blob, compressed_bytes) =
            compress_and_encrypt_bytes(cipher, &dek, &payload_json, &payload_aad)?;
        Ok(SealedEntry {
            provider: provider.to_string(),
            content_hash: content_hash.to_vec(),
            summary_blob,
            payload_blob,
            uncompressed_bytes: payload_json.len(),
            compressed_bytes,
        })
    }

    /// Insert or replace an entry's row. With `expected`, only the row
    /// holding that content hash and recording sequence is replaced (an
    /// append's compare-and-set), and a lost race is
    /// [`ChatHistoryError::InvalidArgument`]; without it, a row of another
    /// tenant under the same id is refused the same way.
    ///
    /// The sequence is part of the guard because a rebuild can write content
    /// identical to what the append read while marking the entry
    /// [`PENDING_SOURCE_SEQ`]; a guard on the hash alone would let the
    /// append mark that entry covered mid-rebuild. `NULL` compares as `0`,
    /// as [`read_entry_row`] reads it.
    #[allow(clippy::too_many_arguments)]
    async fn write_entry_row(
        &self,
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
        payload: &ChatConversationPayload,
        sealed: &SealedEntry,
        source_seq: i64,
        expected: Option<(&[u8], i64)>,
    ) -> ChatHistoryResult<()> {
        let task_id = payload.extra_metadata.get(keys::TASK_ID).cloned();
        let ahr_path = payload.extra_metadata.get(keys::AHR_PATH).cloned();
        let created_at = payload_time(payload, "created_at");
        let updated_at = payload_time(payload, "updated_at");
        let now = format_chat_timestamp(Utc::now());
        let turn_count = i64::try_from(payload.turns.len()).unwrap_or(i64::MAX);
        let uncompressed = i64::try_from(sealed.uncompressed_bytes).unwrap_or(i64::MAX);
        let compressed = i64::try_from(sealed.compressed_bytes).unwrap_or(i64::MAX);
        let affected = if let Some((expected_hash, expected_seq)) = expected {
            let sql = portable_conn(
                conn,
                "UPDATE chat_sessions SET provider = ?, task_id = ?, ahr_path = ?, \
                     turn_count = ?, uncompressed_bytes = ?, compressed_bytes = ?, \
                     created_at = ?, updated_at = ?, last_synced_at = ?, content_hash = ?, \
                     encrypted_summary_blob = ?, encrypted_payload_blob = ?, index_source_seq = ? \
                 WHERE session_id = ? AND org_id = ? AND content_hash = ? \
                   AND COALESCE(index_source_seq, 0) = ?",
            );
            sqlx::query(&sql)
                .bind(&sealed.provider)
                .bind(&task_id)
                .bind(&ahr_path)
                .bind(turn_count)
                .bind(uncompressed)
                .bind(compressed)
                .bind(&created_at)
                .bind(&updated_at)
                .bind(&now)
                .bind(&sealed.content_hash)
                .bind(&sealed.summary_blob)
                .bind(&sealed.payload_blob)
                .bind(source_seq)
                .bind(session_id)
                .bind(org_id)
                .bind(expected_hash)
                .bind(expected_seq)
                .execute(&mut *conn)
                .await?
                .rows_affected()
        } else {
            let sql = portable_conn(
                conn,
                "INSERT INTO chat_sessions (\
                     session_id, session_kind, provider, profile_name, account_email, task_id, \
                     provider_conversation_id, origin_kind, surface, in_agent_shell, incognito, \
                     ahr_session_id, ahr_path, turn_count, uncompressed_bytes, compressed_bytes, \
                     aead_alg, schema_version, created_at, updated_at, last_synced_at, \
                     content_hash, encrypted_summary_blob, encrypted_payload_blob, org_id, \
                     index_source_seq) \
                 VALUES (?, ?, ?, ?, NULL, ?, ?, 'human', 'cli', 0, 0, NULL, ?, ?, ?, ?, \
                         'aes-256-gcm', 1, ?, ?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (session_id) DO UPDATE SET \
                     session_kind = excluded.session_kind, provider = excluded.provider, \
                     profile_name = excluded.profile_name, account_email = NULL, \
                     account_key = NULL, task_id = excluded.task_id, \
                     provider_conversation_id = excluded.provider_conversation_id, \
                     origin_kind = excluded.origin_kind, surface = excluded.surface, \
                     in_agent_shell = 0, incognito = 0, ahr_session_id = NULL, \
                     ahr_path = excluded.ahr_path, turn_count = excluded.turn_count, \
                     uncompressed_bytes = excluded.uncompressed_bytes, \
                     compressed_bytes = excluded.compressed_bytes, aead_alg = excluded.aead_alg, \
                     schema_version = excluded.schema_version, created_at = excluded.created_at, \
                     updated_at = excluded.updated_at, last_synced_at = excluded.last_synced_at, \
                     content_hash = excluded.content_hash, \
                     encrypted_summary_blob = excluded.encrypted_summary_blob, \
                     encrypted_payload_blob = excluded.encrypted_payload_blob, \
                     encrypted_source_blob = NULL, source_uncompressed_bytes = NULL, \
                     source_compressed_bytes = NULL, \
                     index_source_seq = excluded.index_source_seq \
                 WHERE chat_sessions.org_id = excluded.org_id",
            );
            sqlx::query(&sql)
                .bind(session_id)
                .bind(SESSION_INDEX_KIND.as_str())
                .bind(&sealed.provider)
                .bind(SESSION_INDEX_PROFILE)
                .bind(&task_id)
                .bind(format!("coding:{session_id}"))
                .bind(&ahr_path)
                .bind(turn_count)
                .bind(uncompressed)
                .bind(compressed)
                .bind(&created_at)
                .bind(&updated_at)
                .bind(&now)
                .bind(&sealed.content_hash)
                .bind(&sealed.summary_blob)
                .bind(&sealed.payload_blob)
                .bind(org_id)
                .bind(source_seq)
                .execute(&mut *conn)
                .await?
                .rows_affected()
        };
        if affected == 0 {
            return Err(ChatHistoryError::InvalidArgument(format!(
                "the index entry of session {session_id} changed concurrently or belongs to \
                 another tenant"
            )));
        }
        Ok(())
    }
}

/// The ranked hits among `sessions` (the decoded candidate entries) for
/// `query`: shared by the SDS8 and SDS3 stores.
pub(crate) fn rank_session_hits(
    sessions: Vec<DecryptedChatSession>,
    plan: &QueryPlan,
    query: &SessionIndexQuery,
) -> Vec<SessionIndexHit> {
    let mut hits = Vec::new();
    for session in &sessions {
        if let Some(agent) = &query.agent {
            if &session.provider != agent {
                continue;
            }
        }
        let Some(found) = best_match(session, plan) else {
            continue;
        };
        hits.push(SessionIndexHit {
            session_id: session.session_id.clone(),
            score: score(&found),
            tier: found.tier,
            phrase: found.phrase,
            matched_turn_index: found.turn_index,
            matched_kind: found.kind,
            snippet: snippet_around(&found.snippet_source, plan.needle(), SNIPPET_CHARS),
            metadata: SessionIndexMetadata::read_back(session),
        });
    }
    hits.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                parse_chat_timestamp(&b.metadata.updated_at)
                    .cmp(&parse_chat_timestamp(&a.metadata.updated_at))
            })
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
    hits.truncate(query.limit.max(1));
    hits
}

/// What a store's index says about one candidate of a search, read without
/// decompressing its payload (`specs/Encrypted-Chat-History-Database.md`,
/// "Search ranks from the index").
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct IndexEvidence {
    /// For each word of the query, the text classes whose word index holds
    /// it ([`crate::history::segments::TextClass`]).
    pub(crate) words: Vec<ClassMask>,
    /// The classes whose word index holds the whole query as a phrase.
    pub(crate) phrase: ClassMask,
}

/// A candidate of a search ranked from the index: the columns its row
/// carries in the clear and its rank ([`index_rank`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IndexCandidate {
    pub(crate) session_id: String,
    pub(crate) updated_at: String,
    /// The entry's agent (its row's `provider`), for the agent filter.
    pub(crate) agent: String,
    pub(crate) rank: IndexRank,
}

/// Where a candidate ranks ([`index_rank`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct IndexRank {
    pub(crate) tier: MatchTier,
    pub(crate) phrase: bool,
    /// The match needs no text of the URL list.
    pub(crate) event: bool,
    /// The classes the tier is decided on: where the hit's turn is looked
    /// for.
    pub(crate) classes: ClassMask,
}

/// The rank of a candidate with `evidence` (the ranking both index stores
/// share; `specs/Encrypted-Chat-History-Database.md`, "Search ranks from the
/// index"): the highest tier whose classes hold every query word as a word
/// (created text; then created and authored; then every class but the URL
/// list; then the URL list too), whether those classes hold the whole query
/// as a phrase, and whether the URL list was needed. A candidate whose words
/// no class holds as words (the lookup rule found it only as substrings) is
/// [`MatchTier::Scattered`].
pub(crate) fn index_rank(evidence: &IndexEvidence) -> IndexRank {
    if !evidence.words.is_empty() {
        for (step, classes) in RANK_STEPS.into_iter().enumerate() {
            if evidence.words.iter().all(|mask| mask & classes != 0) {
                return index_rank_at(Some(step), evidence.phrase & classes != 0);
            }
        }
    }
    index_rank_at(None, false)
}

/// The cumulative class sets [`index_rank`] tries, strongest first: created
/// text; created and authored; every class but the URL list; every class.
pub(crate) const RANK_STEPS: [ClassMask; 4] = {
    use crate::history::segments::TextClass::{Authored, Created, Observed, Urls};
    [
        Created.bit(),
        Created.bit() | Authored.bit(),
        Created.bit() | Authored.bit() | Observed.bit(),
        Created.bit() | Authored.bit() | Observed.bit() | Urls.bit(),
    ]
};

/// The rank of a candidate whose words the classes of `RANK_STEPS[step]`
/// hold first (`None`: none does), with `phrase` there: what a backend that
/// evaluates the steps itself (PostgreSQL) ranks with.
pub(crate) fn index_rank_at(step: Option<usize>, phrase: bool) -> IndexRank {
    match step {
        Some(step @ 0..=3) => IndexRank {
            tier: [
                MatchTier::Created,
                MatchTier::Authored,
                MatchTier::Observed,
                MatchTier::Observed,
            ][step],
            phrase,
            event: step < 3,
            classes: RANK_STEPS[step],
        },
        _ => IndexRank {
            tier: MatchTier::Scattered,
            phrase: false,
            event: false,
            classes: RANK_STEPS[3],
        },
    }
}

/// The candidates a search ranks (`specs/Encrypted-Chat-History-Database.md`,
/// "Search ranks from the index"): those of `query`'s agent, the most
/// recently updated first, at most [`SESSION_SEARCH_MAX_CANDIDATES`]; with
/// how many there were and whether there were more than the cap. The index
/// stores hand it at most the cap and one, the most recent, so the count is
/// at most that (`history::fts_lookup`, "The latency target").
pub(crate) fn capped_candidates(
    mut candidates: Vec<IndexCandidate>,
    query: &SessionIndexQuery,
) -> (Vec<IndexCandidate>, usize, bool) {
    candidates
        .retain(|candidate| query.agent.as_ref().is_none_or(|agent| &candidate.agent == agent));
    let found = candidates.len();
    candidates.sort_by(|a, b| {
        parse_chat_timestamp(&b.updated_at)
            .cmp(&parse_chat_timestamp(&a.updated_at))
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
    candidates.truncate(SESSION_SEARCH_MAX_CANDIDATES);
    (candidates, found, found > SESSION_SEARCH_MAX_CANDIDATES)
}

/// The candidates of `query` ranked from the index, best first
/// (SDS-AREQ17, `specs/Encrypted-Chat-History-Database.md` § "One ranking
/// for chat-history and coding-session search"): the agent filter, then the
/// score each store read from its index (`scores`: on SQLite the sum over the
/// query words of the best class-weighted FTS5 `bm25()`, on PostgreSQL of the
/// best class-weighted `ts_rank_cd`; 0 for a candidate with none), then the
/// most recently updated, then the id; at most `query.limit`. Each keeps its
/// [`index_rank`] (tier and phrase), which the hit reports.
pub(crate) fn rank_index_candidates(
    candidates: Vec<IndexCandidate>,
    scores: &BTreeMap<String, f64>,
    query: &SessionIndexQuery,
) -> Vec<(IndexCandidate, IndexRank, f64)> {
    let mut ranked: Vec<(IndexCandidate, IndexRank, f64)> = candidates
        .into_iter()
        .filter(|candidate| query.agent.as_ref().is_none_or(|agent| &candidate.agent == agent))
        .map(|candidate| {
            let rank = candidate.rank;
            let score = scores.get(&candidate.session_id).copied().unwrap_or(0.0);
            (candidate, rank, score)
        })
        .collect();
    ranked.sort_by(|(a, _, sa), (b, _, sb)| {
        sb.total_cmp(sa)
            .then_with(|| {
                parse_chat_timestamp(&b.updated_at).cmp(&parse_chat_timestamp(&a.updated_at))
            })
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
    ranked.truncate(query.limit.max(1));
    ranked
}

/// The sum over a query's words of each word's scores (`per_word`: for each
/// word, each candidate's score for it), for [`rank_index_candidates`]. A
/// candidate the lookup found through another alternative of a word (a
/// vocabulary term, an identifier phrase) gains nothing for that word.
pub(crate) fn summed_word_scores(per_word: Vec<BTreeMap<String, f64>>) -> BTreeMap<String, f64> {
    let mut total: BTreeMap<String, f64> = BTreeMap::new();
    for scores in per_word {
        for (id, score) in scores {
            *total.entry(id).or_insert(0.0) += score;
        }
    }
    total
}

/// Whether `text` holds `needle` (ASCII, lowercase) ignoring ASCII case: a
/// cheap test that rules a turn out before it is normalized.
fn contains_ascii_ci(text: &str, needle: &str) -> bool {
    let (hay, needle) = (text.as_bytes(), needle.as_bytes());
    let Some(&first) = needle.first() else {
        return true;
    };
    if hay.len() < needle.len() {
        return false;
    }
    let upper = first.to_ascii_uppercase();
    (0..=hay.len() - needle.len()).any(|at| {
        let b = hay[at];
        (b == first || b == upper) && hay[at..at + needle.len()].eq_ignore_ascii_case(needle)
    })
}

/// A ranked hit without its details ([`SessionIndexStore::rank_session_index`]):
/// what the ranking decided, nothing read from the entry.
///
/// [`SessionIndexStore::rank_session_index`]: crate::history::SessionIndexStore::rank_session_index
pub(crate) fn ranked_hit(session_id: &str, rank: IndexRank, score: f64) -> SessionIndexHit {
    SessionIndexHit {
        session_id: session_id.to_string(),
        #[allow(clippy::cast_possible_truncation)] // a score, reported, never compared exactly
        score: score as f32,
        tier: rank.tier,
        phrase: rank.phrase,
        matched_turn_index: None,
        matched_kind: None,
        snippet: String::new(),
        metadata: SessionIndexMetadata::default(),
    }
}

/// Whether `hit` carries its details already (every entry has an update
/// time; a [`ranked_hit`] has none).
pub(crate) fn has_details(hit: &SessionIndexHit) -> bool {
    !hit.metadata.updated_at.is_empty()
}

/// The rank a ranked hit was given, read back from its tier and phrase
/// flag: where its details look for its turn. The score is the index's
/// (SDS-AREQ17) and no longer says whether an observed match needed the URL
/// list, so an observed hit looks in every class but the URL list first
/// ([`index_hit`] then falls back to the first turn holding the query's
/// first word, which finds a URL-list match).
pub(crate) fn rank_of_hit(hit: &SessionIndexHit) -> IndexRank {
    let step = match hit.tier {
        MatchTier::Created => Some(0),
        MatchTier::Authored => Some(1),
        MatchTier::Observed => Some(2),
        MatchTier::Scattered => None,
    };
    index_rank_at(step, hit.phrase)
}

/// The most threads a search decodes the entries of its page on.
const PAGE_DECODE_THREADS: usize = 8;

/// `f` applied to each of `items`, in order, on up to
/// [`PAGE_DECODE_THREADS`] scoped threads: decompressing and parsing the
/// entries of a search's page is the one per-hit cost left once ranking
/// reads only the index, and the entries are independent.
pub(crate) fn map_in_parallel<T: Sync, U: Send>(items: &[T], f: impl Fn(&T) -> U + Sync) -> Vec<U> {
    let threads = std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get)
        .min(PAGE_DECODE_THREADS)
        .min(items.len());
    if threads <= 1 {
        return items.iter().map(&f).collect();
    }
    let chunk = items.len().div_ceil(threads);
    std::thread::scope(|scope| {
        let workers: Vec<_> = items
            .chunks(chunk)
            .map(|part| scope.spawn(|| part.iter().map(&f).collect::<Vec<U>>()))
            .collect();
        workers
            .into_iter()
            .flat_map(|worker| match worker.join() {
                Ok(done) => done,
                Err(panic) => std::panic::resume_unwind(panic),
            })
            .collect()
    })
}

/// The hit of a candidate ranked `rank`, from its decoded entry: the
/// metadata, and the turn and snippet of the match, the first turn of the
/// rank's classes that holds the query (as a phrase first, when the rank is
/// one), else the first that holds its first word, else the title. Only the
/// hits of the page a search returns are decoded.
pub(crate) fn index_hit(
    session: &DecryptedChatSession,
    plan: &QueryPlan,
    rank: IndexRank,
    score: f32,
) -> SessionIndexHit {
    let kinds = turn_kinds(session);
    let in_classes = |kind: IndexedTurnKind| {
        rank.classes & crate::history::segments::TextClass::of_kind(kind).bit() != 0
    };
    let title_counts = in_classes(IndexedTurnKind::Metadata);
    let mut found: Option<(Option<u32>, IndexedTurnKind, &str)> = None;
    // Phrase matches first when the rank is a phrase match, then any match
    // of every word.
    let passes: &[bool] = if rank.phrase {
        &[true, false]
    } else {
        &[false]
    };
    'passes: for &want_phrase in passes {
        if title_counts {
            let title = normalize_for_match(&session.payload.title);
            if let Some(phrase) = plan.match_text_in(&title, &session.payload.title) {
                if phrase || !want_phrase {
                    found = Some((None, IndexedTurnKind::Metadata, &session.payload.title));
                    break 'passes;
                }
            }
        }
        for (turn, kind) in session.payload.turns.iter().zip(kinds.iter().copied()) {
            if !in_classes(kind) {
                continue;
            }
            // A turn without the first word cannot match (unless an
            // identifier phrase can stand for it): skip it before paying for
            // its normalized copy.
            if !plan.has_part_phrases()
                && plan
                    .words
                    .first()
                    .is_some_and(|word| word.is_ascii() && !contains_ascii_ci(&turn.content, word))
            {
                continue;
            }
            let normalized = normalize_for_match(&turn.content);
            if let Some(phrase) = plan.match_text_in(&normalized, &turn.content) {
                if phrase || !want_phrase {
                    found = Some((Some(turn.turn_index), kind, &turn.content));
                    break 'passes;
                }
            }
        }
    }
    let (turn_index, kind, source) = found.unwrap_or_else(|| {
        let first = plan.words.first().map(String::as_str).unwrap_or_default();
        session
            .payload
            .turns
            .iter()
            .zip(kinds.iter().copied())
            .find(|(turn, _)| !first.is_empty() && turn.content.to_lowercase().contains(first))
            .map_or(
                (
                    None,
                    IndexedTurnKind::Metadata,
                    session.payload.title.as_str(),
                ),
                |(turn, kind)| (Some(turn.turn_index), kind, turn.content.as_str()),
            )
    });
    SessionIndexHit {
        session_id: session.session_id.clone(),
        score,
        tier: rank.tier,
        phrase: rank.phrase,
        matched_turn_index: turn_index,
        matched_kind: Some(kind),
        snippet: snippet_around(source, plan.needle(), SNIPPET_CHARS),
        metadata: SessionIndexMetadata::read_back(session),
    }
}

/// The excerpt of `session` around `query` (see
/// [`EncryptedChatHistoryStore::session_index_excerpt`]).
pub(crate) fn excerpt_of(
    session: &DecryptedChatSession,
    query: &str,
    context: usize,
    max_windows: usize,
) -> SessionIndexExcerpt {
    excerpt_with(session, &QueryPlan::new(query.trim()), context, max_windows)
}

/// [`excerpt_of`] for a store with `features` (identifier parts match as
/// a search with them does).
pub(crate) fn excerpt_for_features(
    session: &DecryptedChatSession,
    query: &str,
    context: usize,
    max_windows: usize,
    features: crate::history::HistoryIndexFeatures,
) -> SessionIndexExcerpt {
    excerpt_with(
        session,
        &QueryPlan::for_features(query.trim(), features),
        context,
        max_windows,
    )
}

fn excerpt_with(
    session: &DecryptedChatSession,
    plan: &QueryPlan,
    context: usize,
    max_windows: usize,
) -> SessionIndexExcerpt {
    let kinds = turn_kinds(session);
    let turns = &session.payload.turns;
    let mut matches = Vec::new();
    for (i, turn) in turns.iter().enumerate() {
        if plan.phrase.is_empty() {
            break;
        }
        if let Some(phrase) = plan.match_text_in(&normalize_for_match(&turn.content), &turn.content)
        {
            matches.push((i, phrase));
        }
    }
    let windows = matches
        .iter()
        .take(max_windows.max(1))
        .map(|&(i, phrase)| {
            let start = i.saturating_sub(context);
            let end = (i + context + 1).min(turns.len());
            SessionExcerptWindow {
                matched_turn_index: turns[i].turn_index,
                tier: kinds[i].tier(),
                phrase,
                turns: (start..end)
                    .map(|j| SessionExcerptTurn {
                        turn_index: turns[j].turn_index,
                        kind: kinds[j],
                        created_at: turns[j].created_at.clone(),
                        text: if j == i {
                            snippet_around(&turns[j].content, plan.needle(), 3 * SNIPPET_CHARS)
                        } else {
                            truncate_chars(&collapse_whitespace(&turns[j].content), SNIPPET_CHARS)
                        },
                        matched: j == i,
                    })
                    .collect(),
            }
        })
        .collect();
    SessionIndexExcerpt {
        metadata: SessionIndexMetadata::read_back(session),
        total_matches: matches.len(),
        windows,
    }
}

/// The entry payload a document renders to (turns, kinds, metadata).
pub(crate) fn entry_payload(doc: &SessionIndexDocument) -> ChatConversationPayload {
    let mut builder = EntryBuilder::new(doc.metadata.clone());
    builder.add_urls(&doc.urls);
    for entry in &doc.entries {
        builder.push(entry);
    }
    builder.finish()
}

/// The summary an entry is stored with: its title, its first turn's first
/// 160 characters and its model.
pub(crate) fn entry_summary(payload: &ChatConversationPayload) -> ChatSessionSummary {
    ChatSessionSummary {
        title: payload.title.clone(),
        preview_snippet: payload
            .turns
            .first()
            .map(|t| truncate_chars(&t.content, 160))
            .unwrap_or_default(),
        model: payload.model.clone(),
        tags: Vec::new(),
    }
}

/// What an append writes back to the entry `stored` (recording sequence
/// `stored_seq`): the payload with the new events, how many text turns it
/// adds, and the sequence the written entry covers. Shared by the SDS8, SDS3 and PostgreSQL stores.
pub(crate) fn append_payload(
    append: &SessionIndexAppend,
    stored: &DecryptedChatSession,
    stored_seq: i64,
) -> (ChatConversationPayload, usize, i64) {
    let mut builder = EntryBuilder::resume(stored);
    let before = builder.text_turns();
    builder.metadata.merge_from(&append.metadata);
    builder.add_urls(&append.urls);
    for entry in &append.entries {
        if let (Some(idx), Some(last)) = (entry.event_idx, builder.last_event_idx) {
            if idx <= last {
                continue;
            }
        }
        builder.push(entry);
    }
    let added = builder.text_turns() - before;
    let payload = builder.finish();
    let source_seq = if stored_seq == PENDING_SOURCE_SEQ {
        PENDING_SOURCE_SEQ
    } else {
        append.source_seq.max(stored_seq)
    };
    (payload, added, source_seq)
}

/// The provider an appended entry is written under (see [`payload_agent`]).
pub(crate) fn appended_agent(
    payload: &ChatConversationPayload,
    stored: &DecryptedChatSession,
) -> String {
    payload_agent(payload, stored)
}

/// The created/updated times an entry row carries (see [`payload_time`]).
pub(crate) fn entry_times(payload: &ChatConversationPayload) -> (String, String) {
    (
        payload_time(payload, "created_at"),
        payload_time(payload, "updated_at"),
    )
}

/// The sealed row of an entry as read, not yet decrypted
/// ([`read_entry_row`]).
struct StoredEntryRow {
    row: sqlx::any::AnyRow,
    /// The content hash the row holds: an append's compare-and-set guard.
    content_hash: Vec<u8>,
    /// The recording sequence the entry covers.
    source_seq: i64,
}

/// The sealed row of the entry of `session_id` in `org_id`, if any. Only
/// fetches; decrypting it is left to the caller, which can do it after the
/// reading transaction has ended.
async fn read_entry_row(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    session_id: &str,
) -> ChatHistoryResult<Option<StoredEntryRow>> {
    let sql = portable_conn(
        conn,
        &format!(
            "SELECT {ENTRY_COLUMNS}, index_source_seq FROM chat_sessions \
             WHERE session_id = ? AND org_id = ? AND session_kind = 'coding'"
        ),
    );
    let Some(row) = sqlx::query(&sql)
        .bind(session_id)
        .bind(org_id)
        .fetch_optional(&mut *conn)
        .await?
    else {
        return Ok(None);
    };
    let content_hash: Vec<u8> = row.try_get("content_hash")?;
    let source_seq = row.try_get::<Option<i64>, _>("index_source_seq")?.unwrap_or(0);
    Ok(Some(StoredEntryRow {
        row,
        content_hash,
        source_seq,
    }))
}

/// What an append writes back to an entry, built from the entry as read
/// ([`EncryptedChatHistoryStore::build_session_index_append`]).
struct PreparedSessionIndexAppend {
    payload: ChatConversationPayload,
    sealed: SealedEntry,
    /// The recording sequence the written entry covers.
    source_seq: i64,
    /// The content hash the entry was read with: the compare-and-set's guard.
    expected_hash: Vec<u8>,
    /// The `index_source_seq` the entry was read with (`NULL` as `0`): the
    /// guard's other half.
    expected_source_seq: i64,
    /// The text turns the append adds.
    added: usize,
}

/// An entry sealed for writing.
pub(crate) struct SealedEntry {
    provider: String,
    content_hash: Vec<u8>,
    summary_blob: Vec<u8>,
    payload_blob: Vec<u8>,
    uncompressed_bytes: usize,
    compressed_bytes: usize,
}

/// The provider an appended entry is sealed under: the merged metadata's
/// agent, else the stored one.
fn payload_agent(payload: &ChatConversationPayload, stored: &DecryptedChatSession) -> String {
    payload
        .extra_metadata
        .get("agent")
        .filter(|a| !a.is_empty())
        .cloned()
        .unwrap_or_else(|| stored.provider.clone())
}

/// The created/updated time the builder kept in the payload.
fn payload_time(payload: &ChatConversationPayload, key: &str) -> String {
    let raw = payload.extra_metadata.get(key).cloned().unwrap_or_default();
    if raw.is_empty() {
        format_chat_timestamp(Utc::now())
    } else {
        normalize_chat_timestamp(&raw)
    }
}

/// Builds an entry's payload: the three header turns, then the events.
struct EntryBuilder {
    metadata: SessionIndexMetadata,
    turns: Vec<ChatTurn>,
    kinds: String,
    urls: Vec<String>,
    url_set: BTreeSet<String>,
    text_bytes: usize,
    truncated: bool,
    last_event_idx: Option<u32>,
    extra: BTreeMap<String, String>,
}

impl EntryBuilder {
    fn new(metadata: SessionIndexMetadata) -> Self {
        Self {
            metadata,
            turns: Vec::new(),
            kinds: String::new(),
            urls: Vec::new(),
            url_set: BTreeSet::new(),
            text_bytes: 0,
            truncated: false,
            last_event_idx: None,
            extra: BTreeMap::new(),
        }
    }

    /// Continue an entry that is stored.
    fn resume(stored: &DecryptedChatSession) -> Self {
        let extra = stored.payload.extra_metadata.clone();
        let mut builder = Self::new(SessionIndexMetadata::read_back(stored));
        let kinds = turn_kinds(stored);
        for (turn, kind) in stored.payload.turns.iter().zip(kinds).skip(FIRST_EVENT_TURN as usize) {
            builder.turns.push(turn.clone());
            builder.kinds.push(kind.code());
            builder.text_bytes += turn.content.len();
        }
        if let Some(urls) = stored.payload.turns.get(URLS_TURN as usize) {
            let listed = listed_lines(&urls.content, URLS_HEADER);
            builder.add_urls(&listed);
        }
        builder.truncated = extra.get(keys::TRUNCATED).is_some_and(|v| v == "true");
        builder.last_event_idx = extra.get(keys::LAST_EVENT_IDX).and_then(|v| v.parse().ok());
        builder.extra = extra;
        builder
    }

    /// Event turns so far.
    fn text_turns(&self) -> usize {
        self.turns.len()
    }

    fn add_urls(&mut self, urls: &[String]) {
        for url in urls {
            if self.urls.len() >= SESSION_INDEX_MAX_URLS {
                break;
            }
            if self.url_set.insert(url.clone()) {
                self.urls.push(url.clone());
            }
        }
    }

    /// Add one event; an event whose text is empty, or for which the entry's
    /// text bound left no room, adds no turn (it still counts as indexed).
    fn push(&mut self, entry: &SessionIndexEntry) {
        if let Some(idx) = entry.event_idx {
            self.last_event_idx = Some(self.last_event_idx.map_or(idx, |last| last.max(idx)));
        }
        let text = truncate_for_index(entry.kind, &entry.text);
        let urls = extract_urls(&entry.text);
        self.add_urls(&urls);
        if text.trim().is_empty() {
            return;
        }
        if self.text_bytes + text.len() > SESSION_INDEX_MAX_TEXT_BYTES {
            self.truncated = true;
            return;
        }
        self.text_bytes += text.len();
        self.turns.push(ChatTurn {
            turn_index: 0,
            role: entry.kind.role(),
            content: text,
            created_at: entry.created_at.clone(),
            model: None,
            citations: Vec::new(),
        });
        self.kinds.push(entry.kind.code());
    }

    fn finish(mut self) -> ChatConversationPayload {
        let metadata_text = self.metadata.render();
        let mut urls_text = String::new();
        if !self.urls.is_empty() {
            urls_text.push_str(URLS_HEADER);
            for url in &self.urls {
                urls_text.push('\n');
                urls_text.push_str(url);
            }
        }
        let header = [
            (IndexedTurnKind::Metadata, metadata_text),
            (
                IndexedTurnKind::LinkedPullRequest,
                self.metadata.render_pull_requests(),
            ),
            (IndexedTurnKind::Urls, urls_text),
        ];
        let mut turns = Vec::with_capacity(self.turns.len() + header.len());
        let mut kinds = String::with_capacity(self.kinds.len() + header.len());
        for (kind, content) in header {
            turns.push(ChatTurn {
                turn_index: 0,
                role: kind.role(),
                content,
                created_at: None,
                model: None,
                citations: Vec::new(),
            });
            kinds.push(kind.code());
        }
        turns.append(&mut self.turns);
        kinds.push_str(&self.kinds);
        for (i, turn) in turns.iter_mut().enumerate() {
            turn.turn_index = u32::try_from(i).unwrap_or(u32::MAX);
        }
        let mut extra = std::mem::take(&mut self.extra);
        extra.insert(keys::SESSION_KIND.to_string(), "coding".to_string());
        self.metadata.write_extra(&mut extra);
        extra.insert(keys::TURN_KINDS.to_string(), kinds);
        extra.insert(keys::TEXT_BYTES.to_string(), self.text_bytes.to_string());
        if self.truncated {
            extra.insert(keys::TRUNCATED.to_string(), "true".to_string());
        } else {
            extra.remove(keys::TRUNCATED);
        }
        match self.last_event_idx {
            Some(idx) => extra.insert(keys::LAST_EVENT_IDX.to_string(), idx.to_string()),
            None => extra.remove(keys::LAST_EVENT_IDX),
        };
        extra.insert("agent".to_string(), self.metadata.agent.clone());
        extra.insert("created_at".to_string(), self.metadata.created_at.clone());
        extra.insert("updated_at".to_string(), self.metadata.updated_at.clone());
        ChatConversationPayload {
            title: self.metadata.title.clone(),
            provider_url: None,
            model: self.metadata.model.clone(),
            turns,
            extra_metadata: extra,
        }
    }
}

/// A signed tenant transaction on `db`, its error as a store error.
async fn begin_tenant_tx<'a>(
    db: &'a crate::Database,
    org_id: &str,
) -> ChatHistoryResult<sqlx::Transaction<'a, sqlx::Any>> {
    db.begin_tenant_tx(org_id).await.map_err(|error| match error {
        crate::Error::Database(error) => ChatHistoryError::Database(error),
        other => ChatHistoryError::DatabaseOpen(other.to_string()),
    })
}

/// The `limit` most recently updated session-index entries of `org_id`.
async fn recent_entries(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    limit: usize,
) -> ChatHistoryResult<Vec<sqlx::any::AnyRow>> {
    let sql = portable_conn(
        conn,
        &format!(
            "SELECT {ENTRY_COLUMNS} FROM chat_sessions \
             WHERE org_id = ? AND session_kind = 'coding' AND index_source_seq IS NOT NULL \
             ORDER BY updated_at DESC, session_id ASC LIMIT ?"
        ),
    );
    Ok(sqlx::query(&sql)
        .bind(org_id)
        .bind(i64::try_from(limit).unwrap_or(i64::MAX))
        .fetch_all(&mut *conn)
        .await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_index_rank_takes_the_strongest_classes_holding_every_word() {
        use crate::history::segments::TextClass::{Authored, Created, Observed, Urls};
        let rank = |words: &[ClassMask], phrase: ClassMask| {
            index_rank(&IndexEvidence {
                words: words.to_vec(),
                phrase,
            })
        };
        let created = rank(&[Created.bit()], Created.bit());
        assert_eq!(
            (created.tier, created.phrase, created.event),
            (MatchTier::Created, true, true)
        );
        // One word created, the other authored: authored, as both are in
        // created or authored text.
        let authored = rank(&[Created.bit(), Authored.bit()], 0);
        assert_eq!(authored.tier, MatchTier::Authored);
        assert!(!authored.phrase);
        // The phrase counts only inside the tier's classes.
        let observed = rank(&[Observed.bit() | Urls.bit()], Urls.bit());
        assert_eq!(
            (observed.tier, observed.phrase, observed.event),
            (MatchTier::Observed, false, true)
        );
        let url = rank(&[Urls.bit()], Urls.bit());
        assert_eq!(
            (url.tier, url.phrase, url.event),
            (MatchTier::Observed, true, false)
        );
        let substring_only = rank(&[0], 0);
        assert_eq!(substring_only.tier, MatchTier::Scattered);
        assert_eq!(rank(&[], 0).tier, MatchTier::Scattered);
    }

    #[test]
    fn a_ranked_hit_gives_its_rank_back() {
        for step in [Some(0), Some(1), Some(2), Some(3), None] {
            for phrase in [false, true] {
                let rank = index_rank_at(step, phrase);
                let hit = ranked_hit("s", rank, 1.5);
                // An observed match that needed the URL list reads back as
                // one that did not: the score no longer carries that bit.
                let expected = index_rank_at(if step == Some(3) { Some(2) } else { step }, phrase);
                assert_eq!(rank_of_hit(&hit), expected, "{step:?} {phrase}");
                assert!(!has_details(&hit));
            }
        }
    }

    #[test]
    fn the_ascii_prefilter_ignores_case_only() {
        assert!(contains_ascii_ci("The Heron flew", "heron"));
        assert!(contains_ascii_ci("HERON", "heron"));
        assert!(!contains_ascii_ci("her on", "heron"));
        assert!(!contains_ascii_ci("he", "heron"));
        assert!(contains_ascii_ci("anything", ""));
    }

    #[test]
    fn index_candidates_rank_by_score_then_recency_then_id() {
        let candidate =
            |id: &str, updated: &str, agent: &str, step: Option<usize>| IndexCandidate {
                session_id: id.to_string(),
                updated_at: updated.to_string(),
                agent: agent.to_string(),
                rank: index_rank_at(step, false),
            };
        let query = |agent: Option<&str>, limit: usize| SessionIndexQuery {
            query: "q".to_string(),
            agent: agent.map(str::to_string),
            limit,
        };
        let all = vec![
            candidate("s-old-created", "2026-01-01T00:00:00Z", "codex", Some(0)),
            candidate("s-new-observed", "2026-03-01T00:00:00Z", "codex", Some(2)),
            candidate("s-b", "2026-02-01T00:00:00Z", "claude-code", Some(1)),
            candidate("s-a", "2026-02-01T00:00:00Z", "codex", Some(1)),
            candidate("s-scattered", "2026-04-01T00:00:00Z", "codex", None),
        ];
        // The index's scores (SDS-AREQ17); the scattered candidate has
        // none, so 0. The older created candidate outscores the newer ones.
        let scores: BTreeMap<String, f64> = [
            ("s-old-created", 8.0),
            ("s-a", 4.0),
            ("s-b", 4.0),
            ("s-new-observed", 2.0),
        ]
        .into_iter()
        .map(|(id, score)| (id.to_string(), score))
        .collect();
        let order = |ranked: Vec<(IndexCandidate, IndexRank, f64)>| {
            ranked.into_iter().map(|(c, _, _)| c.session_id).collect::<Vec<_>>()
        };
        assert_eq!(
            order(rank_index_candidates(
                all.clone(),
                &scores,
                &query(None, 10)
            )),
            [
                "s-old-created",
                "s-a",
                "s-b",
                "s-new-observed",
                "s-scattered"
            ]
        );
        assert_eq!(
            order(rank_index_candidates(
                all.clone(),
                &scores,
                &query(Some("claude-code"), 10)
            )),
            ["s-b"]
        );
        assert_eq!(
            order(rank_index_candidates(all, &scores, &query(None, 2))),
            ["s-old-created", "s-a"]
        );
    }

    #[test]
    fn urls_are_extracted_without_trailing_punctuation() {
        let text = "see https://github.com/example-org/demo/pull/7. and (http://a.example/x), \
                    \"https://b.example/y?z=1\" https:// nothing";
        assert_eq!(
            extract_urls(text),
            vec![
                "https://github.com/example-org/demo/pull/7".to_string(),
                "http://a.example/x".to_string(),
                "https://b.example/y?z=1".to_string(),
            ]
        );
    }

    #[test]
    fn tool_output_keeps_head_and_tail() {
        let text = format!("{}MIDDLE{}", "a".repeat(5000), "z".repeat(5000));
        let kept = truncate_for_index(IndexedTurnKind::ToolResult, &text);
        assert!(kept.starts_with("aaaa"));
        assert!(kept.ends_with("zzzz"));
        assert!(!kept.contains("MIDDLE"));
        assert!(kept.contains("characters not indexed"));
    }

    #[test]
    fn a_created_match_outranks_an_authored_and_an_observed_one() {
        let make = |tier, phrase| SessionMatch {
            tier,
            phrase,
            turn_index: None,
            kind: None,
            occurrences: 1,
            snippet_source: String::new(),
        };
        let created = score(&make(MatchTier::Created, true));
        let authored = score(&make(MatchTier::Authored, true));
        let observed = score(&make(MatchTier::Observed, true));
        let observed_many = score(&SessionMatch {
            occurrences: 50,
            ..make(MatchTier::Observed, true)
        });
        assert!(created > authored && authored > observed);
        assert!(authored > observed_many, "occurrences never lift a tier");
        assert!(score(&make(MatchTier::Authored, true)) > score(&make(MatchTier::Authored, false)));
        assert!(created < 1.0);
    }

    fn doc(org: &str, session: &str, text: &str) -> SessionIndexDocument {
        SessionIndexDocument {
            org_id: org.to_string(),
            session_id: session.to_string(),
            metadata: SessionIndexMetadata {
                title: "unit".to_string(),
                agent: "codex".to_string(),
                created_at: "2026-10-01T10:00:00Z".to_string(),
                updated_at: "2026-10-01T10:00:00Z".to_string(),
                ..SessionIndexMetadata::default()
            },
            entries: vec![SessionIndexEntry {
                event_idx: Some(1),
                kind: IndexedTurnKind::UserMessage,
                text: text.to_string(),
                created_at: None,
            }],
            urls: Vec::new(),
            source_seq: 1,
        }
    }

    /// The turn texts of the entry of `session` in `org`, if it has one.
    async fn entry_texts(
        store: &EncryptedChatHistoryStore,
        db: &crate::Database,
        org: &str,
        session: &str,
    ) -> Option<Vec<String>> {
        let mut conn = db.pool().acquire().await.expect("connection");
        store
            .session_index_entry(&mut conn, org, session)
            .await
            .expect("entry")
            .map(|entry| entry.payload.turns.into_iter().map(|turn| turn.content).collect())
    }

    /// FSA13 (Fleet-Session-Archive.md §4 "How a rebuild writes"): a
    /// replacement through the server's rebuild path leaves exactly the entry
    /// of a replacement in one transaction, no longer finds the text the new
    /// entry dropped, and refuses another tenant's id without writing
    /// anything. On a SQLite file.
    #[tokio::test]
    async fn a_replacement_in_batches_equals_one_in_a_single_transaction() {
        let dir = tempfile::tempdir().expect("dir");
        let url =
            crate::connection::sqlite_url_from_path(&dir.path().join("index.sqlite")).expect("url");
        let db = crate::Database::open(&url, &crate::PoolConfig::default()).await.expect("db");
        let store = EncryptedChatHistoryStore::open_with_master_key(
            db.pool().clone(),
            SymmetricKey::from_bytes([9; KEY_LEN]),
        )
        .await
        .expect("store");
        let old = "the walrus plan about pelican migrations";
        let new = "the walrus plan about heron migrations and otters";
        {
            let mut conn = db.pool().acquire().await.expect("connection");
            store
                .replace_session_index(&mut conn, &doc("org-a", "single", new))
                .await
                .expect("single transaction");
        }
        for text in [old, new] {
            let prepared =
                store.prepare_session_index(&doc("org-a", "batched", text)).expect("prepare");
            store
                .replace_session_index_in_batches(&db, &prepared, 7)
                .await
                .expect("in batches");
        }
        let batched = entry_texts(&store, &db, "org-a", "batched").await;
        assert!(batched.is_some(), "the entry is written");
        assert_eq!(
            batched,
            entry_texts(&store, &db, "org-a", "single").await,
            "the same entry as one transaction"
        );
        let covered: Option<i64> = sqlx::query_scalar(
            "SELECT index_source_seq FROM chat_sessions WHERE session_id = 'batched'",
        )
        .fetch_one(db.pool())
        .await
        .expect("entry row");
        assert_eq!(
            covered,
            Some(1),
            "the recording sequence is set once the entry is written"
        );
        let mut conn = db.pool().acquire().await.expect("connection");
        let search = |q: &str| SessionIndexQuery {
            query: q.to_string(),
            agent: None,
            limit: 5,
        };
        let otters = store
            .search_session_index(&mut conn, "org-a", &search("otters"))
            .await
            .expect("otters");
        let mut ids: Vec<&str> = otters.hits.iter().map(|hit| hit.session_id.as_str()).collect();
        ids.sort_unstable();
        assert_eq!(ids, ["batched", "single"]);
        let pelican = store
            .search_session_index(&mut conn, "org-a", &search("pelican"))
            .await
            .expect("pelican");
        assert!(pelican.hits.is_empty(), "{:?}", pelican.hits);
        drop(conn);

        // Another tenant's id: refused, and nothing of it is written.
        let prepared = store
            .prepare_session_index(&doc("org-b", "batched", "a heron of another tenant"))
            .expect("prepare");
        let refused = store.replace_session_index_in_batches(&db, &prepared, 7).await;
        assert!(
            matches!(refused, Err(ChatHistoryError::InvalidArgument(_))),
            "{refused:?}"
        );
        assert_eq!(entry_texts(&store, &db, "org-b", "batched").await, None);
        assert_eq!(
            entry_texts(&store, &db, "org-a", "batched").await,
            entry_texts(&store, &db, "org-a", "single").await,
            "org A's entry is untouched"
        );
        db.close().await;
    }

    /// FSA13 (Fleet-Session-Archive.md §4 "How a rebuild writes"): a
    /// replacement that stops after writing its entry and before marking it
    /// covered (a trigger refuses the mark, as a crash between the two
    /// transactions would stop it) leaves its entry marked
    /// [`PENDING_SOURCE_SEQ`], so it is in the catch-up backlog; a live
    /// append to it keeps it there instead of marking it covered; and one
    /// completed replacement takes it out, with exactly the entry of a
    /// replacement in one transaction. The trigger is the only stand-in:
    /// SQLite cannot be killed between two commits of one test process.
    #[tokio::test]
    async fn an_interrupted_replacement_stays_in_the_backlog_until_one_completes() {
        let dir = tempfile::tempdir().expect("dir");
        let url =
            crate::connection::sqlite_url_from_path(&dir.path().join("index.sqlite")).expect("url");
        let db = crate::Database::open(&url, &crate::PoolConfig::default()).await.expect("db");
        let store = EncryptedChatHistoryStore::open_with_master_key(
            db.pool().clone(),
            SymmetricKey::from_bytes([9; KEY_LEN]),
        )
        .await
        .expect("store");
        async fn backlog(db: &crate::Database) -> Vec<String> {
            let mut conn = db.pool().acquire().await.expect("connection");
            EncryptedChatHistoryStore::session_index_backlog(&mut conn, "org-a", true, 10)
                .await
                .expect("backlog")
                .into_iter()
                .map(|item| item.session_id)
                .collect()
        }
        async fn covered(db: &crate::Database) -> Option<i64> {
            sqlx::query_scalar(
                "SELECT index_source_seq FROM chat_sessions WHERE session_id = 'stopped'",
            )
            .fetch_one(db.pool())
            .await
            .expect("entry row")
        }
        // A rowless recording at sequence 1, its entry complete.
        sqlx::query(
            "INSERT INTO recordings_index (session_id, events_ahr_path, acknowledged_seq) \
             VALUES ('stopped', 'events.ahr', 1)",
        )
        .execute(db.pool())
        .await
        .expect("recording row");
        let first = doc("org-a", "stopped", "the walrus plan about heron migrations");
        let prepared = store.prepare_session_index(&first).expect("prepare");
        store
            .replace_session_index_in_batches(&db, &prepared, 7)
            .await
            .expect("in batches");
        assert!(
            backlog(&db).await.is_empty(),
            "a complete entry is not stale"
        );

        // A second replacement stops part-way: the database refuses to mark
        // its entry covered, as a crash after the entry's write would leave
        // it. Writing the entry pending (and the append below, which keeps
        // it pending) is let through.
        sqlx::query(
            "CREATE TRIGGER fsa13_stop BEFORE UPDATE OF index_source_seq ON chat_sessions \
             WHEN NEW.session_id = 'stopped' AND NEW.index_source_seq >= 0 \
             BEGIN SELECT RAISE(ABORT, 'stopped part-way'); END",
        )
        .execute(db.pool())
        .await
        .expect("trigger");
        let second = doc(
            "org-a",
            "stopped",
            "the walrus plan about pelican and cormorant migrations",
        );
        let prepared = store.prepare_session_index(&second).expect("prepare");
        let stopped = store.replace_session_index_in_batches(&db, &prepared, 7).await;
        assert!(stopped.is_err(), "the trigger stopped it: {stopped:?}");
        assert_eq!(
            covered(&db).await,
            Some(PENDING_SOURCE_SEQ),
            "the entry stays marked"
        );
        assert_eq!(backlog(&db).await, ["stopped"]);

        // A live append to the pending entry keeps it pending.
        let otters = SessionIndexEntry {
            event_idx: Some(2),
            kind: IndexedTurnKind::UserMessage,
            text: "and the otters".to_string(),
            created_at: None,
        };
        let appended = {
            let mut conn = db.pool().acquire().await.expect("connection");
            store
                .append_session_index(
                    &mut conn,
                    &SessionIndexAppend {
                        org_id: "org-a".to_string(),
                        session_id: "stopped".to_string(),
                        entries: vec![otters.clone()],
                        source_seq: 2,
                        ..SessionIndexAppend::default()
                    },
                )
                .await
                .expect("append")
        };
        assert!(
            matches!(appended, SessionIndexAppendOutcome::Appended { .. }),
            "{appended:?}"
        );
        assert_eq!(covered(&db).await, Some(PENDING_SOURCE_SEQ));
        sqlx::query("DROP TRIGGER fsa13_stop")
            .execute(db.pool())
            .await
            .expect("drop trigger");
        sqlx::query(
            "UPDATE recordings_index SET acknowledged_seq = 2 WHERE session_id = 'stopped'",
        )
        .execute(db.pool())
        .await
        .expect("recording advanced");
        assert_eq!(
            backlog(&db).await,
            ["stopped"],
            "still stale after the append"
        );

        // The catch-up's rebuild completes: out of the backlog, the entry
        // that of a replacement in one transaction.
        let mut rebuilt = second.clone();
        rebuilt.entries.push(otters);
        rebuilt.source_seq = 2;
        let prepared = store.prepare_session_index(&rebuilt).expect("prepare");
        store
            .replace_session_index_in_batches(&db, &prepared, 7)
            .await
            .expect("in batches");
        assert_eq!(covered(&db).await, Some(2));
        assert!(backlog(&db).await.is_empty(), "rebuilt once, then current");
        let mut reference = rebuilt.clone();
        reference.session_id = "reference".to_string();
        {
            let mut conn = db.pool().acquire().await.expect("connection");
            store
                .replace_session_index(&mut conn, &reference)
                .await
                .expect("single transaction");
        }
        assert_eq!(
            entry_texts(&store, &db, "org-a", "stopped").await,
            entry_texts(&store, &db, "org-a", "reference").await
        );
        db.close().await;
    }

    #[tokio::test]
    async fn entries_belong_to_their_tenant() {
        let db = crate::Database::open_in_memory().await.expect("database");
        let store = EncryptedChatHistoryStore::open_with_master_key(
            db.pool().clone(),
            SymmetricKey::from_bytes([7; KEY_LEN]),
        )
        .await
        .expect("store");
        let mut conn = db.pool().acquire().await.expect("connection");
        store
            .replace_session_index(&mut conn, &doc("org-a", "s-1", "the walrus plan"))
            .await
            .expect("org A writes its entry");
        let refused = store
            .replace_session_index(&mut conn, &doc("org-b", "s-1", "the heron plan"))
            .await;
        assert!(
            matches!(refused, Err(ChatHistoryError::InvalidArgument(_))),
            "{refused:?}"
        );
        let query = |q: &str| SessionIndexQuery {
            query: q.to_string(),
            agent: None,
            limit: 5,
        };
        let a = store
            .search_session_index(&mut conn, "org-a", &query("walrus"))
            .await
            .expect("a");
        assert_eq!(a.hits.len(), 1);
        let b = store
            .search_session_index(&mut conn, "org-b", &query("walrus"))
            .await
            .expect("b");
        assert!(b.hits.is_empty());
        let heron = store
            .search_session_index(&mut conn, "org-a", &query("heron"))
            .await
            .expect("heron");
        assert!(
            heron.hits.is_empty(),
            "org B's text never reached org A's entry"
        );
        let missing = store
            .append_session_index(
                &mut conn,
                &SessionIndexAppend {
                    org_id: "org-a".to_string(),
                    session_id: "s-2".to_string(),
                    ..SessionIndexAppend::default()
                },
            )
            .await
            .expect("append");
        assert_eq!(missing, SessionIndexAppendOutcome::Missing);
    }

    /// An append's compare-and-set guards the entry's recording sequence as
    /// well as its content hash (Fleet-Session-Archive.md §4 "How a rebuild
    /// writes"). The append reads the entry, then a rebuild writes content
    /// identical to what it read but marks the entry pending
    /// ([`PENDING_SOURCE_SEQ`]), as a rebuild's first step does before it
    /// marks the entry covered. The append must lose the race and read
    /// again; a guard on the hash alone let it mark the entry covered
    /// mid-rebuild, hiding it from catch-up.
    #[tokio::test]
    async fn an_append_loses_its_compare_and_set_to_a_rebuild_that_marked_the_entry_pending() {
        let dir = tempfile::tempdir().expect("dir");
        let url =
            crate::connection::sqlite_url_from_path(&dir.path().join("index.sqlite")).expect("url");
        let db = crate::Database::open(&url, &crate::PoolConfig::default()).await.expect("db");
        let store = EncryptedChatHistoryStore::open_with_master_key(
            db.pool().clone(),
            SymmetricKey::from_bytes([5; KEY_LEN]),
        )
        .await
        .expect("store");
        let mut conn = db.pool().acquire().await.expect("connection");
        store
            .replace_session_index(&mut conn, &doc("org-a", "live", "the walrus plan"))
            .await
            .expect("seed entry");
        let append = SessionIndexAppend {
            org_id: "org-a".to_string(),
            session_id: "live".to_string(),
            entries: vec![SessionIndexEntry {
                event_idx: Some(2),
                kind: IndexedTurnKind::AssistantMessage,
                text: "and the otters".to_string(),
                created_at: None,
            }],
            source_seq: 2,
            ..SessionIndexAppend::default()
        };
        let stored =
            read_entry_row(&mut conn, "org-a", "live").await.expect("read").expect("entry");
        assert_ne!(
            stored.source_seq, PENDING_SOURCE_SEQ,
            "the seeded entry is covered"
        );
        let prepared = store.build_session_index_append(&append, &stored).expect("prepared");

        let hash_before: Vec<u8> =
            sqlx::query_scalar("SELECT content_hash FROM chat_sessions WHERE session_id = 'live'")
                .fetch_one(&mut *conn)
                .await
                .expect("hash");
        sqlx::query("UPDATE chat_sessions SET index_source_seq = ? WHERE session_id = 'live'")
            .bind(PENDING_SOURCE_SEQ)
            .execute(&mut *conn)
            .await
            .expect("the rebuild marks the entry pending");

        let outcome = store
            .write_session_index_append(&mut conn, &append, &prepared)
            .await
            .expect("write");
        assert!(
            matches!(outcome, SessionIndexAppendOutcome::Conflict),
            "the append overwrote an entry a rebuild had marked pending: {outcome:?}"
        );
        let (hash_after, seq_after): (Vec<u8>, Option<i64>) = sqlx::query_as(
            "SELECT content_hash, index_source_seq FROM chat_sessions WHERE session_id = 'live'",
        )
        .fetch_one(&mut *conn)
        .await
        .expect("row");
        assert_eq!(
            hash_after, hash_before,
            "the entry is as the rebuild left it"
        );
        assert_eq!(
            seq_after,
            Some(PENDING_SOURCE_SEQ),
            "the entry stays pending"
        );
        drop(conn);
        db.close().await;
    }

    /// A live append waits for a concurrent SQLite writer instead of failing
    /// with `database is locked` (State-Persistence.md "Concurrency and
    /// Locking": a transaction that will write must write first;
    /// Fleet-Session-Archive.md §4 "Never twice").
    ///
    /// On a SQLite file in WAL mode, a second connection holds the writer
    /// (`BEGIN IMMEDIATE` and an uncommitted write to another session's entry)
    /// when the append starts, and commits 200 ms later; a third holds a read
    /// snapshot from before the append to after it, as a long search or
    /// history listing does. An append that read its entry in the
    /// transaction that then writes it could not be promoted to a writer:
    /// SQLite answers that at once with `SQLITE_BUSY` (5), without waiting on
    /// `busy_timeout`, or with `SQLITE_BUSY_SNAPSHOT` (517) once the other
    /// writer has committed. The fleet hub logged both, about 300 an hour
    /// (issues/2026-11-14-live-session-index-appends-and-svid-renewals-fail-with-database-is-locked.org).
    /// The reader blocks no writer under WAL; it is here to show that.
    #[tokio::test]
    async fn a_live_append_waits_for_a_concurrent_sqlite_writer() {
        let dir = tempfile::tempdir().expect("dir");
        let url =
            crate::connection::sqlite_url_from_path(&dir.path().join("index.sqlite")).expect("url");
        let db = crate::Database::open(&url, &crate::PoolConfig::default()).await.expect("db");
        let journal_mode: String = sqlx::query_scalar("PRAGMA journal_mode")
            .fetch_one(db.pool())
            .await
            .expect("mode");
        assert_eq!(
            journal_mode.to_ascii_lowercase(),
            "wal",
            "the hub's journal mode"
        );
        let store = EncryptedChatHistoryStore::open_with_master_key(
            db.pool().clone(),
            SymmetricKey::from_bytes([5; KEY_LEN]),
        )
        .await
        .expect("store");
        {
            let mut conn = db.pool().acquire().await.expect("connection");
            for (session, text) in [("live", "the walrus plan"), ("bystander", "a heron")] {
                store
                    .replace_session_index(&mut conn, &doc("org-a", session, text))
                    .await
                    .expect("seed entry");
            }
        }

        let mut reader = db.pool().acquire().await.expect("reader connection");
        sqlx::query("BEGIN").execute(&mut *reader).await.expect("begin reader");
        let seen: i64 = sqlx::query_scalar("SELECT count(*) FROM chat_sessions")
            .fetch_one(&mut *reader)
            .await
            .expect("reader snapshot");
        assert_eq!(seen, 2);

        let mut writer = db.pool().acquire().await.expect("writer connection");
        sqlx::query("BEGIN IMMEDIATE")
            .execute(&mut *writer)
            .await
            .expect("take the writer");
        sqlx::query(
            "UPDATE chat_sessions SET last_synced_at = '2026-11-14T00:00:00Z' \
             WHERE session_id = 'bystander'",
        )
        .execute(&mut *writer)
        .await
        .expect("uncommitted write");

        let append = SessionIndexAppend {
            org_id: "org-a".to_string(),
            session_id: "live".to_string(),
            entries: vec![SessionIndexEntry {
                event_idx: Some(2),
                kind: IndexedTurnKind::AssistantMessage,
                text: "and the otters".to_string(),
                created_at: None,
            }],
            source_seq: 2,
            ..SessionIndexAppend::default()
        };
        let started = std::time::Instant::now();
        let release_writer = async {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            sqlx::query("COMMIT").execute(&mut *writer).await.expect("commit the writer");
        };
        let append_and_time = async {
            let appended = store.append_session_index_retrying(&db, &append, 3).await;
            (appended, started.elapsed())
        };
        let ((appended, elapsed), ()) = tokio::join!(append_and_time, release_writer);
        let appended = appended.unwrap_or_else(|error| {
            panic!("the append must wait for the writer, not fail after {elapsed:?}: {error}")
        });
        assert!(
            elapsed >= std::time::Duration::from_millis(190),
            "the append finished after {elapsed:?}, before the writer committed"
        );
        assert_eq!(appended, SessionIndexAppendOutcome::Appended { added: 1 });
        sqlx::query("COMMIT").execute(&mut *reader).await.expect("end reader");
        drop((reader, writer));

        let mut conn = db.pool().acquire().await.expect("connection");
        let found = store
            .search_session_index(
                &mut conn,
                "org-a",
                &SessionIndexQuery {
                    query: "otters".to_string(),
                    agent: None,
                    limit: 5,
                },
            )
            .await
            .expect("search");
        let ids: Vec<&str> = found.hits.iter().map(|hit| hit.session_id.as_str()).collect();
        assert_eq!(ids, ["live"], "the appended text is indexed");
        let covered: Option<i64> = sqlx::query_scalar(
            "SELECT index_source_seq FROM chat_sessions WHERE session_id = 'live'",
        )
        .fetch_one(&mut *conn)
        .await
        .expect("entry row");
        assert_eq!(covered, Some(2));
        drop(conn);
        db.close().await;
    }

    #[test]
    fn phrases_match_across_line_breaks_and_case() {
        let plan = QueryPlan::new("Retry The  Migration");
        assert_eq!(
            plan.match_text(&normalize_for_match("we\nretry the\tmigration now")),
            Some(true)
        );
        assert_eq!(
            plan.match_text(&normalize_for_match("migration: retry")),
            Some(false)
        );
        assert_eq!(plan.match_text(&normalize_for_match("retry only")), None);
    }
}
