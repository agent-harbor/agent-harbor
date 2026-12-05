// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The server's index of recorded sessions (`specs/Fleet-Session-Archive.md`
//! §4 "Index"; milestone FSA5).
//!
//! A recorded session, live or imported, has one entry in the encrypted chat
//! history store: a `chat_sessions` row of kind `coding` whose sealed payload
//! holds the session's whole content as turns, and the keyed blind-index
//! tokens of that content in `chat_blind_index`. Both carry the session's
//! tenant (`org_id`, migration `20261028000100_chat_history_session_index`),
//! and every function here names the tenant it reads or writes.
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

/// The most text one entry holds (bytes of turn content). Events past it are
/// counted as indexed but leave no text; the entry is marked truncated.
pub const SESSION_INDEX_MAX_TEXT_BYTES: usize = 16 * 1024 * 1024;

/// The most distinct words one entry indexes in the blind index.
pub const SESSION_INDEX_MAX_DISTINCT_WORDS: usize = 65_536;

/// The most distinct character 3-grams one entry indexes in the blind index.
/// Words are drawn from letters, digits, `_` and `-`, so the 3-grams of text
/// in one script are far fewer than this; the bound guards against text in
/// many scripts at once.
pub const SESSION_INDEX_MAX_DISTINCT_TRIGRAMS: usize = 262_144;

/// The most URLs the URL turn of one entry lists.
pub const SESSION_INDEX_MAX_URLS: usize = 4_096;

/// The most candidate sessions one search ranks (the SDS8 store decrypts and
/// verifies them; the index stores read their classes from the index); a
/// search with more candidates ranks the most recently updated ones and
/// says it was truncated.
pub const SESSION_SEARCH_MAX_CANDIDATES: usize = 2_000;

/// The sessions a query without a single indexable word (only stop words or
/// one-letter words) scans, most recently updated first.
pub const SESSION_SEARCH_SCAN_WITHOUT_TOKENS: usize = 500;

/// Characters of context on each side of a match in a snippet.
const SNIPPET_CHARS: usize = 200;

/// The most blind-index rows one transaction of
/// [`EncryptedChatHistoryStore::replace_session_index_in_batches`] writes
/// (Fleet-Session-Archive.md §4 "How a rebuild writes"). A whole entry holds
/// up to 327,680 rows; in transactions of this size SQLite's one writer is
/// free again after each of them (tens of milliseconds on a fast disk).
pub const SESSION_INDEX_WRITE_BATCH_ROWS: usize = 1_000;

/// The recording sequence an entry row carries while
/// [`EncryptedChatHistoryStore::replace_session_index_in_batches`] is writing
/// its blind index: older than any recording (whose sequences start at 0),
/// so a replacement that stops part-way is rebuilt by the next catch-up.
pub const PENDING_SOURCE_SEQ: i64 = -1;

/// How long [`EncryptedChatHistoryStore::replace_session_index_in_batches`]
/// leaves SQLite's writer free between two batches. SQLite's default busy
/// handler, which every waiting writer of this crate runs (`busy_timeout`),
/// sleeps and retries rather than queueing: once a writer has waited a
/// quarter of a second it retries every 100 ms
/// (`sqliteDefaultBusyCallback`, <https://www.sqlite.org/c3ref/busy_timeout.html>).
/// A rebuild that began its next batch at once would win the writer again
/// and again while a waiting request lost each race; a pause of one retry
/// interval lets every waiter in. PostgreSQL queues lock waiters, and does
/// not pause.
const SQLITE_WRITER_YIELD: std::time::Duration = std::time::Duration::from_millis(100);

/// Rows per multi-row blind-index insert (four binds each).
const TOKEN_INSERT_CHUNK: usize = 400;

/// Ids per `IN (…)` list.
const ID_CHUNK: usize = 400;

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

    /// The metadata a stored entry holds (its payload's extra metadata), as a
    /// whole rebuild or an append would merge it.
    #[must_use]
    pub fn read_back(session: &DecryptedChatSession) -> Self {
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

/// An entry rendered, sealed and tokenized, ready to be written
/// ([`EncryptedChatHistoryStore::prepare_session_index`]).
pub struct PreparedSessionIndex {
    pub(crate) org_id: String,
    pub(crate) session_id: String,
    pub(crate) payload: ChatConversationPayload,
    /// The SDS8 store's sealed row; `None` for an entry the SDS3 store
    /// prepared, which it frames when it writes.
    pub(crate) sealed: Option<SealedEntry>,
    /// The SDS8 store's keyed tokens.
    pub(crate) tokens: Vec<([u8; BLIND_TOKEN_HMAC_LEN], BlindTokenKind)>,
    /// The SDS3 store's tokens, in the clear inside `history.sqlite`.
    pub(crate) plain_tokens: Vec<(BlindTokenKind, String)>,
    pub(crate) source_seq: i64,
}

impl PreparedSessionIndex {
    /// The blind-index rows the entry has (its distinct tokens).
    pub fn token_count(&self) -> usize {
        self.tokens.len() + self.plain_tokens.len()
    }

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
            .field("tokens", &self.tokens.len())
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
    /// Its words, as the blind index tokenizes them.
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

/// The blind-index tokens of a title and texts: every distinct word (up to
/// [`SESSION_INDEX_MAX_DISTINCT_WORDS`]) and every distinct 3-gram of a word
/// (up to [`SESSION_INDEX_MAX_DISTINCT_TRIGRAMS`]), so a word anywhere in the
/// entry can be found. The chat history's own builder stops after its first
/// few thousand words, which a recording passes in its first minutes.
fn session_index_tokens<'a>(
    key: &SymmetricKey,
    title: &str,
    texts: impl IntoIterator<Item = &'a str>,
) -> Vec<([u8; BLIND_TOKEN_HMAC_LEN], BlindTokenKind)> {
    session_index_plain_tokens(title, texts)
        .into_iter()
        .map(|(kind, token)| (compute_blind_token(key, kind, &token), kind))
        .collect()
}

/// The tokens [`session_index_tokens`] keys, in the clear and in its order:
/// what the SDS3 store keeps inside the page-encrypted `history.sqlite`
/// (`crate::history::fts_session_index`).
pub(crate) fn session_index_plain_tokens<'a>(
    title: &str,
    texts: impl IntoIterator<Item = &'a str>,
) -> Vec<(BlindTokenKind, String)> {
    let mut title_words = BTreeSet::new();
    let mut words = BTreeSet::new();
    let mut trigrams = BTreeSet::new();
    let mut add = |word: String, words: &mut BTreeSet<String>| {
        for tri in extract_word_trigrams(&word) {
            if trigrams.len() >= SESSION_INDEX_MAX_DISTINCT_TRIGRAMS {
                break;
            }
            trigrams.insert(tri);
        }
        if words.len() < SESSION_INDEX_MAX_DISTINCT_WORDS {
            words.insert(word);
        }
    };
    for word in tokenize_words(title) {
        title_words.insert(word.clone());
        add(word, &mut words);
    }
    for text in texts {
        for word in tokenize_words(text) {
            add(word, &mut words);
        }
    }
    let mut tokens = Vec::with_capacity(title_words.len() + words.len() + trigrams.len());
    tokens.extend(title_words.into_iter().map(|w| (BlindTokenKind::TitleWord, w)));
    tokens.extend(words.into_iter().map(|w| (BlindTokenKind::Word, w)));
    tokens.extend(trigrams.into_iter().map(|t| (BlindTokenKind::Trigram, t)));
    tokens
}

