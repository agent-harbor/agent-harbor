// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The history's PostgreSQL content store (FSA12 after SDS3;
//! `specs/Encrypted-Chat-History-Database.md`, Planned Changes "Tenant-scoped
//! history (FSA12)", "The PostgreSQL content store").
//!
//! [`PgContentStore`] is the PostgreSQL counterpart of SDS3's
//! [`super::Fts5HistoryStore`]. It keeps the history of every tenant and
//! member in two relations (migration `20261120000100_history_content_store`):
//!
//! - `conversations`: one row per conversation, led by `org_id` and
//!   `owner_user_id`. A member's row (a chat, an adapter source's
//!   conversation) is owned by the member; a coding session's row
//!   (`session-history`) belongs to the tenant and is owned by `''`
//!   ([`TENANT_WIDE_OWNER`]). The payload is the `AHZ1` zstd frame SDS3
//!   writes, and a row of Agent Harbor's own sources also keeps its
//!   chat-session record (`record`), which the chat-session seam
//!   ([`ChatSessionStore`]) reads and writes;
//! - `history_sync_cursors`: the member's per-source sync cursors.
//!
//! **Scoping.** Every statement names the tenant and the owner
//! (`org_id = $1 AND (owner_user_id = $2 OR owner_user_id = '')` for a read,
//! the exact owner for a write), and runs in a transaction signed for the
//! tenant and the member ([`crate::Database::begin_tenant_member_tx`]), or,
//! for a coding session's row, for the tenant alone
//! ([`crate::Database::begin_tenant_tx`]). On a hosted database the forced
//! tenant floor and the RESTRICTIVE owner policy
//! ([`crate::HOSTED_HISTORY_OWNER_POLICY`]) admit those rows only even where a
//! predicate is missing; the predicates stay so that the planner can use the
//! indexes they lead and so that a single-owner database (no row security)
//! behaves the same. Coding sessions are further limited to those the
//! caller's team may see, by a [`CodingSessionGate`] the server supplies.
//!
//! **Search** (the spec's "Candidates, then masking, then ranking"). SQL only
//! admits candidates: a conversation is one when every term of the query
//! matches its stored `tsvector` (`to_tsquery`, phrases with `<->`, prefixes
//! with `:*`) or its folded title or body `LIKE` the term's pattern, which
//! `pg_trgm`'s GIN index serves ([`super::query::PostgresTerm`]). The
//! candidates are read newest first and capped like SDS3's, then masked for
//! the reader and ranked in memory with SDS3's ranker
//! ([`super::rank_with_fts5`]) and snippet ([`super::snippet_of`]): masking is
//! per reader and must come before ranking, and one ranker gives both
//! dialects the same answer for the same corpus.
//!
//! **Bundle import and the sync state: a single-owner hub only** (HSS6;
//! `specs/Encrypted-Chat-History-Database.md`, "A single-owner hub on
//! PostgreSQL serves them"). On a database opened in the single-owner
//! PostgreSQL mode ([`crate::Database::is_single_owner_postgres`]) the store
//! serves bundle import ([`ChatSessionStore::import_target`],
//! [`ChatSessionStore::upsert_imported_session`],
//! [`ChatSessionStore::bundle_session_ids`]) and the backfill's sync state
//! ([`ChatSessionStore::sync_state`], [`ChatSessionStore::apply_envelope_page`],
//! [`ChatSessionStore::store_sync_read`]) with the same results as the
//! SQLite store, and writes a chat as the SQLite stores do: resolved to the
//! stored session by its account (spec §6.4 of
//! `specs/Chat-History-Sync-State.md`), with its account row, label and sync
//! row. The sync state's tables (migration
//! `20261117000100_chat_history_sync_state_tenancy`) are read and written by
//! the SQLite store's own statements (`crate::chat_history::sync`, made
//! portable by `state_sql`), with the records reached through
//! `RecordConn::Content`; each operation is one transaction signed for the
//! tenant and the member that holds the member's sync-state lock
//! (`super::sessions::lock_member_sync_state`). A listing envelope is kept
//! as an unsealed `AHZ1` frame: nothing is sealed or keyed here. The
//! open-time duplicate merge and seeding do not run: every write keeps its
//! session's sync row, and a chat stored without one gets one at its next
//! listing and read.
//!
//! **What is not served here.** Any other PostgreSQL database is a
//! multi-tenant server's: there the backfill's sync state machine, bundle
//! import and export and [`ChatSessionStore::sync_state`] answer
//! [`ChatHistoryError::InvalidArgument`], because the backfill needs a
//! member's browser profiles and does not run on a multi-tenant server, and
//! a tenant data move (a draft) brings the sync state with the rows.
//!
//! **The session index.** The coding sessions' FSA5 index lives on the same
//! relation: an entry is the tenant's `session-history` row, and
//! [`super::pg_session_index::PgSessionIndex`] writes, appends, searches and
//! excerpts it, so `GET /api/v1/search/sessions` and the history routes read
//! the same rows. Nothing is sealed or keyed on PostgreSQL: there are no
//! `chat_sessions`, `chat_blind_index` or `chat_history_meta` there.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use ah_domain_types::conversation::{
    Conversation, ConversationTranscript, HistorySearchHit, HistorySources,
    LLM_CHAT_HISTORY_SOURCE, SESSION_HISTORY_SOURCE, SyncCursor,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use sqlx::{AnyConnection, Row as _};

use super::fts_store::{body_of, transcript_from_payload, unit_to_str, zstd_pack};
use super::pg_session_index::PgSessionIndex;
use super::query::HistoryQuery;
use super::sessions::{ChatSessionStore, ChatSyncState, SearchIndexSummary, SignedSyncState};
use super::{
    ContentFilter, HistoryError, HistoryFilter, HistoryResult, HistoryStore, MAX_SCAN,
    MAX_SEARCH_CANDIDATES, MAX_SEARCH_LIMIT, SearchOutcome, SourceTally, SyncPage, adapter_store,
    filter_transcript, rank_with_fts5, request_of, snippet_of, sources_of, transcript_of,
    validate_sync_page,
};
use crate::chat_history::bundle::{bundle_selects, import_identity};
use crate::chat_history::sync::{
    ContentRecords, ExistingSession, RecordConn, SyncWriteMode, WriteIdentity, alias_target_in,
    apply_page_in, ensure_account_row_in, frame_envelope, read_without_write_in,
    update_sync_after_write, write_is_keyed,
};
use crate::chat_history::{
    BundleEntry, BundleError, BundleExportFilter, ChatAeadCipher, ChatConversationPayload,
    ChatHistoryError, ChatHistoryFacetValue, ChatHistoryFacets, ChatHistoryFilter,
    ChatHistoryResult, ChatHistoryScopedFacetValue, ChatModelFacetCache, ChatOrigin,
    ChatOriginFilter, ChatSearchHit, ChatSearchQuery, ChatSessionCount, ChatSessionSummary,
    ChatSourceCapture, ChatStorageTotals, ChatStructuredSearchHit, ConflictingConversation,
    DecryptedChatSession, EnvelopePage, HistoryScope, ImportTarget, ListingFilter,
    OpenMaintenanceReport, PageComparison, SearchProbes, SessionKind, SessionKindFilter,
    StoredImportTarget, SyncReadStored, SyncReadWrite, TENANT_WIDE_OWNER, UpsertChatSessionRequest,
    classify_upsert, compress_framed, decompress_framed, format_chat_timestamp, is_sync_provider,
    kept_identity, listing_fetch_limit, normalize_chat_timestamp, parse_chat_timestamp,
    select_listed, sort_sessions_newest_first, summary_of, sync_conversation_id,
};

/// How many ids one `IN (…)` list of a statement binds.
const ID_CHUNK: usize = 200;

/// The coding sessions a reader may see (the spec's team filter): the
/// server answers with the sessions of the reader's tenant and, where teams
/// scope sessions, of the reader's team (`existing_session_ids_for_team`,
/// as `GET /api/v1/search/sessions` filters its hits).
///
/// A store without a gate shows every coding session of its tenant: the
/// single-user case, where the deployment's one user sees all of them.
#[async_trait::async_trait]
pub trait CodingSessionGate: Send + Sync {
    /// The ids among `session_ids` the reader may see.
    ///
    /// # Errors
    ///
    /// A description of the failure; the read then fails rather than show
    /// a session the filter could not decide on.
    async fn admitted(&self, session_ids: &[String]) -> Result<BTreeSet<String>, String>;
}

/// A gate that admits no coding session: a multi-tenant request without a
/// team context (fail closed).
#[derive(Debug, Clone, Copy, Default)]
pub struct NoCodingSessions;

#[async_trait::async_trait]
impl CodingSessionGate for NoCodingSessions {
    async fn admitted(&self, _session_ids: &[String]) -> Result<BTreeSet<String>, String> {
        Ok(BTreeSet::new())
    }
}

/// The chat-session record a row of Agent Harbor's own sources keeps in its
/// `record` column, as an `AHZ1` frame of this JSON: what SDS3 keeps in
/// `history.sqlite`'s `chat_sessions` row, the columns, the summary, the
/// payload and the source capture.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct StoredSessionRecord {
    session_id: String,
    provider: String,
    profile_name: String,
    provider_conversation_id: Option<String>,
    origin: ChatOrigin,
    cipher: ChatAeadCipher,
    turn_count: u32,
    uncompressed_bytes: usize,
    compressed_bytes: usize,
    created_at: String,
    updated_at: String,
    summary: ChatSessionSummary,
    payload: ChatConversationPayload,
    account_key: Option<String>,
    account_label: Option<String>,
    #[serde(default)]
    source: Option<ChatSourceCapture>,
    #[serde(default)]
    source_uncompressed_bytes: Option<u64>,
    #[serde(default)]
    source_compressed_bytes: Option<u64>,
    /// The store's `content_hash` of the payload's JSON as it was written
    /// ([`PgContentStore::content_hash_of`]), which bundle import and an
    /// unversioned backfill read compare (HSS6). A record written before it
    /// was kept has none; [`Self::content_hash`] then hashes the payload it
    /// holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    content_hash: Option<Vec<u8>>,
}

impl StoredSessionRecord {
    /// The record of `session`, with its source capture.
    pub(super) fn of(
        session: &DecryptedChatSession,
        source: Option<ChatSourceCapture>,
    ) -> ChatHistoryResult<Self> {
        let (source_uncompressed_bytes, source_compressed_bytes) = match &source {
            Some(source) => {
                let json = serde_json::to_vec(source)?;
                let (_, compressed) = compress_framed(&json)?;
                (Some(json.len() as u64), Some(compressed as u64))
            }
            None => (None, None),
        };
        Ok(Self {
            session_id: session.session_id.clone(),
            provider: session.provider.clone(),
            profile_name: session.profile_name.clone(),
            provider_conversation_id: session.provider_conversation_id.clone(),
            origin: session.origin.clone(),
            cipher: session.cipher,
            turn_count: session.turn_count,
            uncompressed_bytes: session.uncompressed_bytes,
            compressed_bytes: session.compressed_bytes,
            created_at: session.created_at.clone(),
            updated_at: session.updated_at.clone(),
            summary: session.summary.clone(),
            payload: session.payload.clone(),
            account_key: session.account_key.clone(),
            account_label: session.account_label.clone(),
            source,
            source_uncompressed_bytes,
            source_compressed_bytes,
            content_hash: None,
        })
    }

    /// The record with `hash`, the content hash of the payload's JSON as the
    /// write received it.
    pub(super) fn with_content_hash(mut self, hash: Vec<u8>) -> Self {
        self.content_hash = Some(hash);
        self
    }

    /// The content hash of the payload as it was written (see the field).
    fn content_hash(&self) -> ChatHistoryResult<Vec<u8>> {
        match &self.content_hash {
            Some(hash) => Ok(hash.clone()),
            None => Ok(Sha256::digest(serde_json::to_vec(&self.payload)?).to_vec()),
        }
    }

    /// The record as the write-path resolution reads a stored session
    /// (`crate::chat_history::sync::ExistingSession`).
    fn existing(&self) -> ChatHistoryResult<ExistingSession> {
        let (in_agent_shell, incognito, ahr_session_id, ahr_path) = match &self.origin {
            ChatOrigin::AgentAsk {
                in_agent_shell,
                incognito,
                ahr_session_id,
                ahr_path,
            } => (
                i64::from(*in_agent_shell),
                i64::from(*incognito),
                ahr_session_id.clone(),
                ahr_path.clone(),
            ),
            ChatOrigin::Human { .. } => (0, 0, None, None),
        };
        Ok(ExistingSession {
            session_id: self.session_id.clone(),
            origin_kind: self.origin.origin_kind_str().to_string(),
            in_agent_shell,
            incognito,
            ahr_session_id,
            ahr_path,
            has_source: self.source.is_some(),
            content_hash: self.content_hash()?,
        })
    }

    /// The record as the `AHZ1` frame the column keeps.
    pub(super) fn frame(&self) -> ChatHistoryResult<Vec<u8>> {
        Ok(compress_framed(&serde_json::to_vec(self)?)?.0)
    }

    /// The record a column holds.
    pub(super) fn from_frame(frame: &[u8]) -> ChatHistoryResult<Self> {
        Ok(serde_json::from_slice(&decompress_framed(frame)?)?)
    }

    /// The session the record describes. As a SQLite store's read adds its
    /// `account_email` column to a payload that names none
    /// (`SessionColumns::into_session`), the session's label is added here:
    /// a keyed session's account label follows its account, so it is the
    /// record's, not the payload's as written.
    pub(super) fn session(&self) -> DecryptedChatSession {
        let mut payload = self.payload.clone();
        if let Some(label) = self.account_label.as_deref().filter(|label| !label.is_empty()) {
            payload
                .extra_metadata
                .entry("account_email".to_string())
                .or_insert_with(|| label.to_string());
        }
        DecryptedChatSession {
            session_id: self.session_id.clone(),
            provider: self.provider.clone(),
            profile_name: self.profile_name.clone(),
            provider_conversation_id: self.provider_conversation_id.clone(),
            origin: self.origin.clone(),
            cipher: self.cipher,
            turn_count: self.turn_count,
            uncompressed_bytes: self.uncompressed_bytes,
            compressed_bytes: self.compressed_bytes,
            created_at: self.created_at.clone(),
            updated_at: self.updated_at.clone(),
            summary: self.summary.clone(),
            payload,
            account_key: self.account_key.clone(),
            account_label: self.account_label.clone(),
        }
    }
}

/// A row of `conversations` as a listing reads it, without its payload.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RowKey {
    owner: String,
    id: String,
    source: String,
    partition: Option<String>,
    activity: String,
}

impl RowKey {
    fn is_tenant_wide(&self) -> bool {
        self.owner == TENANT_WIDE_OWNER
    }
}

/// A stored record with the owner of its row.
struct OwnedRecord {
    owner: String,
    record: StoredSessionRecord,
}

/// `$start, $start + 1, …` for `count` binds.
/// `text` as a PostgreSQL `text` value can hold it: PostgreSQL refuses the
/// NUL character in text (it is the one code point its `text` type cannot
/// store, <https://www.postgresql.org/docs/current/datatype-character.html>),
/// and a coding session's transcript can carry one (FSA13's re-run,
/// 2026-11-26). Each NUL becomes a space. Only the searchable columns are
/// written this way; the conversation and the record are kept exactly in
/// their `bytea` columns.
pub(super) fn pg_text(text: &str) -> std::borrow::Cow<'_, str> {
    if text.contains('\0') {
        std::borrow::Cow::Owned(text.replace('\0', " "))
    } else {
        std::borrow::Cow::Borrowed(text)
    }
}

pub(super) fn placeholders(start: usize, count: usize) -> String {
    (start..start + count).map(|n| format!("${n}")).collect::<Vec<_>>().join(", ")
}

/// A failure to open a signed transaction, as the store's error: a member
/// whose membership ended is refused (`403` at the routes), as the member
/// transaction refuses it.
pub(super) fn tx_error(error: crate::Error) -> ChatHistoryError {
    match error {
        crate::Error::MembershipInactive => ChatHistoryError::ScopeRefused(
            "the member no longer holds an active membership of the organization".to_string(),
        ),
        crate::Error::Database(inner) => ChatHistoryError::Database(inner),
        other => ChatHistoryError::DatabaseOpen(other.to_string()),
    }
}

/// A [`HistoryError`] as a [`ChatHistoryError`], keeping a store failure.
pub(super) fn into_store_error(error: HistoryError) -> ChatHistoryError {
    match error {
        HistoryError::Store(inner) => inner,
        other => ChatHistoryError::InvalidArgument(other.to_string()),
    }
}

/// The refusal of an operation the content store does not serve (see the
/// module documentation).
fn not_served(what: &str) -> ChatHistoryError {
    ChatHistoryError::InvalidArgument(format!(
        "the PostgreSQL history content store serves {what} only on a single-owner hub: the \
         backfill's sync state is a single-user deployment's (Encrypted-Chat-History-Database.md, \
         \"The chat-session seam on PostgreSQL\")"
    ))
}

/// The own sources a chat-session listing of `kind` reads.
fn own_sources(kind: SessionKindFilter) -> &'static [&'static str] {
    match kind {
        SessionKindFilter::All => &[LLM_CHAT_HISTORY_SOURCE, SESSION_HISTORY_SOURCE],
        SessionKindFilter::Chat => &[LLM_CHAT_HISTORY_SOURCE],
        SessionKindFilter::Coding => &[SESSION_HISTORY_SOURCE],
    }
}

/// The own sources a structured listing of `filter` reads.
fn structured_sources(filter: &ChatHistoryFilter) -> Vec<&'static str> {
    if filter.kinds.is_empty() {
        return vec![LLM_CHAT_HISTORY_SOURCE, SESSION_HISTORY_SOURCE];
    }
    let mut sources = Vec::new();
    if filter.kinds.contains(&SessionKind::Chat) {
        sources.push(LLM_CHAT_HISTORY_SOURCE);
    }
    if filter.kinds.contains(&SessionKind::Coding) {
        sources.push(SESSION_HISTORY_SOURCE);
    }
    sources
}

/// Whether `session` passes every filter of `filter`: the routing-column
/// filters the SQLite stores apply in SQL (`ChatHistoryFilter::sql_predicates`),
/// evaluated on the decoded record with the same rules (ASCII
/// case-insensitive values, `updated_after` inclusive, `updated_before`
/// exclusive), then the content filters.
fn admits_structured(filter: &ChatHistoryFilter, session: &DecryptedChatSession) -> bool {
    let lower = |value: &str| value.to_ascii_lowercase();
    if !filter.kinds.is_empty() && !filter.kinds.contains(&session.session_kind()) {
        return false;
    }
    let provider = lower(&session.provider);
    if !filter.providers.is_empty() && !filter.providers.iter().any(|p| lower(p) == provider) {
        return false;
    }
    if filter.not_providers.iter().any(|p| lower(p) == provider) {
        return false;
    }
    if !filter.accounts.is_empty() {
        let Some(account) = session.account_email().map(lower) else {
            return false;
        };
        if !filter.accounts.iter().any(|a| lower(a) == account) {
            return false;
        }
    }
    let profile = lower(&session.profile_name);
    if !filter.profiles.is_empty() && !filter.profiles.iter().any(|p| lower(p) == profile) {
        return false;
    }
    if !filter.origins.is_empty()
        && !filter
            .origins
            .iter()
            .any(|origin| origin.as_str() == session.origin.origin_kind_str())
    {
        return false;
    }
    let updated = parse_chat_timestamp(&session.updated_at);
    if let Some(after) = filter.updated_after {
        if updated.is_none_or(|updated| updated < after) {
            return false;
        }
    }
    if let Some(before) = filter.updated_before {
        if updated.is_none_or(|updated| updated >= before) {
            return false;
        }
    }
    filter.matches_decrypted(session)
}

/// Facet values by descending count, then value.
fn sorted_facet(counts: BTreeMap<String, u64>) -> Vec<ChatHistoryFacetValue> {
    let mut out: Vec<ChatHistoryFacetValue> = counts
        .into_iter()
        .map(|(value, count)| ChatHistoryFacetValue { value, count })
        .collect();
    out.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.value.cmp(&b.value)));
    out
}