/// The probes that narrow a search: the 3-grams of every query word of three
/// or more characters, and the word itself for a shorter one. `None` when the
/// query has no word to probe.
fn query_tokens(
    key: &SymmetricKey,
    plan: &QueryPlan,
) -> Option<Vec<([u8; BLIND_TOKEN_HMAC_LEN], BlindTokenKind)>> {
    let probes: BTreeSet<([u8; BLIND_TOKEN_HMAC_LEN], BlindTokenKind)> = query_plain_tokens(plan)?
        .into_iter()
        .map(|(kind, token)| (compute_blind_token(key, kind, &token), kind))
        .collect();
    Some(probes.into_iter().collect())
}

/// The probes [`query_tokens`] keys, in the clear, distinct.
pub(crate) fn query_plain_tokens(plan: &QueryPlan) -> Option<Vec<(BlindTokenKind, String)>> {
    let mut probes = BTreeSet::new();
    for word in &plan.words {
        let trigrams = extract_word_trigrams(word);
        if trigrams.is_empty() {
            probes.insert((BlindTokenKind::Word, word.clone()));
        }
        for tri in trigrams {
            probes.insert((BlindTokenKind::Trigram, tri));
        }
    }
    (!probes.is_empty()).then(|| probes.into_iter().collect())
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

    /// Render, seal and tokenize the entry `doc` describes, without touching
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
        let tokens = session_index_tokens(
            self.keys.blind_index_key(),
            &payload.title,
            payload.turns.iter().map(|t| t.content.as_str()),
        );
        Ok(PreparedSessionIndex {
            org_id: doc.org_id.clone(),
            session_id: doc.session_id.clone(),
            payload,
            sealed: Some(sealed),
            tokens,
            plain_tokens: Vec::new(),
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
        // Prepared (and so tokenized) before the first write, which takes the
        // write lock (#676).
        let prepared = self.prepare_session_index(doc)?;
        self.write_prepared_entry_row(conn, &prepared).await?;
        replace_tokens(
            conn,
            &prepared.org_id,
            &prepared.session_id,
            &prepared.tokens,
        )
        .await
    }

    /// Replace the entry `prepared` describes in transactions of at most
    /// `batch_rows` blind-index rows each, every one its own signed tenant
    /// transaction on `db` (Fleet-Session-Archive.md §4 "How a rebuild
    /// writes"):
    ///
    /// 1. the entry row is written first, marked as covering no recording
    ///    sequence ([`PENDING_SOURCE_SEQ`]): the blind index's rows reference
    ///    it (a foreign key on PostgreSQL), and the mark makes the next
    ///    search's catch-up rebuild an entry whose replacement stopped;
    /// 2. the tokens the session's index does not hold yet are inserted;
    /// 3. the tokens it holds that the new entry lacks are deleted;
    /// 4. the recording sequence the entry covers is set, unless the entry
    ///    changed meanwhile: a live append to a pending entry keeps it
    ///    pending ([`Self::append_session_index`]), so the next catch-up
    ///    rebuilds it.
    ///
    /// One transaction that wrote a whole entry held SQLite's only writer for
    /// as long as its tens of thousands of random-key B-tree inserts took
    /// (seconds even on a fast disk), and every other writer of the server
    /// waited behind it holding a pooled connection (FSA13). In batches the
    /// writer is free again after each one; on SQLite each batch after the
    /// first waits [`SQLITE_WRITER_YIELD`] so that waiting writers get it.
    ///
    /// Until step 4 a search can miss the session for words of tokens not yet
    /// written, or find it for words of tokens not yet deleted, which it then
    /// rejects against the decrypted entry. The caller serializes
    /// replacements of one session: two interleaved ones could each delete
    /// rows the other wants (a server rebuilds one entry at a time,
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
        batch_rows: usize,
    ) -> ChatHistoryResult<()> {
        let batch_rows = batch_rows.max(1);
        let org_id = prepared.org_id.as_str();
        let session_id = prepared.session_id.as_str();
        let difference = {
            let mut tx = begin_tenant_tx(db, org_id).await?;
            self.write_entry_row(
                tx.as_mut(),
                org_id,
                session_id,
                &prepared.payload,
                prepared.sealed()?,
                PENDING_SOURCE_SEQ,
                None,
            )
            .await?;
            let difference =
                token_difference(tx.as_mut(), org_id, session_id, &prepared.tokens).await?;
            tx.commit().await?;
            difference
        };
        let sqlite = db.backend() == crate::DatabaseBackend::Sqlite;
        for chunk in difference.missing.chunks(batch_rows) {
            if sqlite {
                tokio::time::sleep(SQLITE_WRITER_YIELD).await;
            }
            let mut tx = begin_tenant_tx(db, org_id).await?;
            insert_tokens(tx.as_mut(), org_id, session_id, chunk).await?;
            tx.commit().await?;
        }
        for chunk in difference.stale.chunks(batch_rows) {
            if sqlite {
                tokio::time::sleep(SQLITE_WRITER_YIELD).await;
            }
            let mut tx = begin_tenant_tx(db, org_id).await?;
            delete_tokens(tx.as_mut(), org_id, session_id, chunk).await?;
            tx.commit().await?;
        }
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
            .bind(&prepared.sealed()?.content_hash)
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Write the entry row of `prepared` on `conn`.
    async fn write_prepared_entry_row(
        &self,
        conn: &mut sqlx::AnyConnection,
        prepared: &PreparedSessionIndex,
    ) -> ChatHistoryResult<()> {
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
            // merging, sealing and tokenizing then run with no transaction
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
    /// stopped part-way ([`PENDING_SOURCE_SEQ`]), stays marked pending: its
    /// blind index is incomplete until a rebuild ends, and the rebuild may
    /// still delete rows this append's text also has. Marking it covered
    /// would hide it from catch-up for good; kept pending, the next catch-up
    /// rebuilds it (Fleet-Session-Archive.md §4 "How a rebuild writes").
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
    /// add the new events, reseal it and tokenize the new text. Touches no
    /// database, so it runs with no transaction open.
    fn build_session_index_append(
        &self,
        append: &SessionIndexAppend,
        stored_row: &StoredEntryRow,
    ) -> ChatHistoryResult<PreparedSessionIndexAppend> {
        let stored = self.decrypt_session_row(&stored_row.row)?;
        let content_hash = stored_row.content_hash.clone();
        let stored_seq = stored_row.source_seq;
        let (payload, texts, added, source_seq) = append_payload(append, &stored, stored_seq);
        let sealed = self.seal_entry(
            &append.session_id,
            &payload_agent(&payload, &stored),
            &payload,
        )?;
        let tokens = session_index_tokens(
            self.keys.blind_index_key(),
            &payload.title,
            texts.iter().map(String::as_str),
        );
        Ok(PreparedSessionIndexAppend {
            source_seq,
            payload,
            sealed,
            expected_hash: content_hash,
            expected_source_seq: stored_seq,
            tokens,
            added,
        })
    }

    /// Write `prepared` back: the entry row by a compare-and-set on the
    /// content hash it was read with (the statement that takes SQLite's
    /// writer), then its new blind-index rows.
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
            Ok(()) => {}
            Err(ChatHistoryError::InvalidArgument(_)) => {
                return Ok(SessionIndexAppendOutcome::Conflict);
            }
            Err(other) => return Err(other),
        }
        insert_tokens(conn, &append.org_id, &append.session_id, &prepared.tokens).await?;
        Ok(SessionIndexAppendOutcome::Appended {
            added: prepared.added,
        })
    }

    /// Remove the entry of `session_id` and its tokens (a re-import, which
    /// truncates the recording).
    ///
    /// # Errors
    ///
    /// The database error.
    pub async fn delete_session_index(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
    ) -> ChatHistoryResult<()> {
        let delete = delete_session_tokens_sql(conn);
        let sql = portable_conn(conn, delete);
        sqlx::query(&sql).bind(session_id).bind(org_id).execute(&mut *conn).await?;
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
        let (rows, truncated): (Vec<sqlx::any::AnyRow>, bool) =
            match query_tokens(self.keys.blind_index_key(), &plan) {
                Some(probes) => {
                    let ids = candidate_ids(conn, org_id, &probes).await?;
                    load_entries(conn, org_id, &ids, SESSION_SEARCH_MAX_CANDIDATES).await?
                }
                None => (
                    recent_entries(conn, org_id, SESSION_SEARCH_SCAN_WITHOUT_TOKENS).await?,
                    false,
                ),
            };
        let candidates = rows.len();
        let sessions = rows
            .iter()
            .map(|row| self.decrypt_session_row(row))
            .collect::<ChatHistoryResult<Vec<_>>>()?;
        Ok(SessionIndexSearch {
            hits: rank_session_hits(sessions, &plan, query),
            candidates,
            truncated,
            // The blind index keys every word and every 3-gram of one: words
            // and substrings, the default features.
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
        let summary_aad = build_session_aad("summary", session_id, origin_kind, provider, 1);
        let payload_aad = build_session_aad("payload", session_id, origin_kind, provider, 1);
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
                 VALUES (?, 'coding', ?, ?, NULL, ?, ?, 'human', 'cli', 0, 0, NULL, ?, ?, ?, ?, \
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

impl IndexRank {
    /// In `[0, 1)`: `(2 × tier + phrase + ½ × event) / 8`, so the tier
    /// decides first, a phrase beats words within it, and the session's own
    /// events beat the URL list.
    pub(crate) fn score(self) -> f32 {
        (2.0 * f32::from(self.tier as u8)
            + f32::from(u8::from(self.phrase))
            + 0.5 * f32::from(u8::from(self.event)))
            / 8.0
    }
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

/// The candidates of `query` ranked from the index, best first: agent
/// filter, [`index_rank`], then the most recently updated, then the id; at
/// most `query.limit`.
pub(crate) fn rank_index_candidates(
    candidates: Vec<IndexCandidate>,
    query: &SessionIndexQuery,
) -> Vec<(IndexCandidate, IndexRank)> {
    let mut ranked: Vec<(IndexCandidate, IndexRank)> = candidates
        .into_iter()
        .filter(|candidate| query.agent.as_ref().is_none_or(|agent| &candidate.agent == agent))
        .map(|candidate| {
            let rank = candidate.rank;
            (candidate, rank)
        })
        .collect();
    ranked.sort_by(|(a, ra), (b, rb)| {
        rb.score()
            .partial_cmp(&ra.score())
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                parse_chat_timestamp(&b.updated_at).cmp(&parse_chat_timestamp(&a.updated_at))
            })
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
    ranked.truncate(query.limit.max(1));
    ranked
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
pub(crate) fn ranked_hit(session_id: &str, rank: IndexRank) -> SessionIndexHit {
    SessionIndexHit {
        session_id: session_id.to_string(),
        score: rank.score(),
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

/// The rank a ranked hit was given, read back from its tier, phrase flag and
/// score (the score's event half tells whether the URL list was needed).
pub(crate) fn rank_of_hit(hit: &SessionIndexHit) -> IndexRank {
    let base = 2.0 * f32::from(hit.tier as u8) + f32::from(u8::from(hit.phrase));
    let event = hit.score * 8.0 - base > 0.25;
    let step = match (hit.tier, event) {
        (MatchTier::Created, _) => Some(0),
        (MatchTier::Authored, _) => Some(1),
        (MatchTier::Observed, true) => Some(2),
        (MatchTier::Observed, false) => Some(3),
        (MatchTier::Scattered, _) => None,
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
        score: rank.score(),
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

/// Tests only: the JSON of the payload `doc` renders to, which its entry
/// seals (and an unseal gives back), so a test can compare two entries byte
/// for byte (0.6.18 HF-rebuild-bound).
#[doc(hidden)]
#[must_use]
pub fn entry_payload_json_for_tests(doc: &SessionIndexDocument) -> Vec<u8> {
    serde_json::to_vec(&entry_payload(doc)).unwrap_or_default()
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
/// `stored_seq`): the payload with the new events, the texts whose tokens
/// the index must gain, how many text turns it adds, and the sequence the
/// written entry covers. Shared by the SDS8 and SDS3 stores.
pub(crate) fn append_payload(
    append: &SessionIndexAppend,
    stored: &DecryptedChatSession,
    stored_seq: i64,
) -> (ChatConversationPayload, Vec<String>, usize, i64) {
    let mut builder = EntryBuilder::resume(stored);
    let before = builder.text_turns();
    builder.metadata.merge_from(&append.metadata);
    builder.add_urls(&append.urls);
    let mut new_texts: Vec<String> = Vec::new();
    for entry in &append.entries {
        if let (Some(idx), Some(last)) = (entry.event_idx, builder.last_event_idx) {
            if idx <= last {
                continue;
            }
        }
        if let Some(text) = builder.push(entry) {
            new_texts.push(text);
        }
    }
    let added = builder.text_turns() - before;
    let payload = builder.finish();
    // The new text's tokens, and the rewritten metadata, pull request and
    // URL turns'; tokens already present are kept.
    let mut texts = new_texts;
    for turn in payload.turns.iter().take(FIRST_EVENT_TURN as usize) {
        texts.push(turn.content.clone());
    }
    let source_seq = if stored_seq == PENDING_SOURCE_SEQ {
        PENDING_SOURCE_SEQ
    } else {
        append.source_seq.max(stored_seq)
    };
    (payload, texts, added, source_seq)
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
    tokens: Vec<([u8; BLIND_TOKEN_HMAC_LEN], BlindTokenKind)>,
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

    /// Add one event; returns its indexed text, or `None` when the entry's
    /// text bound left no room for it (it still counts as indexed).
    fn push(&mut self, entry: &SessionIndexEntry) -> Option<String> {
        if let Some(idx) = entry.event_idx {
            self.last_event_idx = Some(self.last_event_idx.map_or(idx, |last| last.max(idx)));
        }
        let text = truncate_for_index(entry.kind, &entry.text);
        let urls = extract_urls(&entry.text);
        self.add_urls(&urls);
        if text.trim().is_empty() {
            return None;
        }
        if self.text_bytes + text.len() > SESSION_INDEX_MAX_TEXT_BYTES {
            self.truncated = true;
            return None;
        }
        self.text_bytes += text.len();
        self.turns.push(ChatTurn {
            turn_index: 0,
            role: entry.kind.role(),
            content: text.clone(),
            created_at: entry.created_at.clone(),
            model: None,
            citations: Vec::new(),
        });
        self.kinds.push(entry.kind.code());
        Some(text)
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

/// Insert blind-index tokens, keeping any already present.
async fn insert_tokens(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    session_id: &str,
    tokens: &[([u8; BLIND_TOKEN_HMAC_LEN], BlindTokenKind)],
) -> ChatHistoryResult<()> {
    for chunk in tokens.chunks(TOKEN_INSERT_CHUNK) {
        let values = vec!["(?, ?, ?, ?)"; chunk.len()].join(", ");
        let sql = portable_conn(
            conn,
            &format!(
                "INSERT INTO chat_blind_index (token_hmac, token_kind, session_id, org_id) \
                 VALUES {values} ON CONFLICT DO NOTHING"
            ),
        );
        let mut query = sqlx::query(&sql);
        for (hmac, kind) in chunk {
            query = query
                .bind(hmac.to_vec())
                .bind(i64::from(kind.as_i32()))
                .bind(session_id)
                .bind(org_id);
        }
        query.execute(&mut *conn).await?;
    }
    Ok(())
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

/// The blind-index rows of one session, of every tenant (the caller keeps
/// its own). Only `idx_chat_blind_index_session` can serve it.
const SESSION_TOKENS_SQL: &str =
    "SELECT token_hmac, token_kind, org_id FROM chat_blind_index WHERE session_id = ?";

/// Delete a session's blind-index rows in its tenant (binds: session, org).
///
/// SQLite plans `session_id = ? AND org_id = ?` on
/// `idx_chat_blind_index_org_token` (`org_id = ?`) unless `ANALYZE` has told it
/// the session index is narrower, and with one tenant that is a scan of the
/// whole index under the write lock (#676). The unary `+` keeps `org_id` out
/// of index selection
/// (<https://sqlite.org/optoverview.html#disqualifying_where_clause_terms_using_unary_>);
/// PostgreSQL has no unary `+` on text and plans from its own statistics.
fn delete_session_tokens_sql(conn: &mut sqlx::AnyConnection) -> &'static str {
    if crate::db_time::conn_is_postgres(conn) {
        "DELETE FROM chat_blind_index WHERE session_id = ? AND org_id = ?"
    } else {
        "DELETE FROM chat_blind_index WHERE session_id = ? AND +org_id = ?"
    }
}

/// Delete `count` tokens of one kind from a session's blind index (binds:
/// session, org, kind, then the token hashes). Each row is found by its key.
fn delete_tokens_sql(count: usize) -> String {
    format!(
        "DELETE FROM chat_blind_index WHERE session_id = ? AND org_id = ? AND token_kind = ? \
         AND token_hmac IN ({})",
        vec!["?"; count].join(", ")
    )
}

/// What a session's blind index must gain and lose to hold a new token set
/// ([`token_difference`]).
struct TokenDifference {
    /// Tokens the new entry has and the index lacks, in the entry's order.
    missing: Vec<([u8; BLIND_TOKEN_HMAC_LEN], BlindTokenKind)>,
    /// Rows the index holds that the new entry lacks, as `(token_hmac,
    /// token_kind)`, sorted.
    stale: Vec<(Vec<u8>, i64)>,
}

/// Compare the blind index of `session_id` in `org_id` with `tokens`, reading
/// the session's rows through `idx_chat_blind_index_session`
/// ([`SESSION_TOKENS_SQL`]; a filter on `org_id` in SQL would let SQLite plan
/// on the tenant's whole range, #676). Both [`replace_tokens`] and
/// [`EncryptedChatHistoryStore::replace_session_index_in_batches`] write
/// exactly this difference.
async fn token_difference(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    session_id: &str,
    tokens: &[([u8; BLIND_TOKEN_HMAC_LEN], BlindTokenKind)],
) -> ChatHistoryResult<TokenDifference> {
    let sql = portable_conn(conn, SESSION_TOKENS_SQL);
    let rows = sqlx::query(&sql).bind(session_id).fetch_all(&mut *conn).await?;
    let mut held: BTreeSet<(Vec<u8>, i64)> = BTreeSet::new();
    for row in &rows {
        // Another tenant's rows under the same id are neither kept nor
        // removed, as the delete by session and tenant left them.
        if row.try_get::<String, _>("org_id")? == org_id {
            held.insert((row.try_get("token_hmac")?, row.try_get("token_kind")?));
        }
    }
    let mut missing = Vec::new();
    for (hmac, kind) in tokens {
        if !held.remove(&(hmac.to_vec(), i64::from(kind.as_i32()))) {
            missing.push((*hmac, *kind));
        }
    }
    // What is left of `held` is no longer wanted.
    Ok(TokenDifference {
        missing,
        stale: held.into_iter().collect(),
    })
}

/// Delete the rows `stale` names (`(token_hmac, token_kind)`) from the blind
/// index of `session_id` in `org_id`, each found by its full key: one
/// statement per kind and [`ID_CHUNK`] tokens ([`delete_tokens_sql`]).
async fn delete_tokens(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    session_id: &str,
    stale: &[(Vec<u8>, i64)],
) -> ChatHistoryResult<()> {
    let mut by_kind: BTreeMap<i64, Vec<&[u8]>> = BTreeMap::new();
    for (hmac, kind) in stale {
        by_kind.entry(*kind).or_default().push(hmac);
    }
    for (kind, hmacs) in &by_kind {
        for chunk in hmacs.chunks(ID_CHUNK) {
            let sql = portable_conn(conn, &delete_tokens_sql(chunk.len()));
            let mut query = sqlx::query(&sql).bind(session_id).bind(org_id).bind(*kind);
            for hmac in chunk {
                query = query.bind(hmac.to_vec());
            }
            query.execute(&mut *conn).await?;
        }
    }
    Ok(())
}

/// Make the blind index of `session_id` in `org_id` hold exactly `tokens`,
/// writing only the difference from what it holds.
///
/// Every finalize rebuilds a session's entry, and the appends before it have
/// usually inserted nearly all of its tokens already. Deleting every token and
/// inserting them again rewrote tens of thousands of index entries per
/// rebuild, each a random page of a large index, all under the database's
/// write lock (#676). Reading the session's tokens costs a range of the
/// session index and a table lookup per token (the index holds only the
/// session id); only the tokens that came or went are written. On a
/// generated 10M-row index with SQLite 3.39.4, an unchanged 50k-token rebuild
/// went from ~30 s and 205k page writes to ~20 ms and none, and one with 5%
/// of its tokens changed took ~4 s.
async fn replace_tokens(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    session_id: &str,
    tokens: &[([u8; BLIND_TOKEN_HMAC_LEN], BlindTokenKind)],
) -> ChatHistoryResult<()> {
    let difference = token_difference(conn, org_id, session_id, tokens).await?;
    delete_tokens(conn, org_id, session_id, &difference.stale).await?;
    insert_tokens(conn, org_id, session_id, &difference.missing).await
}

/// The sessions of `org_id` whose blind index holds every probe.
async fn candidate_ids(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    probes: &[([u8; BLIND_TOKEN_HMAC_LEN], BlindTokenKind)],
) -> ChatHistoryResult<Vec<String>> {
    let mut by_kind: BTreeMap<i64, Vec<Vec<u8>>> = BTreeMap::new();
    for (hmac, kind) in probes {
        by_kind.entry(i64::from(kind.as_i32())).or_default().push(hmac.to_vec());
    }
    let clauses: Vec<String> = by_kind
        .values()
        .map(|hmacs| {
            format!(
                "(token_kind = ? AND token_hmac IN ({}))",
                vec!["?"; hmacs.len()].join(", ")
            )
        })
        .collect();
    let sql = portable_conn(
        conn,
        &format!(
            "SELECT session_id FROM chat_blind_index WHERE org_id = ? AND ({}) \
             GROUP BY session_id HAVING COUNT(*) = ?",
            clauses.join(" OR ")
        ),
    );
    let mut query = sqlx::query(&sql).bind(org_id);
    for (kind, hmacs) in &by_kind {
        query = query.bind(*kind);
        for hmac in hmacs {
            query = query.bind(hmac.clone());
        }
    }
    let rows = query
        .bind(i64::try_from(probes.len()).unwrap_or(i64::MAX))
        .fetch_all(&mut *conn)
        .await?;
    rows.iter()
        .map(|row| row.try_get::<String, _>("session_id").map_err(Into::into))
        .collect()
}

/// The session-index entries of `ids` in `org_id`, most recently updated
/// first, at most `max`; whether more matched.
async fn load_entries(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    ids: &[String],
    max: usize,
) -> ChatHistoryResult<(Vec<sqlx::any::AnyRow>, bool)> {
    // Order by the plaintext update time first, without decrypting anything.
    let mut dated: Vec<(String, String)> = Vec::with_capacity(ids.len());
    for chunk in ids.chunks(ID_CHUNK) {
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT session_id, updated_at FROM chat_sessions \
                 WHERE org_id = ? AND session_kind = 'coding' AND index_source_seq IS NOT NULL \
                   AND session_id IN ({})",
                vec!["?"; chunk.len()].join(", ")
            ),
        );
        let mut query = sqlx::query(&sql).bind(org_id);
        for id in chunk {
            query = query.bind(id);
        }
        for row in query.fetch_all(&mut *conn).await? {
            dated.push((row.try_get("updated_at")?, row.try_get("session_id")?));
        }
    }
    dated.sort_by(|a, b| {
        parse_chat_timestamp(&b.0)
            .cmp(&parse_chat_timestamp(&a.0))
            .then_with(|| a.1.cmp(&b.1))
    });
    let truncated = dated.len() > max;
    dated.truncate(max);
    let mut rows = Vec::with_capacity(dated.len());
    for chunk in dated.chunks(ID_CHUNK) {
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {ENTRY_COLUMNS} FROM chat_sessions \
                 WHERE org_id = ? AND session_kind = 'coding' AND session_id IN ({})",
                vec!["?"; chunk.len()].join(", ")
            ),
        );
        let mut query = sqlx::query(&sql).bind(org_id);
        for (_, id) in chunk {
            query = query.bind(id);
        }
        rows.extend(query.fetch_all(&mut *conn).await?);
    }
    Ok((rows, truncated))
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
        // The score orders tier, then phrase, then event: the URL list's
        // phrase outranks an observed match of the words alone.
        let mut scores = [observed, url, authored, created].map(IndexRank::score).to_vec();
        let sorted = {
            let mut copy = scores.clone();
            copy.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            copy
        };
        assert_eq!(scores, sorted);
        scores.push(substring_only.score());
        assert!(scores.iter().all(|score| (0.0..1.0).contains(score)));
        assert!(
            index_rank_at(Some(1), true).score() > index_rank_at(Some(1), false).score(),
            "a phrase beats words within a tier"
        );
    }

    #[test]
    fn a_ranked_hit_gives_its_rank_back() {
        for step in [Some(0), Some(1), Some(2), Some(3), None] {
            for phrase in [false, true] {
                let rank = index_rank_at(step, phrase);
                let hit = ranked_hit("s", rank);
                assert_eq!(rank_of_hit(&hit), rank, "{step:?} {phrase}");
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
    fn index_candidates_rank_by_rank_then_recency_then_id() {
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
        let order = |ranked: Vec<(IndexCandidate, IndexRank)>| {
            ranked.into_iter().map(|(c, _)| c.session_id).collect::<Vec<_>>()
        };
        assert_eq!(
            order(rank_index_candidates(all.clone(), &query(None, 10))),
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
                &query(Some("claude-code"), 10)
            )),
            ["s-b"]
        );
        assert_eq!(
            order(rank_index_candidates(all, &query(None, 2))),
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

    /// The blind-index rows of one session, as sorted token keys.
    async fn rows_of(db: &crate::Database, org: &str, session: &str) -> Vec<(Vec<u8>, i64)> {
        sqlx::query(
            "SELECT token_hmac, token_kind FROM chat_blind_index \
             WHERE session_id = ? AND org_id = ? ORDER BY token_hmac, token_kind",
        )
        .bind(session)
        .bind(org)
        .fetch_all(db.pool())
        .await
        .expect("rows")
        .iter()
        .map(|row| (row.get("token_hmac"), row.get("token_kind")))
        .collect()
    }

    /// FSA13 (Fleet-Session-Archive.md §4 "How a rebuild writes"): a
    /// replacement in batches leaves exactly the rows and entry of a
    /// replacement in one transaction, removes the rows of text the new entry
    /// no longer holds, and refuses another tenant's id without leaving rows
    /// behind. On a SQLite file, in batches of 7 rows, so every step spans
    /// many transactions.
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
            assert!(prepared.token_count() > 7, "spans several batches");
            store
                .replace_session_index_in_batches(&db, &prepared, 7)
                .await
                .expect("in batches");
        }
        assert_eq!(
            rows_of(&db, "org-a", "batched").await,
            rows_of(&db, "org-a", "single").await,
            "the same rows as one transaction: pelican's are gone, heron's and otter's are there"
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
            "the recording sequence is set once the rows are written"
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

        // Another tenant's id: refused, and none of its rows stay.
        let prepared = store
            .prepare_session_index(&doc("org-b", "batched", "a heron of another tenant"))
            .expect("prepare");
        let refused = store.replace_session_index_in_batches(&db, &prepared, 7).await;
        assert!(
            matches!(refused, Err(ChatHistoryError::InvalidArgument(_))),
            "{refused:?}"
        );
        assert!(rows_of(&db, "org-b", "batched").await.is_empty());
        db.close().await;
    }

    /// On the migrated SQLite database: another tenant's entry under the same
    /// id is never overwritten, an append to a missing entry asks for a
    /// rebuild, and a search names its tenant.
    /// FSA13 (Fleet-Session-Archive.md §4 "How a rebuild writes"): a
    /// replacement in batches that stops part-way (a trigger refuses its rows
    /// after a few batches, as a crash between them would stop it) leaves
    /// its entry marked [`PENDING_SOURCE_SEQ`], so it is in the catch-up
    /// backlog; a live append to it keeps it there instead of marking it
    /// covered; and one completed replacement takes it out, with exactly the
    /// rows of a replacement in one transaction (the stopped one's extra
    /// rows gone). The trigger is the only stand-in: SQLite cannot be killed
    /// between two commits of one test process.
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

        // A second replacement stops part-way: the database refuses its
        // rows once ten of them are written, as a crash between batches
        // would leave it.
        let complete = rows_of(&db, "org-a", "stopped").await.len();
        sqlx::query(&format!(
            "CREATE TRIGGER fsa13_stop BEFORE INSERT ON chat_blind_index \
             WHEN NEW.session_id = 'stopped' AND \
                  (SELECT count(*) FROM chat_blind_index WHERE session_id = 'stopped') >= {} \
             BEGIN SELECT RAISE(ABORT, 'stopped part-way'); END",
            complete + 10
        ))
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
        sqlx::query("DROP TRIGGER fsa13_stop")
            .execute(db.pool())
            .await
            .expect("drop trigger");
        let written = rows_of(&db, "org-a", "stopped").await.len();
        assert!(
            written > complete && written <= complete + 10,
            "whole batches were written before it stopped: {written} of {complete} + 10"
        );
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

        // The catch-up's rebuild completes: out of the backlog, every row back.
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
            rows_of(&db, "org-a", "stopped").await,
            rows_of(&db, "org-a", "reference").await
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

    /// A session whose text is the distinct words `w<n>` for `n` in `words`,
    /// a hundred words per user message.
    fn large_doc(org: &str, session: &str, words: std::ops::Range<usize>) -> SessionIndexDocument {
        let words: Vec<String> = words.map(|n| format!("w{n}")).collect();
        SessionIndexDocument {
            entries: words
                .chunks(100)
                .zip(1..)
                .map(|(chunk, idx)| SessionIndexEntry {
                    event_idx: Some(idx),
                    kind: IndexedTurnKind::UserMessage,
                    text: chunk.join(" "),
                    created_at: None,
                })
                .collect(),
            ..doc(org, session, "")
        }
    }

    /// The blind-index tokens `session` holds.
    async fn session_tokens(
        conn: &mut sqlx::AnyConnection,
        session: &str,
    ) -> BTreeSet<(Vec<u8>, i64)> {
        sqlx::query("SELECT token_hmac, token_kind FROM chat_blind_index WHERE session_id = ?")
            .bind(session)
            .fetch_all(&mut *conn)
            .await
            .expect("tokens")
            .iter()
            .map(|row| (row.get("token_hmac"), row.get("token_kind")))
            .collect()
    }

    /// The rows the connection has inserted, updated or deleted so far
    /// (<https://sqlite.org/lang_corefunc.html#total_changes>).
    async fn rows_written(conn: &mut sqlx::AnyConnection) -> i64 {
        sqlx::query_scalar("SELECT total_changes()")
            .fetch_one(&mut *conn)
            .await
            .expect("total_changes")
    }

    /// #676: rebuilding the entry of a large session writes only the
    /// blind-index tokens that changed. Every finalize rebuilds the entry, and
    /// a rebuild that deleted all of a session's tokens and inserted them again
    /// held the database's write lock for ~10 s for 10k tokens and ~90 s for
    /// 115k on the fleet hub, timing out every other request waiting for a
    /// connection. The work under the lock is bounded here by the rows written,
    /// which wall time on a shared test host cannot bound reliably.
    #[tokio::test]
    async fn a_rebuild_writes_only_the_tokens_that_changed() {
        let db = crate::Database::open_in_memory().await.expect("database");
        let store = EncryptedChatHistoryStore::open_with_master_key(
            db.pool().clone(),
            SymmetricKey::from_bytes([7; KEY_LEN]),
        )
        .await
        .expect("store");
        let mut conn = db.pool().acquire().await.expect("connection");
        let first = large_doc("org-a", "s-big", 0..50_000);
        let started = std::time::Instant::now();
        store.replace_session_index(&mut conn, &first).await.expect("index");
        let indexed_in = started.elapsed();
        let held = session_tokens(&mut conn, "s-big").await;
        assert!(held.len() >= 50_000, "{} tokens", held.len());

        // A finalize after the appends indexed every event: nothing changed.
        let before = rows_written(&mut conn).await;
        let started = std::time::Instant::now();
        store.replace_session_index(&mut conn, &first).await.expect("rebuild");
        let rebuilt_in = started.elapsed();
        let written = rows_written(&mut conn).await - before;
        assert!(
            written <= 1,
            "an unchanged rebuild of {} tokens wrote {written} rows, the entry's own row \
             being 1 (indexed in {indexed_in:?}, rebuilt in {rebuilt_in:?})",
            held.len()
        );
        assert_eq!(session_tokens(&mut conn, "s-big").await, held);

        // A twentieth of the words replaced: only their tokens are written,
        // and the entry ends with exactly the tokens a fresh entry of the same
        // events has.
        let changed = large_doc("org-a", "s-big", 2_500..52_500);
        let before = rows_written(&mut conn).await;
        store.replace_session_index(&mut conn, &changed).await.expect("rebuild");
        let written = rows_written(&mut conn).await - before;
        store
            .replace_session_index(&mut conn, &large_doc("org-a", "s-ref", 2_500..52_500))
            .await
            .expect("reference");
        let reference = session_tokens(&mut conn, "s-ref").await;
        assert_eq!(session_tokens(&mut conn, "s-big").await, reference);
        let difference = held.symmetric_difference(&reference).count();
        assert!(
            written <= i64::try_from(difference).expect("count") + 1,
            "a rebuild changing {difference} of {} tokens wrote {written} rows",
            reference.len()
        );
    }

    /// #676 for the server's rebuild (FSA13,
    /// [`EncryptedChatHistoryStore::replace_session_index_in_batches`]): an
    /// unchanged rebuild in batches writes no blind-index row, only its entry
    /// row, and one with a twentieth of its words replaced writes at most the
    /// difference and leaves exactly a fresh entry's tokens. The batches run on
    /// several pooled connections, so a counter that triggers keep in the
    /// database stands in for `total_changes()`, which counts one connection.
    #[tokio::test]
    async fn a_rebuild_in_batches_writes_only_the_tokens_that_changed() {
        let dir = tempfile::tempdir().expect("dir");
        let url =
            crate::connection::sqlite_url_from_path(&dir.path().join("index.sqlite")).expect("url");
        let db = crate::Database::open(&url, &crate::PoolConfig::default()).await.expect("db");
        let store = EncryptedChatHistoryStore::open_with_master_key(
            db.pool().clone(),
            SymmetricKey::from_bytes([7; KEY_LEN]),
        )
        .await
        .expect("store");
        for sql in [
            "CREATE TABLE token_writes (n INTEGER NOT NULL)",
            "INSERT INTO token_writes VALUES (0)",
            "CREATE TRIGGER token_inserted AFTER INSERT ON chat_blind_index \
             BEGIN UPDATE token_writes SET n = n + 1; END",
            "CREATE TRIGGER token_deleted AFTER DELETE ON chat_blind_index \
             BEGIN UPDATE token_writes SET n = n + 1; END",
        ] {
            sqlx::query(sql).execute(db.pool()).await.expect("counter");
        }
        let token_writes = || async {
            sqlx::query_scalar::<_, i64>("SELECT n FROM token_writes")
                .fetch_one(db.pool())
                .await
                .expect("token writes")
        };
        let rebuild = |doc: SessionIndexDocument| {
            let store = &store;
            let db = &db;
            async move {
                let prepared = store.prepare_session_index(&doc).expect("prepare");
                store
                    .replace_session_index_in_batches(db, &prepared, SESSION_INDEX_WRITE_BATCH_ROWS)
                    .await
                    .expect("in batches");
            }
        };
        let held_tokens = |session: &'static str| {
            let db = &db;
            async move {
                let mut conn = db.pool().acquire().await.expect("connection");
                session_tokens(&mut conn, session).await
            }
        };
        rebuild(large_doc("org-a", "s-big", 0..20_000)).await;
        let held = held_tokens("s-big").await;
        assert!(held.len() >= 20_000, "{} tokens", held.len());

        let before = token_writes().await;
        rebuild(large_doc("org-a", "s-big", 0..20_000)).await;
        assert_eq!(
            token_writes().await - before,
            0,
            "an unchanged rebuild of {} tokens writes only its entry row",
            held.len()
        );
        assert_eq!(held_tokens("s-big").await, held);
        let covered: Option<i64> = sqlx::query_scalar(
            "SELECT index_source_seq FROM chat_sessions WHERE session_id = 's-big'",
        )
        .fetch_one(db.pool())
        .await
        .expect("entry row");
        assert_eq!(covered, Some(1), "the entry row is marked covered again");

        let before = token_writes().await;
        rebuild(large_doc("org-a", "s-big", 1_000..21_000)).await;
        let written = token_writes().await - before;
        rebuild(large_doc("org-a", "s-ref", 1_000..21_000)).await;
        let reference = held_tokens("s-ref").await;
        assert_eq!(held_tokens("s-big").await, reference);
        let difference = held.symmetric_difference(&reference).count();
        assert!(
            written <= i64::try_from(difference).expect("count"),
            "a rebuild changing {difference} of {} tokens wrote {written} blind-index rows",
            reference.len()
        );
        db.close().await;
    }

    /// An append's compare-and-set guards the entry's recording sequence as
    /// well as its content hash (Fleet-Session-Archive.md §4 "How a rebuild
    /// writes"). The append reads the entry, then a rebuild writes content
    /// identical to what it read but marks the entry pending
    /// ([`PENDING_SOURCE_SEQ`]), as a rebuild's first step does before its
    /// blind index is complete. The append must lose the race and read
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

    /// #676: without `sqlite_stat1` (every database until something runs
    /// `ANALYZE`), the statements that read or delete one session's tokens
    /// find them by session or by key, never by a scan of the tenant's range
    /// of `idx_chat_blind_index_org_token` (with one tenant, the whole index).
    #[tokio::test]
    async fn session_token_statements_never_scan_the_tenant() {
        let db = crate::Database::open_in_memory().await.expect("database");
        let mut conn = db.pool().acquire().await.expect("connection");
        let analyzed: i64 =
            sqlx::query_scalar("SELECT count(*) FROM sqlite_schema WHERE name = 'sqlite_stat1'")
                .fetch_one(&mut *conn)
                .await
                .expect("sqlite_stat1");
        assert_eq!(analyzed, 0, "the planner decides without statistics");
        let statements = [
            SESSION_TOKENS_SQL.to_string(),
            delete_session_tokens_sql(&mut conn).to_string(),
            delete_tokens_sql(3),
        ];
        for sql in &statements {
            let plan: Vec<String> = sqlx::query(&format!("EXPLAIN QUERY PLAN {sql}"))
                .fetch_all(&mut *conn)
                .await
                .expect("plan")
                .iter()
                .map(|row| row.get("detail"))
                .collect();
            // By session, or by every column of a token's key.
            assert!(
                plan.iter().all(|step| step.starts_with("SEARCH ")
                    && (step.contains("idx_chat_blind_index_session (session_id=?)")
                        || (step.contains("token_hmac=?")
                            && step.contains("token_kind=?")
                            && step.contains("session_id=?")))),
                "{sql}\nplans as {plan:?}"
            );
        }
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