/// Provider-scoped facet values by descending count, then value, then
/// provider.
fn sorted_scoped_facet(
    counts: BTreeMap<(String, String), u64>,
) -> Vec<ChatHistoryScopedFacetValue> {
    let mut out: Vec<ChatHistoryScopedFacetValue> = counts
        .into_iter()
        .map(|((value, provider), count)| ChatHistoryScopedFacetValue {
            value,
            provider,
            count,
        })
        .collect();
    out.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then_with(|| a.value.cmp(&b.value))
            .then_with(|| a.provider.cmp(&b.provider))
    });
    out
}

/// The conversation of a stored chat or coding session: [`transcript_of`],
/// with the source of the row it is written to.
pub(super) fn conversation_of_session(
    session: &DecryptedChatSession,
    coding: bool,
) -> ConversationTranscript {
    let mut transcript = transcript_of(session.clone());
    if coding {
        transcript.conversation.source = SESSION_HISTORY_SOURCE.to_string();
        transcript.conversation.partition = None;
    }
    transcript
}

/// Insert or replace the row `(org_id, owner, transcript.conversation.id)`
/// on `conn`, with `record` for a row of Agent Harbor's own sources. The
/// search vector is a stored generated column, so it follows the title and
/// the body.
///
/// `index` is a session-index entry's content hash and covered recording
/// sequence ([`super::pg_session_index`]); any other write leaves the row's
/// index columns as they are (`NULL` on a new row), as a chat-session write
/// leaves `index_source_seq` alone on SQLite.
pub(super) async fn write_row(
    conn: &mut AnyConnection,
    org_id: &str,
    owner: &str,
    transcript: &ConversationTranscript,
    record: Option<Vec<u8>>,
    index: Option<(&[u8], i64)>,
) -> HistoryResult<()> {
    let conversation = &transcript.conversation;
    let body = body_of(transcript);
    let payload = zstd_pack(
        &serde_json::to_vec(transcript).map_err(|error| HistoryError::Index(error.to_string()))?,
    )?;
    let participants = serde_json::to_string(&conversation.participants)
        .map_err(|error| HistoryError::Index(error.to_string()))?;
    let activity = adapter_store::activity_key(transcript);
    let index_set = if index.is_some() {
        ", content_hash = EXCLUDED.content_hash, index_source_seq = EXCLUDED.index_source_seq"
    } else {
        ""
    };
    let sql = format!(
        "INSERT INTO conversations (org_id, owner_user_id, id, source, partition, platform, \
             platform_conversation_id, unit, title, participants, first_activity, \
             last_activity, activity, message_count, url, body, payload, record, \
             content_hash, index_source_seq) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, \
             $18, $19, $20) \
         ON CONFLICT (org_id, owner_user_id, id) DO UPDATE SET \
             source = EXCLUDED.source, partition = EXCLUDED.partition, \
             platform = EXCLUDED.platform, \
             platform_conversation_id = EXCLUDED.platform_conversation_id, \
             unit = EXCLUDED.unit, title = EXCLUDED.title, \
             participants = EXCLUDED.participants, \
             first_activity = EXCLUDED.first_activity, \
             last_activity = EXCLUDED.last_activity, activity = EXCLUDED.activity, \
             message_count = EXCLUDED.message_count, url = EXCLUDED.url, \
             body = EXCLUDED.body, payload = EXCLUDED.payload, record = EXCLUDED.record\
             {index_set}"
    );
    sqlx::query(&sql)
        .bind(org_id)
        .bind(owner)
        .bind(&conversation.id)
        .bind(&conversation.source)
        .bind(&conversation.partition)
        .bind(&conversation.platform)
        .bind(&conversation.platform_conversation_id)
        .bind(unit_to_str(conversation.unit))
        .bind(pg_text(&conversation.title).as_ref())
        .bind(&participants)
        .bind(&conversation.first_activity)
        .bind(&conversation.last_activity)
        .bind(&activity)
        .bind(i64::from(conversation.message_count))
        .bind(conversation.url.as_deref().map(|url| pg_text(url).into_owned()))
        .bind(pg_text(&body).as_ref())
        .bind(&payload)
        .bind(record)
        .bind(index.map(|(hash, _)| hash.to_vec()))
        .bind(index.map(|(_, seq)| seq))
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// The key adapter conversation ids are minted with on PostgreSQL. The id
/// of a `messages`, `email` or `forums` conversation is a MAC of its
/// platform identity (`adapter_store::mint_conversation_id`), so a second
/// sync of the same platform conversation merges into the stored one. The
/// SQLite stores key it with a secret, because there the identity is sealed
/// or page-encrypted; the PostgreSQL relation keeps the platform identity in
/// the clear in its own columns (`partition`, `platform_conversation_id`),
/// so a secret key would hide nothing, and a constant one keeps the ids
/// stable without any key material on the server.
const ADAPTER_ID_KEY: &[u8] = b"AH/history/postgres-content-store/adapter-id/v1";

/// The history store over PostgreSQL (see the module documentation), scoped
/// to one tenant and one member.
#[derive(Clone)]
pub struct PgContentStore {
    db: crate::Database,
    /// The tenant and the member, as rows store them (the single-user scope
    /// as [`crate::SINGLE_OWNER_PRINCIPAL`], `HistoryScope::stored_for`).
    scope: HistoryScope,
    /// Which coding sessions the reader may see; `None` admits every one of
    /// the tenant (a single-user deployment).
    coding_sessions: Option<Arc<dyn CodingSessionGate>>,
    max_candidates: usize,
    max_scan: usize,
    open_report: Arc<OpenMaintenanceReport>,
    /// Whether this is a single-owner hub's store, which serves bundle
    /// import and the backfill's sync state (HSS6): the database was opened
    /// in the single-owner PostgreSQL mode
    /// ([`crate::Database::is_single_owner_postgres`]). Any other PostgreSQL
    /// database is a multi-tenant server's, which refuses them.
    serves_sync_state: bool,
}

impl std::fmt::Debug for PgContentStore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PgContentStore")
            .field("org_id", &self.scope.org_id())
            .finish_non_exhaustive()
    }
}

impl PgContentStore {
    /// The content store of `scope` over the PostgreSQL database `db`.
    ///
    /// # Errors
    ///
    /// [`ChatHistoryError::InvalidArgument`] when `db` is not PostgreSQL: a
    /// SQLite deployment's content store is `history.sqlite`.
    pub fn new(db: crate::Database, scope: HistoryScope) -> ChatHistoryResult<Self> {
        if db.backend() != crate::DatabaseBackend::Postgres {
            return Err(ChatHistoryError::InvalidArgument(
                "the history content store is PostgreSQL's; a SQLite deployment keeps its \
                 history in history.sqlite"
                    .to_string(),
            ));
        }
        Ok(Self {
            scope: scope.stored_for(true),
            coding_sessions: None,
            max_candidates: MAX_SEARCH_CANDIDATES,
            max_scan: MAX_SCAN,
            open_report: Arc::default(),
            serves_sync_state: db.is_single_owner_postgres(),
            db,
        })
    }

    /// Refuse `what` unless this store serves the sync state (see
    /// [`Self::serves_sync_state`]).
    fn served(&self, what: &str) -> ChatHistoryResult<()> {
        if self.serves_sync_state {
            Ok(())
        } else {
            Err(not_served(what))
        }
    }

    /// The sync state of the store's tenant and member in its database.
    fn signed_state(&self) -> SignedSyncState<'_> {
        SignedSyncState::new(&self.db, &self.scope)
    }

    /// The store with `gate` deciding which coding sessions the reader sees.
    #[must_use]
    pub fn with_coding_session_gate(mut self, gate: Arc<dyn CodingSessionGate>) -> Self {
        self.coding_sessions = Some(gate);
        self
    }

    /// The store with smaller caps on what one read decodes, so a test can
    /// reach them with a handful of conversations.
    #[doc(hidden)]
    #[must_use]
    pub fn with_caps(mut self, max_candidates: usize, max_scan: usize) -> Self {
        self.max_candidates = max_candidates.max(1);
        self.max_scan = max_scan.max(1);
        self
    }

    /// The coding-session index over the same relation ([`PgSessionIndex`]).
    pub fn session_index(&self) -> PgSessionIndex {
        PgSessionIndex::new()
    }

    /// A transaction signed for the store's tenant and member.
    async fn member_tx(&self) -> ChatHistoryResult<sqlx::Transaction<'_, sqlx::Any>> {
        self.db
            .begin_tenant_member_tx(self.scope.org_id(), self.scope.owner_user_id())
            .await
            .map_err(tx_error)
    }

    /// A transaction signed for the store's tenant alone: where a coding
    /// session's tenant-wide row is written.
    async fn tenant_tx(&self) -> ChatHistoryResult<sqlx::Transaction<'_, sqlx::Any>> {
        self.db.begin_tenant_tx(self.scope.org_id()).await.map_err(tx_error)
    }

    /// `keys` without the coding sessions the reader may not see.
    async fn admit_coding(&self, keys: Vec<RowKey>) -> ChatHistoryResult<Vec<RowKey>> {
        let Some(gate) = &self.coding_sessions else {
            return Ok(keys);
        };
        let coding: Vec<String> = keys
            .iter()
            .filter(|key| key.is_tenant_wide())
            .map(|key| key.id.clone())
            .collect();
        if coding.is_empty() {
            return Ok(keys);
        }
        let admitted = gate.admitted(&coding).await.map_err(|error| {
            ChatHistoryError::InvalidArgument(format!("the team filter failed: {error}"))
        })?;
        Ok(keys
            .into_iter()
            .filter(|key| !key.is_tenant_wide() || admitted.contains(&key.id))
            .collect())
    }

    /// Whether the reader may see the coding session `session_id`.
    async fn admits_coding_session(&self, session_id: &str) -> ChatHistoryResult<bool> {
        let Some(gate) = &self.coding_sessions else {
            return Ok(true);
        };
        let admitted = gate.admitted(&[session_id.to_string()]).await.map_err(|error| {
            ChatHistoryError::InvalidArgument(format!("the team filter failed: {error}"))
        })?;
        Ok(admitted.contains(session_id))
    }

    /// The rows of `sources` the reader may see (and of `partition`, when
    /// given), newest first, at most `limit`; with `query`, only its
    /// candidates (the module documentation's "Search"). Coding sessions
    /// the reader may not see are dropped after the read, so a listing may
    /// return fewer than `limit` though more exist.
    async fn row_keys(
        &self,
        sources: &[&str],
        partition: Option<&str>,
        query: Option<&HistoryQuery>,
        limit: Option<usize>,
    ) -> HistoryResult<Vec<RowKey>> {
        if sources.is_empty() {
            return Ok(Vec::new());
        }
        let mut binds: Vec<String> = vec![
            self.scope.org_id().to_string(),
            self.scope.owner_user_id().to_string(),
        ];
        let mut sql = format!(
            "SELECT owner_user_id, id, source, partition, activity FROM conversations \
             WHERE org_id = $1 AND (owner_user_id = $2 OR owner_user_id = '') \
               AND source IN ({})",
            placeholders(3, sources.len())
        );
        binds.extend(sources.iter().map(|source| (*source).to_string()));
        if let Some(partition) = partition {
            binds.push(partition.to_string());
            sql.push_str(&format!(" AND partition = ${}", binds.len()));
        }
        if let Some(query) = query {
            for term in query.postgres_terms() {
                binds.push(term.tsquery);
                let tsquery = binds.len();
                binds.push(term.like_pattern);
                let pattern = binds.len();
                sql.push_str(&format!(
                    " AND (search_vector @@ to_tsquery('simple', ah_history_unaccent(${tsquery})) \
                       OR ah_history_fold(title) LIKE ah_history_fold(${pattern}) \
                       OR ah_history_fold(body) LIKE ah_history_fold(${pattern}))"
                ));
            }
        }
        sql.push_str(" ORDER BY activity DESC, id, owner_user_id DESC");
        if limit.is_some() {
            sql.push_str(&format!(" LIMIT ${}", binds.len() + 1));
        }
        let mut statement = sqlx::query(&sql);
        for value in &binds {
            statement = statement.bind(value.as_str());
        }
        if let Some(limit) = limit {
            statement = statement.bind(i64::try_from(limit).unwrap_or(i64::MAX));
        }
        let mut tx = self.member_tx().await?;
        let rows = statement.fetch_all(&mut *tx).await.map_err(|error| match query {
            // The compiler quotes every lexeme, so a refused query is a
            // defect, reported as an invalid query rather than a failure.
            Some(_) => {
                HistoryError::InvalidQuery(format!("the search index refused the query: {error}"))
            }
            None => HistoryError::from(error),
        })?;
        tx.commit().await?;
        let mut keys = Vec::with_capacity(rows.len());
        for row in &rows {
            keys.push(RowKey {
                owner: row.try_get("owner_user_id")?,
                id: row.try_get("id")?,
                source: row.try_get("source")?,
                partition: row.try_get("partition")?,
                activity: row.try_get("activity")?,
            });
        }
        Ok(self.admit_coding(keys).await?)
    }

    /// The payloads of `keys`, in their order, read in chunks; a row gone
    /// since its key was read is skipped.
    async fn load_transcripts(
        &self,
        keys: &[RowKey],
        filter: &HistoryFilter,
        limit: usize,
    ) -> HistoryResult<Vec<ConversationTranscript>> {
        let mut out = Vec::new();
        for chunk in keys.chunks(ID_CHUNK) {
            if out.len() >= limit {
                break;
            }
            let ids: BTreeSet<&str> = chunk.iter().map(|key| key.id.as_str()).collect();
            let sql = format!(
                "SELECT owner_user_id, id, payload FROM conversations \
                 WHERE org_id = $1 AND (owner_user_id = $2 OR owner_user_id = '') \
                   AND id IN ({})",
                placeholders(3, ids.len())
            );
            let mut statement =
                sqlx::query(&sql).bind(self.scope.org_id()).bind(self.scope.owner_user_id());
            for id in &ids {
                statement = statement.bind(*id);
            }
            let mut tx = self.member_tx().await?;
            let rows = statement.fetch_all(&mut *tx).await?;
            tx.commit().await?;
            let mut payloads: BTreeMap<(String, String), Vec<u8>> = BTreeMap::new();
            for row in &rows {
                payloads.insert(
                    (row.try_get("owner_user_id")?, row.try_get("id")?),
                    row.try_get("payload")?,
                );
            }
            for key in chunk {
                if out.len() >= limit {
                    break;
                }
                let Some(payload) = payloads.get(&(key.owner.clone(), key.id.clone())) else {
                    continue;
                };
                let transcript = transcript_from_payload(payload)?;
                if filter.admits(&transcript.conversation) {
                    out.push(transcript);
                }
            }
        }
        Ok(out)
    }

    /// The conversations `filter` admits, newest first, up to `limit`.
    async fn list(&self, filter: &HistoryFilter, limit: usize) -> HistoryResult<Vec<Conversation>> {
        let sources: Vec<&str> = filter.sources.iter().map(String::as_str).collect();
        let keys = self
            .row_keys(
                &sources,
                filter.partition.as_deref(),
                None,
                Some(self.max_scan),
            )
            .await?;
        Ok(self
            .load_transcripts(&keys, filter, limit.max(1))
            .await?
            .into_iter()
            .map(|transcript| transcript.conversation)
            .collect())
    }

    /// The conversation `id`, the member's own row before the tenant's
    /// coding session of the same id; a coding session the reader may not
    /// see is not found.
    async fn find_transcript(
        &self,
        id: &str,
        filter: &HistoryFilter,
    ) -> HistoryResult<Option<ConversationTranscript>> {
        let mut tx = self.member_tx().await?;
        let rows = sqlx::query(
            "SELECT owner_user_id, payload FROM conversations \
             WHERE org_id = $1 AND (owner_user_id = $2 OR owner_user_id = '') AND id = $3 \
             ORDER BY owner_user_id DESC",
        )
        .bind(self.scope.org_id())
        .bind(self.scope.owner_user_id())
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        for row in &rows {
            let owner: String = row.try_get("owner_user_id")?;
            if owner == TENANT_WIDE_OWNER && !self.admits_coding_session(id).await? {
                continue;
            }
            let payload: Vec<u8> = row.try_get("payload")?;
            let transcript = transcript_from_payload(&payload)?;
            if filter.admits(&transcript.conversation) {
                return Ok(Some(transcript));
            }
        }
        Ok(None)
    }

    /// Write `incoming`, an adapter source's conversation, merged with the
    /// member's stored conversation of the same platform identity, under the
    /// id minted for it, on `conn` (the member's transaction).
    async fn upsert_adapter_in(
        &self,
        conn: &mut AnyConnection,
        id_key: &[u8],
        incoming: &ConversationTranscript,
    ) -> HistoryResult<()> {
        let (partition, platform_id) = adapter_store::adapter_identity(incoming)?;
        let conversation = &incoming.conversation;
        let id = adapter_store::mint_conversation_id(
            id_key,
            &conversation.source,
            partition,
            &conversation.platform,
            platform_id,
        )?;
        let mut incoming = incoming.clone();
        incoming.conversation.id = id.clone();
        let stored = sqlx::query(
            "SELECT payload FROM conversations \
             WHERE org_id = $1 AND owner_user_id = $2 AND id = $3 FOR UPDATE",
        )
        .bind(self.scope.org_id())
        .bind(self.scope.owner_user_id())
        .bind(&id)
        .fetch_optional(&mut *conn)
        .await?;
        let merged = match stored {
            Some(row) => {
                let payload: Vec<u8> = row.try_get("payload")?;
                adapter_store::merge(transcript_from_payload(&payload)?, incoming)
            }
            None => adapter_store::normalize(incoming),
        };
        write_row(
            conn,
            self.scope.org_id(),
            self.scope.owner_user_id(),
            &merged,
            None,
            None,
        )
        .await
    }

    /// Write `cursor` as the member's cursor of its source and partition.
    async fn put_sync_cursor(&self, cursor: &SyncCursor) -> HistoryResult<()> {
        let mut tx = self.member_tx().await?;
        sqlx::query(
            "INSERT INTO history_sync_cursors (org_id, owner_user_id, source, partition_key, \
                 position, complete, synced_conversations, updated_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
             ON CONFLICT (org_id, owner_user_id, source, partition_key) DO UPDATE SET \
                 position = EXCLUDED.position, complete = EXCLUDED.complete, \
                 synced_conversations = EXCLUDED.synced_conversations, \
                 updated_at = EXCLUDED.updated_at",
        )
        .bind(self.scope.org_id())
        .bind(self.scope.owner_user_id())
        .bind(&cursor.source)
        .bind(cursor.partition.as_deref().unwrap_or_default())
        .bind(&cursor.position)
        .bind(i64::from(cursor.complete))
        .bind(i64::try_from(cursor.synced_conversations).unwrap_or(i64::MAX))
        .bind(&cursor.updated_at)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The chat-session records of `sources` the reader may see, newest
    /// first, at most `limit` read (coding sessions the reader may not see
    /// are dropped after the read).
    async fn records(&self, sources: &[&str], limit: usize) -> ChatHistoryResult<Vec<OwnedRecord>> {
        if sources.is_empty() {
            return Ok(Vec::new());
        }
        let sql = format!(
            "SELECT owner_user_id, id, record FROM conversations \
             WHERE org_id = $1 AND (owner_user_id = $2 OR owner_user_id = '') \
               AND record IS NOT NULL AND source IN ({}) \
             ORDER BY activity DESC, id, owner_user_id DESC LIMIT ${}",
            placeholders(3, sources.len()),
            3 + sources.len()
        );
        let mut statement =
            sqlx::query(&sql).bind(self.scope.org_id()).bind(self.scope.owner_user_id());
        for source in sources {
            statement = statement.bind(*source);
        }
        let statement = statement.bind(i64::try_from(limit).unwrap_or(i64::MAX));
        let mut tx = self.member_tx().await?;
        let rows = statement.fetch_all(&mut *tx).await?;
        tx.commit().await?;
        let mut owned = Vec::with_capacity(rows.len());
        for row in &rows {
            let frame: Vec<u8> = row.try_get("record")?;
            owned.push(OwnedRecord {
                owner: row.try_get("owner_user_id")?,
                record: StoredSessionRecord::from_frame(&frame)?,
            });
        }
        self.admit_records(owned).await
    }

    /// `records` without the coding sessions the reader may not see.
    async fn admit_records(
        &self,
        records: Vec<OwnedRecord>,
    ) -> ChatHistoryResult<Vec<OwnedRecord>> {
        let Some(gate) = &self.coding_sessions else {
            return Ok(records);
        };
        let coding: Vec<String> = records
            .iter()
            .filter(|record| record.owner == TENANT_WIDE_OWNER)
            .map(|record| record.record.session_id.clone())
            .collect();
        if coding.is_empty() {
            return Ok(records);
        }
        let admitted = gate.admitted(&coding).await.map_err(|error| {
            ChatHistoryError::InvalidArgument(format!("the team filter failed: {error}"))
        })?;
        Ok(records
            .into_iter()
            .filter(|record| {
                record.owner != TENANT_WIDE_OWNER || admitted.contains(&record.record.session_id)
            })
            .collect())
    }

    /// The record stored under exactly `session_id` that the reader may
    /// see: the member's own before the tenant's coding session.
    async fn record_of(&self, session_id: &str) -> ChatHistoryResult<Option<StoredSessionRecord>> {
        let mut tx = self.member_tx().await?;
        let rows = sqlx::query(
            "SELECT owner_user_id, record FROM conversations \
             WHERE org_id = $1 AND (owner_user_id = $2 OR owner_user_id = '') AND id = $3 \
               AND record IS NOT NULL \
             ORDER BY owner_user_id DESC",
        )
        .bind(self.scope.org_id())
        .bind(self.scope.owner_user_id())
        .bind(session_id)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        for row in &rows {
            let owner: String = row.try_get("owner_user_id")?;
            if owner == TENANT_WIDE_OWNER && !self.admits_coding_session(session_id).await? {
                continue;
            }
            let frame: Vec<u8> = row.try_get("record")?;
            return Ok(Some(StoredSessionRecord::from_frame(&frame)?));
        }
        Ok(None)
    }

    /// Write a chat as the member's row, or a coding session as the
    /// tenant's, replacing what the same id held. A request without a source
    /// capture keeps the stored one, as the SQLite stores keep it.
    async fn upsert_record(&self, req: &UpsertChatSessionRequest) -> ChatHistoryResult<String> {
        let (kind, payload_email) = classify_upsert(req)?;
        let coding = kind == SessionKind::Coding;
        let account_label = req
            .account
            .as_ref()
            .and_then(|account| account.label.clone().or_else(|| payload_email.clone()));
        let session = session_of_request(
            req,
            kind,
            req.session_id.clone(),
            req.origin.clone(),
            account_label,
        )?;
        let owner = if coding {
            TENANT_WIDE_OWNER
        } else {
            self.scope.owner_user_id()
        };
        let mut tx = if coding {
            self.tenant_tx().await?
        } else {
            self.member_tx().await?
        };
        let source = match &req.source {
            Some(source) => Some(source.clone()),
            None => {
                let stored = sqlx::query(
                    "SELECT record FROM conversations \
                     WHERE org_id = $1 AND owner_user_id = $2 AND id = $3 FOR UPDATE",
                )
                .bind(self.scope.org_id())
                .bind(owner)
                .bind(&req.session_id)
                .fetch_optional(&mut *tx)
                .await?;
                match stored {
                    Some(row) => match row.try_get::<Option<Vec<u8>>, _>("record")? {
                        Some(frame) => StoredSessionRecord::from_frame(&frame)?.source,
                        None => None,
                    },
                    None => None,
                }
            }
        };
        let payload_hash = self.content_hash_of(&serde_json::to_vec(&req.payload)?);
        let record = StoredSessionRecord::of(&session, source)?
            .with_content_hash(payload_hash)
            .frame()?;
        let transcript = conversation_of_session(&session, coding);
        write_row(
            &mut tx,
            self.scope.org_id(),
            owner,
            &transcript,
            Some(record),
            None,
        )
        .await
        .map_err(into_store_error)?;
        tx.commit().await?;
        Ok(req.session_id.clone())
    }

    /// Every session the reader may see, newest first, at most
    /// [`Self::max_scan`] read.
    async fn all_sessions(&self) -> ChatHistoryResult<Vec<OwnedRecord>> {
        self.records(own_sources(SessionKindFilter::All), self.max_scan).await
    }
}

/// The session a chat-session write stores: `req` under `session_id` and
/// `origin` (the stored session's, when the write resolves to one), with
/// `account_label`. The sizes and the summary are the request's, and the
/// payload records its kind, as every store's record does.
fn session_of_request(
    req: &UpsertChatSessionRequest,
    kind: SessionKind,
    session_id: String,
    origin: ChatOrigin,
    account_label: Option<String>,
) -> ChatHistoryResult<DecryptedChatSession> {
    let payload_json = serde_json::to_vec(&req.payload)?;
    let (_, compressed_bytes) = compress_framed(&payload_json)?;
    let mut payload = req.payload.clone();
    payload
        .extra_metadata
        .entry("session_kind".to_string())
        .or_insert_with(|| kind.as_str().to_string());
    Ok(DecryptedChatSession {
        session_id,
        provider: req.provider.clone(),
        profile_name: req.profile_name.clone(),
        provider_conversation_id: req.provider_conversation_id.clone(),
        origin,
        cipher: req.cipher,
        turn_count: u32::try_from(req.payload.turns.len()).unwrap_or(u32::MAX),
        uncompressed_bytes: payload_json.len(),
        compressed_bytes,
        created_at: normalize_chat_timestamp(&req.created_at),
        updated_at: normalize_chat_timestamp(&req.updated_at),
        summary: summary_of(req),
        payload,
        account_key: req.account.as_ref().map(|account| account.account_key.clone()),
        account_label,
    })
}

/// The member's chat-session records as the sync state's steps read and
/// relabel them ([`RecordConn::Content`]): a single-owner hub keeps them in
/// `conversations`, on the sync state's own connection (HSS6).
struct MemberRecords<'a> {
    scope: &'a HistoryScope,
}

#[async_trait::async_trait]
impl ContentRecords for MemberRecords<'_> {
    async fn updated_at(
        &self,
        conn: &mut AnyConnection,
        session_id: &str,
    ) -> ChatHistoryResult<Option<String>> {
        Ok(record_in(conn, self.scope, session_id).await?.map(|record| record.updated_at))
    }

    /// Every chat of the account takes `email` as its label, its record and
    /// its conversation alike (the conversation names the account's label
    /// as its owner's participant).
    async fn relabel(
        &self,
        conn: &mut AnyConnection,
        provider: &str,
        account_key: &str,
        email: &str,
    ) -> ChatHistoryResult<()> {
        let rows = sqlx::query(
            "SELECT record FROM conversations \
             WHERE org_id = $1 AND owner_user_id = $2 AND source = $3 AND platform = $4 \
               AND record IS NOT NULL \
             ORDER BY id FOR UPDATE",
        )
        .bind(self.scope.org_id())
        .bind(self.scope.owner_user_id())
        .bind(LLM_CHAT_HISTORY_SOURCE)
        .bind(provider)
        .fetch_all(&mut *conn)
        .await?;
        for row in &rows {
            let frame: Vec<u8> = row.try_get("record")?;
            let mut record = StoredSessionRecord::from_frame(&frame)?;
            if record.account_key.as_deref() != Some(account_key)
                || record.account_label.as_deref() == Some(email)
            {
                continue;
            }
            record.account_label = Some(email.to_string());
            let transcript = conversation_of_session(&record.session(), false);
            write_row(
                conn,
                self.scope.org_id(),
                self.scope.owner_user_id(),
                &transcript,
                Some(record.frame()?),
                None,
            )
            .await
            .map_err(into_store_error)?;
        }
        Ok(())
    }
}

/// The record stored under exactly `session_id` that the member reads (its
/// own before the tenant's coding session), on `conn`.
async fn record_in(
    conn: &mut AnyConnection,
    scope: &HistoryScope,
    session_id: &str,
) -> ChatHistoryResult<Option<StoredSessionRecord>> {
    let row = sqlx::query(
        "SELECT record FROM conversations \
         WHERE org_id = $1 AND (owner_user_id = $2 OR owner_user_id = '') AND id = $3 \
           AND record IS NOT NULL \
         ORDER BY owner_user_id DESC LIMIT 1",
    )
    .bind(scope.org_id())
    .bind(scope.owner_user_id())
    .bind(session_id)
    .fetch_optional(&mut *conn)
    .await?;
    match row {
        Some(row) => Ok(Some(StoredSessionRecord::from_frame(
            &row.try_get::<Vec<u8>, _>("record")?,
        )?)),
        None => Ok(None),
    }
}

/// Whether a record is stored under `session_id` for the member (its own or
/// the tenant's): the `chat_sessions` primary key a SQLite store checks
/// before it resolves an alias, and the collision it refuses
/// (`crate::chat_history::sync::unmatched_write_collides`).
async fn record_exists_in(
    conn: &mut AnyConnection,
    scope: &HistoryScope,
    session_id: &str,
) -> ChatHistoryResult<bool> {
    Ok(sqlx::query(
        "SELECT 1 AS one FROM conversations \
         WHERE org_id = $1 AND (owner_user_id = $2 OR owner_user_id = '') AND id = $3 \
           AND record IS NOT NULL",
    )
    .bind(scope.org_id())
    .bind(scope.owner_user_id())
    .bind(session_id)
    .fetch_optional(&mut *conn)
    .await?
    .is_some())
}

/// The stored session a write updates, by the rule of
/// `crate::chat_history::sync::resolve_write_target_in` (spec §6.4), over the
/// member's chat records: a chat of a backfill provider by provider, account
/// key and bare conversation id (ignoring the profile), or by `target_id`
/// (the write's id, or the session its alias names) under the same account;
/// among several, the one the write names, then a captured one, then the
/// smallest id. Any other write by provider, profile and conversation id,
/// or by its session id. The `platform` and `platform_conversation_id`
/// columns narrow the records read; the rule itself is applied to the
/// decoded records.
async fn write_target_in(
    conn: &mut AnyConnection,
    scope: &HistoryScope,
    write: &WriteIdentity<'_>,
    target_id: &str,
) -> ChatHistoryResult<Option<StoredSessionRecord>> {
    let keyed = match (write.provider_conversation_id, write.account_key) {
        (Some(conversation), Some(key)) if write.is_chat && is_sync_provider(write.provider) => {
            Some((conversation, key))
        }
        _ => None,
    };
    let (conversation_ids, id): (Vec<String>, &str) = match (keyed, write.provider_conversation_id)
    {
        (Some((conversation, _)), _) => {
            // A Gemini id is stored bare or `c_`-prefixed (spec §4.1);
            // every other provider's as listed, which is its key form.
            let bare = sync_conversation_id(write.provider, conversation);
            let prefixed = format!("c_{bare}");
            (vec![bare, prefixed], target_id)
        }
        (None, Some(conversation)) => (vec![conversation.to_string()], write.session_id),
        (None, None) => (Vec::new(), write.session_id),
    };
    let mut sql = "SELECT record FROM conversations \
         WHERE org_id = $1 AND owner_user_id = $2 AND source = $3 AND record IS NOT NULL \
           AND (id = $4"
        .to_string();
    if !conversation_ids.is_empty() {
        sql.push_str(&format!(
            " OR (platform = $5 AND platform_conversation_id IN ({}))",
            placeholders(6, conversation_ids.len())
        ));
    }
    sql.push_str(") ORDER BY id");
    let mut statement = sqlx::query(&sql)
        .bind(scope.org_id())
        .bind(scope.owner_user_id())
        .bind(LLM_CHAT_HISTORY_SOURCE)
        .bind(id);
    if !conversation_ids.is_empty() {
        statement = statement.bind(write.provider);
        for conversation in &conversation_ids {
            statement = statement.bind(conversation.as_str());
        }
    }
    let rows = statement.fetch_all(&mut *conn).await?;
    let mut records = Vec::with_capacity(rows.len());
    for row in &rows {
        records.push(StoredSessionRecord::from_frame(
            &row.try_get::<Vec<u8>, _>("record")?,
        )?);
    }
    let Some((conversation, key)) = keyed else {
        return Ok(records.into_iter().find(|record| {
            record.session_id == write.session_id
                || (record.provider == write.provider
                    && record.profile_name == write.profile_name
                    && record.provider_conversation_id.as_deref() == write.provider_conversation_id)
        }));
    };
    let bare = sync_conversation_id(write.provider, conversation);
    let mut candidates: Vec<StoredSessionRecord> = records
        .into_iter()
        .filter(|record| {
            record.account_key.as_deref() == Some(key)
                && ((record.provider == write.provider
                    && record.session().session_kind() == SessionKind::Chat
                    && record.provider_conversation_id.as_deref().is_some_and(|stored| {
                        sync_conversation_id(write.provider, stored) == bare
                    }))
                    || record.session_id == target_id)
        })
        .collect();
    // The session the write names first, then a captured one, then the
    // smallest id, as the SQLite stores order them.
    candidates.sort_by(|a, b| {
        (b.session_id == target_id)
            .cmp(&(a.session_id == target_id))
            .then(b.source.is_some().cmp(&a.source.is_some()))
            .then(a.session_id.cmp(&b.session_id))
    });
    Ok(candidates.into_iter().next())
}

/// The id a keyed write resolves its target by: the write's id when a
/// record holds it, else the session its alias names (spec §6.3, §6.4), as
/// the SQLite stores resolve it.
async fn keyed_target_id_in(
    conn: &mut AnyConnection,
    scope: &HistoryScope,
    write: &WriteIdentity<'_>,
) -> ChatHistoryResult<String> {
    if !write_is_keyed(write) || record_exists_in(conn, scope, write.session_id).await? {
        return Ok(write.session_id.to_string());
    }
    Ok(alias_target_in(conn, scope, write.session_id)
        .await?
        .unwrap_or_else(|| write.session_id.to_string()))
}

impl PgContentStore {
    /// A chat write of a single-owner hub, in `mode` (HSS6): resolved to the
    /// stored session as the SQLite stores resolve it, its account row and
    /// label and its sync row kept in the same transaction, signed for the
    /// tenant and the member and holding the member's sync-state lock.
    async fn upsert_with(
        &self,
        req: &UpsertChatSessionRequest,
        mode: &SyncWriteMode<'_>,
    ) -> ChatHistoryResult<SyncReadStored> {
        let (kind, payload_email) = classify_upsert(req)?;
        if kind == SessionKind::Coding {
            // A coding session has no account and no sync row: the tenant's
            // row, as any server writes it.
            return Ok(SyncReadStored::Written {
                session_id: self.upsert_record(req).await?,
            });
        }
        let mut tx = self.signed_state().begin().await?;
        let result = self.upsert_chat_in(&mut tx, req, mode, payload_email).await;
        let stored = result?;
        tx.commit().await?;
        Ok(stored)
    }

    /// The write of [`Self::upsert_with`] on its transaction `conn`; the
    /// steps of the SQLite stores' `upsert_session_in`, over the member's
    /// records.
    async fn upsert_chat_in(
        &self,
        conn: &mut AnyConnection,
        req: &UpsertChatSessionRequest,
        mode: &SyncWriteMode<'_>,
        payload_email: Option<String>,
    ) -> ChatHistoryResult<SyncReadStored> {
        let account_key = req.account.as_ref().map(|account| account.account_key.as_str());
        let write = WriteIdentity {
            session_id: &req.session_id,
            provider: &req.provider,
            profile_name: &req.profile_name,
            provider_conversation_id: req.provider_conversation_id.as_deref(),
            is_chat: true,
            account_key,
        };
        let target_id = keyed_target_id_in(conn, &self.scope, &write).await?;
        let stored = write_target_in(conn, &self.scope, &write, &target_id).await?;
        let payload_hash = self.content_hash_of(&serde_json::to_vec(&req.payload)?);
        let existing = stored.as_ref().map(StoredSessionRecord::existing).transpose()?;
        if let Some(existing) = &existing {
            if let Some(outcome) =
                read_without_write_in(conn, &self.scope, mode, existing, req, &payload_hash).await?
            {
                return Ok(outcome);
            }
        }
        let had_source = existing.as_ref().is_some_and(|existing| existing.has_source);
        let (session_id, origin) = match existing {
            Some(existing) => kept_identity(existing, req),
            None => {
                if record_exists_in(conn, &self.scope, &req.session_id).await? {
                    return Err(ChatHistoryError::InvalidArgument(format!(
                        "session {} is stored for another account; not overwriting it",
                        req.session_id
                    )));
                }
                (req.session_id.clone(), req.origin.clone())
            }
        };
        // A keyed session's label is its account's, from the account row,
        // created when there is none (spec §4.1.3, §6.4).
        let account_label = match &req.account {
            Some(account) => {
                let hint = account.label.as_deref().or(payload_email.as_deref());
                ensure_account_row_in(
                    conn,
                    &self.scope,
                    &req.provider,
                    &account.account_key,
                    hint,
                    Utc::now(),
                )
                .await?
            }
            None => None,
        };
        // The stored session keeps its profile (the SQLite stores' upsert
        // does not update `profile_name`), and its source capture when the
        // request has none.
        let (profile_name, stored_source) = match stored {
            Some(stored) if stored.session_id == session_id => {
                (Some(stored.profile_name), stored.source)
            }
            _ => (None, None),
        };
        let source = req.source.clone().or(stored_source);
        let mut session = session_of_request(
            req,
            SessionKind::Chat,
            session_id.clone(),
            origin,
            account_label,
        )?;
        if let Some(profile_name) = profile_name {
            session.profile_name = profile_name;
        }
        let record = StoredSessionRecord::of(&session, source)?
            .with_content_hash(payload_hash)
            .frame()?;
        write_row(
            conn,
            self.scope.org_id(),
            self.scope.owner_user_id(),
            &conversation_of_session(&session, false),
            Some(record),
            None,
        )
        .await
        .map_err(into_store_error)?;
        if let (true, Some(conversation), Some(key)) = (
            is_sync_provider(&req.provider),
            req.provider_conversation_id.as_deref(),
            account_key,
        ) {
            update_sync_after_write(
                conn,
                &self.scope,
                mode,
                &req.provider,
                conversation,
                &session_id,
                key,
                had_source || req.source.is_some(),
                req.payload.turns.len(),
            )
            .await?;
        }
        Ok(SyncReadStored::Written { session_id })
    }
}

#[async_trait::async_trait]
impl HistoryStore for PgContentStore {
    async fn sources(&self, filter: &HistoryFilter) -> HistoryResult<HistorySources> {
        // Counted from the rows' plaintext columns, without a payload: every
        // source the filter names is listed, empty or not, as SDS3 lists it.
        let mut by_source: BTreeMap<String, SourceTally<String>> = BTreeMap::new();
        for source in &filter.sources {
            by_source.insert(source.clone(), (0, BTreeMap::new(), None));
        }
        let sources: Vec<&str> = filter.sources.iter().map(String::as_str).collect();
        for key in self.row_keys(&sources, filter.partition.as_deref(), None, None).await? {
            let Some(entry) = by_source.get_mut(&key.source) else {
                continue;
            };
            entry.0 += 1;
            if let Some(partition) = key.partition {
                *entry.1.entry(partition).or_default() += 1;
            }
            if entry.2.as_ref().is_none_or(|latest| *latest < key.activity) {
                entry.2 = Some(key.activity);
            }
        }
        Ok(sources_of(by_source))
    }

    async fn conversations(
        &self,
        filter: &HistoryFilter,
        limit: usize,
    ) -> HistoryResult<Vec<Conversation>> {
        self.list(filter, limit).await
    }

    async fn search(
        &self,
        query: &HistoryQuery,
        filter: &HistoryFilter,
        limit: usize,
        content: &dyn ContentFilter,
    ) -> HistoryResult<SearchOutcome> {
        let limit = limit.clamp(1, MAX_SEARCH_LIMIT);
        let sources: Vec<&str> = filter.sources.iter().map(String::as_str).collect();
        let keys = self
            .row_keys(
                &sources,
                filter.partition.as_deref(),
                Some(query),
                Some(self.max_candidates),
            )
            .await?;
        let transcripts = self.load_transcripts(&keys, filter, usize::MAX).await?;
        if transcripts.is_empty() {
            return Ok(SearchOutcome {
                hits: Vec::new(),
                masked: 0,
            });
        }
        // Masked for this reader before anything is ranked or quoted.
        let mut masked = 0usize;
        let filtered: Vec<ConversationTranscript> = transcripts
            .into_iter()
            .map(|transcript| filter_transcript(transcript, content, &mut masked))
            .collect();
        let ranked = rank_with_fts5(query, &filtered, Utc::now()).await?;
        let hits = ranked
            .into_iter()
            .take(limit)
            .map(|(index, score)| {
                let transcript = &filtered[index];
                let (matched_message, snippet) = snippet_of(transcript, &query.needles());
                HistorySearchHit {
                    conversation: transcript.conversation.clone(),
                    matched_message,
                    snippet,
                    score,
                }
            })
            .collect();
        Ok(SearchOutcome { hits, masked })
    }

    async fn transcript(
        &self,
        id: &str,
        filter: &HistoryFilter,
    ) -> HistoryResult<Option<ConversationTranscript>> {
        self.find_transcript(id, filter).await
    }

    async fn sync_cursor(
        &self,
        source: &str,
        partition: Option<&str>,
    ) -> HistoryResult<Option<SyncCursor>> {
        let mut tx = self.member_tx().await?;
        let row = sqlx::query(
            "SELECT position, complete, synced_conversations, updated_at \
             FROM history_sync_cursors \
             WHERE org_id = $1 AND owner_user_id = $2 AND source = $3 AND partition_key = $4",
        )
        .bind(self.scope.org_id())
        .bind(self.scope.owner_user_id())
        .bind(source)
        .bind(partition.unwrap_or_default())
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let complete: i64 = row.try_get("complete")?;
        let synced: i64 = row.try_get("synced_conversations")?;
        Ok(Some(SyncCursor {
            source: source.to_string(),
            partition: partition.map(str::to_string),
            position: row.try_get("position")?,
            complete: complete != 0,
            synced_conversations: u64::try_from(synced).unwrap_or_default(),
            updated_at: row.try_get("updated_at")?,
        }))
    }

    async fn write_sync_page(&self, page: SyncPage) -> HistoryResult<SyncCursor> {
        if validate_sync_page(&page)? {
            // An adapter source's conversations are the member's; their ids
            // are minted under [`ADAPTER_ID_KEY`].
            let mut tx = self.member_tx().await?;
            for transcript in &page.conversations {
                self.upsert_adapter_in(&mut tx, ADAPTER_ID_KEY, transcript).await?;
            }
            tx.commit().await?;
        } else {
            for transcript in &page.conversations {
                ChatSessionStore::upsert_session(
                    self,
                    &request_of(transcript, page.account.as_ref())?,
                )
                .await?;
            }
        }
        let previous =
            HistoryStore::sync_cursor(self, &page.source, page.partition.as_deref()).await?;
        let cursor = SyncCursor {
            synced_conversations: previous.as_ref().map_or(0, |cursor| cursor.synced_conversations)
                + page.conversations.len() as u64,
            source: page.source,
            partition: page.partition,
            position: page.position,
            complete: page.complete,
            updated_at: format_chat_timestamp(Utc::now()),
        };
        self.put_sync_cursor(&cursor).await?;
        Ok(cursor)
    }

    async fn reopen_sync_cursor(&self, source: &str, partition: Option<&str>) -> HistoryResult<()> {
        let mut tx = self.member_tx().await?;
        sqlx::query(
            "UPDATE history_sync_cursors SET complete = 0 \
             WHERE org_id = $1 AND owner_user_id = $2 AND source = $3 AND partition_key = $4",
        )
        .bind(self.scope.org_id())
        .bind(self.scope.owner_user_id())
        .bind(source)
        .bind(partition.unwrap_or_default())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

#[async_trait::async_trait]
impl ChatSessionStore for PgContentStore {
    fn scope(&self) -> &HistoryScope {
        &self.scope
    }

    /// Write a chat as the member's row, or a coding session as the
    /// tenant's. On a single-owner hub a chat is written as the SQLite
    /// stores write it, resolved to the stored session with its account and
    /// sync rows (HSS6, [`Self::upsert_with`]); elsewhere it replaces what
    /// the same id held ([`Self::upsert_record`]).
    async fn upsert_session(&self, req: &UpsertChatSessionRequest) -> ChatHistoryResult<String> {
        if self.serves_sync_state {
            Ok(self.upsert_with(req, &SyncWriteMode::Generic).await?.session_id())
        } else {
            self.upsert_record(req).await
        }
    }

    async fn get_session(
        &self,
        session_id: &str,
    ) -> ChatHistoryResult<Option<DecryptedChatSession>> {
        Ok(self.record_of(session_id).await?.map(|record| record.session()))
    }

    async fn list_sessions_filtered(
        &self,
        kind_filter: SessionKindFilter,
        origin_filter: ChatOriginFilter,
        provider: Option<&str>,
        profile_name: Option<&str>,
        limit: usize,
    ) -> ChatHistoryResult<Vec<DecryptedChatSession>> {
        let fetch = usize::try_from(listing_fetch_limit(limit)).unwrap_or(usize::MAX);
        let records = self.records(own_sources(kind_filter), fetch).await?;
        Ok(select_listed(
            records.into_iter().map(|owned| owned.record.session()),
            &ListingFilter {
                kind: kind_filter,
                origin: origin_filter,
                provider,
                profile_name,
            },
            limit,
        ))
    }

    async fn search_unified(
        &self,
        query: &ChatSearchQuery,
        kind_filter: SessionKindFilter,
    ) -> ChatHistoryResult<Vec<ChatSearchHit>> {
        let Some(probes) = SearchProbes::of(&query.query) else {
            return Ok(Vec::new());
        };
        // This store has no index of its own: the reader's records are
        // ranked in memory by the SQLite store's rule (SDS-AREQ17,
        // `chat_history::rank_by_index_rule_in_memory`), so both order alike.
        let mut candidates: Vec<DecryptedChatSession> = self
            .records(own_sources(kind_filter), self.max_scan)
            .await?
            .into_iter()
            .map(|owned| owned.record.session())
            .collect();
        candidates.sort_by(|a, b| a.session_id.cmp(&b.session_id));
        probes.rank_by_index_rule(candidates, query, kind_filter).await
    }

    async fn has_session_source(&self, session_id: &str) -> ChatHistoryResult<bool> {
        Ok(self.record_of(session_id).await?.is_some_and(|record| record.source.is_some()))
    }

    async fn get_session_source(
        &self,
        session_id: &str,
    ) -> ChatHistoryResult<Option<ChatSourceCapture>> {
        Ok(self.record_of(session_id).await?.and_then(|record| record.source))
    }

    async fn storage_totals(&self) -> ChatHistoryResult<Vec<ChatStorageTotals>> {
        let mut by_provider: BTreeMap<String, ChatStorageTotals> = BTreeMap::new();
        for owned in self.all_sessions().await? {
            let record = owned.record;
            let totals =
                by_provider.entry(record.provider.clone()).or_insert_with(|| ChatStorageTotals {
                    provider: record.provider.clone(),
                    sessions: 0,
                    payload_uncompressed_bytes: 0,
                    payload_compressed_bytes: 0,
                    sessions_with_source: 0,
                    source_uncompressed_bytes: 0,
                    source_compressed_bytes: 0,
                });
            totals.sessions += 1;
            totals.payload_uncompressed_bytes += record.uncompressed_bytes as u64;
            totals.payload_compressed_bytes += record.compressed_bytes as u64;
            if record.source.is_some() {
                totals.sessions_with_source += 1;
            }
            totals.source_uncompressed_bytes += record.source_uncompressed_bytes.unwrap_or(0);
            totals.source_compressed_bytes += record.source_compressed_bytes.unwrap_or(0);
        }
        Ok(by_provider.into_values().collect())
    }

    async fn list_sessions_structured(
        &self,
        filter: &ChatHistoryFilter,
        limit: usize,
    ) -> ChatHistoryResult<Vec<DecryptedChatSession>> {
        let limit = limit.max(1);
        let mut out: Vec<DecryptedChatSession> = self
            .records(&structured_sources(filter), self.max_scan)
            .await?
            .into_iter()
            .map(|owned| owned.record.session())
            .filter(|session| admits_structured(filter, session))
            .collect();
        sort_sessions_newest_first(&mut out);
        out.truncate(limit);
        Ok(out)
    }

    async fn search_sessions_structured(
        &self,
        text: &str,
        filter: &ChatHistoryFilter,
        limit: usize,
    ) -> ChatHistoryResult<Vec<ChatStructuredSearchHit>> {
        let Some(probes) = SearchProbes::of(text) else {
            return Ok(Vec::new());
        };
        let mut sessions: Vec<DecryptedChatSession> = self
            .records(&structured_sources(filter), self.max_scan)
            .await?
            .into_iter()
            .map(|owned| owned.record.session())
            .filter(|session| admits_structured(filter, session))
            .collect();
        sessions.sort_by(|a, b| a.session_id.cmp(&b.session_id));
        let hits =
            crate::chat_history::rank_by_index_rule_in_memory(&sessions, &probes, limit).await?;
        let mut by_id: BTreeMap<String, DecryptedChatSession> = sessions
            .into_iter()
            .map(|session| (session.session_id.clone(), session))
            .collect();
        Ok(hits
            .into_iter()
            .filter_map(|hit| {
                by_id
                    .remove(&hit.session_id)
                    .map(|session| ChatStructuredSearchHit { hit, session })
            })
            .collect())
    }

    /// The facets, computed from the records the reader may see on every
    /// call: the model cache of the SQLite stores keys on a whole table, and
    /// a member's view of the relation is not one.
    async fn facets(&self, _cache: &ChatModelFacetCache) -> ChatHistoryResult<ChatHistoryFacets> {
        let mut providers: BTreeMap<String, u64> = BTreeMap::new();
        let mut accounts: BTreeMap<(String, String), u64> = BTreeMap::new();
        let mut profiles: BTreeMap<(String, String), u64> = BTreeMap::new();
        let mut models: BTreeMap<String, u64> = BTreeMap::new();
        for owned in self.all_sessions().await? {
            let session = owned.record.session();
            *providers.entry(session.provider.clone()).or_default() += 1;
            if let Some(account) = session.account_email().filter(|account| !account.is_empty()) {
                *accounts.entry((account.to_string(), session.provider.clone())).or_default() += 1;
            }
            // Only chat sessions have a browser profile; a coding session's
            // profile is synthetic.
            if session.session_kind() == SessionKind::Chat {
                *profiles
                    .entry((session.profile_name.clone(), session.provider.clone()))
                    .or_default() += 1;
            }
            if let Some(model) = session.summary.model.as_deref().filter(|m| !m.trim().is_empty()) {
                *models.entry(model.to_string()).or_default() += 1;
            }
        }
        Ok(ChatHistoryFacets {
            providers: sorted_facet(providers),
            accounts: sorted_scoped_facet(accounts),
            profiles: sorted_scoped_facet(profiles),
            models: sorted_facet(models),
        })
    }

    async fn chat_session_counts(&self) -> ChatHistoryResult<Vec<ChatSessionCount>> {
        let mut counts: BTreeMap<(String, Option<String>, String), u64> = BTreeMap::new();
        for owned in self.records(own_sources(SessionKindFilter::Chat), self.max_scan).await? {
            let record = owned.record;
            if !is_sync_provider(&record.provider) {
                continue;
            }
            *counts
                .entry((record.provider, record.account_key, record.profile_name))
                .or_default() += 1;
        }
        Ok(counts
            .into_iter()
            .map(
                |((provider, account_key, profile_name), sessions)| ChatSessionCount {
                    provider,
                    account_key,
                    profile_name,
                    sessions,
                },
            )
            .collect())
    }

    async fn coding_session_count(&self) -> ChatHistoryResult<u64> {
        Ok(self.records(own_sources(SessionKindFilter::Coding), self.max_scan).await?.len() as u64)
    }

    /// A conflict of accounts is a backfill's finding; the backfill does not
    /// run against this store, so it holds none.
    async fn conflicting_account_conversations(
        &self,
    ) -> ChatHistoryResult<Vec<ConflictingConversation>> {
        Ok(Vec::new())
    }

    /// The index is on disk and always current: nothing is saved.
    async fn save_fts_snapshot(&self, _snapshot_id: &str) -> ChatHistoryResult<usize> {
        Ok(self.all_sessions().await?.len())
    }

    async fn search_index_summary(
        &self,
        _snapshot_id: &str,
    ) -> ChatHistoryResult<Option<SearchIndexSummary>> {
        let sessions = self.all_sessions().await?;
        let covered_up_to = sessions
            .iter()
            .map(|owned| owned.record.updated_at.clone())
            .max()
            .unwrap_or_default();
        Ok(Some(SearchIndexSummary {
            documents: sessions.len(),
            covered_up_to,
        }))
    }

    fn open_report(&self) -> &OpenMaintenanceReport {
        &self.open_report
    }

    fn sync_state(&self) -> ChatHistoryResult<ChatSyncState<'_>> {
        self.served("the backfill's sync state")?;
        Ok(ChatSyncState::signed(&self.db, &self.scope))
    }

    /// One listing page, as the SQLite stores commit it (`apply_page_in`),
    /// in one transaction of the member's: the envelopes are kept as
    /// unsealed frames (nothing is sealed on PostgreSQL), and a relabel
    /// rewrites the account's records ([`MemberRecords`]).
    async fn apply_envelope_page(
        &self,
        page: &EnvelopePage<'_>,
    ) -> ChatHistoryResult<PageComparison> {
        self.served("a backfill listing page")?;
        let framed =
            page.items.iter().map(frame_envelope).collect::<ChatHistoryResult<Vec<_>>>()?;
        let records = MemberRecords { scope: &self.scope };
        let mut tx = self.signed_state().begin().await?;
        let comparison = apply_page_in(
            &mut tx,
            &mut RecordConn::Content(&records),
            &self.scope,
            page,
            &framed,
        )
        .await?;
        tx.commit().await?;
        Ok(comparison)
    }

    async fn store_sync_read(
        &self,
        req: &UpsertChatSessionRequest,
        read: &SyncReadWrite,
    ) -> ChatHistoryResult<SyncReadStored> {
        self.served("a backfill read")?;
        self.upsert_with(req, &SyncWriteMode::Read(read)).await
    }

    /// The member's human chat sessions export selects under `filter`, in id
    /// order, by the rule of the SQLite stores
    /// (`crate::chat_history::bundle::bundle_selects`).
    async fn bundle_session_ids(
        &self,
        filter: &BundleExportFilter,
    ) -> Result<Vec<String>, BundleError> {
        self.served("bundle export").map_err(BundleError::Store)?;
        let mut tx = self.member_tx().await?;
        let rows = sqlx::query(
            "SELECT record FROM conversations \
             WHERE org_id = $1 AND owner_user_id = $2 AND source = $3 AND record IS NOT NULL",
        )
        .bind(self.scope.org_id())
        .bind(self.scope.owner_user_id())
        .bind(LLM_CHAT_HISTORY_SOURCE)
        .fetch_all(&mut *tx)
        .await
        .map_err(ChatHistoryError::from)?;
        tx.commit().await.map_err(ChatHistoryError::from)?;
        let mut ids = Vec::new();
        for row in &rows {
            let frame: Vec<u8> = row.try_get("record").map_err(ChatHistoryError::from)?;
            let session = StoredSessionRecord::from_frame(&frame)?.session();
            if matches!(session.origin, ChatOrigin::Human { .. })
                && session.session_kind() == SessionKind::Chat
                && session.provider != "coding"
                && bundle_selects(
                    filter,
                    &session.provider,
                    &session.profile_name,
                    session.account_email(),
                    &session.updated_at,
                )
            {
                ids.push(session.session_id);
            }
        }
        ids.sort();
        Ok(ids)
    }

    /// The stored session an import of `entry` would replace, found as a
    /// write finds it ([`write_target_in`]).
    async fn import_target(&self, entry: &BundleEntry) -> ChatHistoryResult<ImportTarget> {
        self.served("bundle import")?;
        let identity = import_identity(entry);
        let mut tx = self.signed_state().begin().await?;
        let target_id = keyed_target_id_in(&mut tx, &self.scope, &identity).await?;
        let target = match write_target_in(&mut tx, &self.scope, &identity, &target_id).await? {
            Some(record) => ImportTarget::Stored(StoredImportTarget {
                content_hash: record.content_hash()?,
                has_source: record.source.is_some(),
                session_id: record.session_id,
                created_at: record.created_at,
                updated_at: record.updated_at,
            }),
            None if record_exists_in(&mut tx, &self.scope, &entry.session_id).await? => {
                ImportTarget::Collides
            }
            None => ImportTarget::Missing,
        };
        tx.commit().await?;
        Ok(target)
    }

    fn content_hash_of(&self, payload_json: &[u8]) -> Vec<u8> {
        Sha256::digest(payload_json).to_vec()
    }

    async fn upsert_imported_session(
        &self,
        req: &UpsertChatSessionRequest,
    ) -> ChatHistoryResult<String> {
        self.served("bundle import")?;
        Ok(self.upsert_with(req, &SyncWriteMode::Import).await?.session_id())
    }
}

#[cfg(test)]
mod pg_text_tests {
    use super::pg_text;

    #[test]
    fn nul_characters_become_spaces_and_nothing_else_changes() {
        assert_eq!(pg_text("a\0b\0"), "a b ");
        assert!(matches!(
            pg_text("plain"),
            std::borrow::Cow::Borrowed("plain")
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::conversation::ADAPTER_SOURCES;

    #[test]
    fn placeholders_number_from_the_given_start() {
        assert_eq!(placeholders(3, 3), "$3, $4, $5");
        assert_eq!(placeholders(1, 1), "$1");
        assert_eq!(placeholders(5, 0), "");
    }

    /// The listing's sources follow the kind filter; a structured filter
    /// without kinds reads both own sources.
    #[test]
    fn own_sources_follow_the_kind() {
        assert_eq!(
            own_sources(SessionKindFilter::All),
            [LLM_CHAT_HISTORY_SOURCE, SESSION_HISTORY_SOURCE]
        );
        assert_eq!(
            own_sources(SessionKindFilter::Chat),
            [LLM_CHAT_HISTORY_SOURCE]
        );
        assert_eq!(
            own_sources(SessionKindFilter::Coding),
            [SESSION_HISTORY_SOURCE]
        );
        assert_eq!(
            structured_sources(&ChatHistoryFilter::default()),
            [LLM_CHAT_HISTORY_SOURCE, SESSION_HISTORY_SOURCE]
        );
        let coding = ChatHistoryFilter {
            kinds: vec![SessionKind::Coding],
            ..ChatHistoryFilter::default()
        };
        assert_eq!(structured_sources(&coding), [SESSION_HISTORY_SOURCE]);
    }

    /// A removed membership is the member transaction's refusal, `403` at
    /// the routes; a database failure stays one.
    #[test]
    fn a_refused_member_transaction_is_a_scope_refusal() {
        assert!(matches!(
            tx_error(crate::Error::MembershipInactive),
            ChatHistoryError::ScopeRefused(_)
        ));
        assert!(matches!(
            tx_error(crate::Error::Database(sqlx::Error::PoolTimedOut)),
            ChatHistoryError::Database(_)
        ));
    }

    /// Adapter sources are never chat-session records: the seam's listing
    /// reads only Agent Harbor's own sources.
    #[test]
    fn own_sources_are_not_adapter_sources() {
        for source in own_sources(SessionKindFilter::All) {
            assert!(!ADAPTER_SOURCES.contains(source));
        }
    }
}
