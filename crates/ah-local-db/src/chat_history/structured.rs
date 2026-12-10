// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Structured history filters and value facets for the encrypted session store.
//!
//! This is the storage half of "Filter language and advanced search in the
//! history sidebar" in `specs/Encrypted-Chat-History-Database.md` (§7.1
//! documents the REST surface built on it):
//!
//! - [`ChatHistoryFilter`] carries the structured filters of
//!   `GET /api/v1/chat-history/sessions`. Every filter on a plaintext routing
//!   column (`session_kind`, `provider`, `account_email`, `profile_name`,
//!   `origin_kind`, `updated_at`) becomes a SQL predicate, so rows it
//!   excludes are never decrypted. `model` and `has` live inside the sealed
//!   blobs and are evaluated after decryption, on the surviving rows only.
//! - [`ChatSessionRowDecryptor`] is the seam through which those rows are
//!   decrypted. The store implements it; tests wrap it to count decryptions.
//! - [`EncryptedChatHistoryStore::facets`] returns the distinct providers,
//!   accounts, profiles and models with counts and nothing else. Models need
//!   decryption, so they are kept in a [`ChatModelFacetCache`] that any
//!   session write invalidates.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::Row;
use sqlx::any::AnyRow;

use super::{
    ChatHistoryResult, ChatSearchHit, ChatSessionSummary, DecryptedChatSession,
    EncryptedChatHistoryStore, SessionAadColumns, SessionKind, format_chat_timestamp, hmac_sha256,
    open_session_blob, rank_decrypted_candidates, sort_sessions_newest_first,
};

/// Columns read for a full session decryption (see `decrypt_session_row`).
const SESSION_ROW_COLUMNS: &str = "session_id, session_kind, provider, profile_name, \
     account_email, task_id, provider_conversation_id, origin_kind, surface, in_agent_shell, \
     incognito, ahr_session_id, ahr_path, turn_count, uncompressed_bytes, compressed_bytes, \
     aead_alg, schema_version, created_at, updated_at, account_key, encrypted_summary_blob, \
     encrypted_payload_blob";

/// Session ids bound per `IN (...)` probe when reading a search's
/// candidates. Stays far below SQLite's host-parameter limit (999 on builds
/// older than 3.32) once the filter's own parameters are added.
pub(crate) const CANDIDATE_CHUNK: usize = 400;

/// Rows fetched per page when a post-decryption filter may discard some of
/// them, so a selective `model` filter does not decrypt the whole table at
/// once before the limit is reached.
const MIN_POST_FILTER_PAGE: usize = 200;

/// Line prefix that marks an uploaded file inside a stored turn (§3.4,
/// written by `electron-app/src/main/browser-automation/chat-history/markdown.ts`).
const ATTACHMENT_LINE_PREFIX: &str = "*Attachment: ";

/// The `origin_kind` routing column, as a filter value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatOriginKind {
    /// `origin_kind = 'human'`: human chats, backfilled threads and coding sessions.
    Human,
    /// `origin_kind = 'agent_ask'`: an agent's `ah ask` consultation.
    AgentAsk,
}

impl ChatOriginKind {
    /// The stored column value.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Human => "human",
            Self::AgentAsk => "agent_ask",
        }
    }
}

/// A feature a session must contain, for the `has` filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatHistoryHasFeature {
    /// Some turn carries at least one entry in `citations`.
    Citations,
    /// Some turn has an `*Attachment: …*` line (an uploaded file, §3.4), or
    /// cites a source of kind `file`.
    Attachments,
}

impl ChatHistoryHasFeature {
    /// Whether the decrypted `session` contains this feature.
    pub fn is_present_in(self, session: &DecryptedChatSession) -> bool {
        let turns = &session.payload.turns;
        match self {
            Self::Citations => turns.iter().any(|turn| !turn.citations.is_empty()),
            Self::Attachments => turns.iter().any(|turn| {
                turn.content
                    .lines()
                    .any(|line| line.trim_start().starts_with(ATTACHMENT_LINE_PREFIX))
                    || turn.citations.iter().any(|c| c.kind.as_deref() == Some("file"))
            }),
        }
    }
}

/// Structured filters for listing and searching the session store.
///
/// Within one field the values are alternatives (OR); different fields
/// combine with AND. An empty field does not filter. Matching rules:
///
/// - `providers` / `not_providers`, `accounts` and `profiles` compare the
///   full stored value, ASCII case-insensitively.
/// - `model_prefixes` match the start of the model in the decrypted summary,
///   ASCII case-insensitively; a session without a model never matches.
/// - `updated_after` is inclusive and `updated_before` exclusive.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChatHistoryFilter {
    pub kinds: Vec<SessionKind>,
    pub providers: Vec<String>,
    pub not_providers: Vec<String>,
    pub accounts: Vec<String>,
    pub profiles: Vec<String>,
    pub origins: Vec<ChatOriginKind>,
    pub model_prefixes: Vec<String>,
    pub updated_after: Option<DateTime<Utc>>,
    pub updated_before: Option<DateTime<Utc>>,
    pub has: Vec<ChatHistoryHasFeature>,
}

/// A `WHERE` fragment and its positional bind values.
struct SqlPredicates {
    clauses: Vec<String>,
    binds: Vec<String>,
}

impl SqlPredicates {
    fn push_in(&mut self, expr: &str, negated: bool, values: impl IntoIterator<Item = String>) {
        let values: Vec<String> = values.into_iter().collect();
        if values.is_empty() {
            return;
        }
        let placeholders = vec!["?"; values.len()].join(", ");
        let op = if negated { "NOT IN" } else { "IN" };
        self.clauses.push(format!("{expr} {op} ({placeholders})"));
        self.binds.extend(values);
    }

    /// The clauses joined with `AND`, prefixed by `AND` so they can follow
    /// an existing condition; empty when there is nothing to filter.
    fn and_suffix(&self) -> String {
        self.clauses.iter().map(|c| format!(" AND {c}")).collect()
    }
}

fn ascii_lower(values: &[String]) -> impl Iterator<Item = String> + '_ {
    values.iter().map(|v| v.to_ascii_lowercase())
}

impl ChatHistoryFilter {
    /// Whether any filter must be evaluated on decrypted content.
    pub fn needs_decrypted_content(&self) -> bool {
        !self.model_prefixes.is_empty() || !self.has.is_empty()
    }

    /// Predicates over the plaintext routing columns.
    fn sql_predicates(&self) -> SqlPredicates {
        let mut sql = SqlPredicates {
            clauses: Vec::new(),
            binds: Vec::new(),
        };
        sql.push_in(
            "session_kind",
            false,
            self.kinds.iter().map(|k| k.as_str().to_string()),
        );
        sql.push_in("LOWER(provider)", false, ascii_lower(&self.providers));
        sql.push_in("LOWER(provider)", true, ascii_lower(&self.not_providers));
        // `account_email` is nullable; `NULL IN (...)` is not true, so a
        // session without an account never matches an account filter.
        sql.push_in("LOWER(account_email)", false, ascii_lower(&self.accounts));
        sql.push_in("LOWER(profile_name)", false, ascii_lower(&self.profiles));
        sql.push_in(
            "origin_kind",
            false,
            self.origins.iter().map(|o| o.as_str().to_string()),
        );
        // `updated_at` is stored in the fixed-width canonical UTC form, so a
        // text comparison against the same form is chronological.
        if let Some(after) = self.updated_after {
            sql.clauses.push("updated_at >= ?".to_string());
            sql.binds.push(format_chat_timestamp(after));
        }
        if let Some(before) = self.updated_before {
            sql.clauses.push("updated_at < ?".to_string());
            sql.binds.push(format_chat_timestamp(before));
        }
        sql
    }

    /// Whether a decrypted session passes the filters that need content
    /// (`model`, `has`). The routing-column filters are not re-checked: the
    /// SQL query already applied them.
    pub fn matches_decrypted(&self, session: &DecryptedChatSession) -> bool {
        if !self.model_prefixes.is_empty() {
            let Some(model) = session.summary.model.as_deref() else {
                return false;
            };
            let model = model.to_ascii_lowercase();
            if !self.model_prefixes.iter().any(|p| model.starts_with(&p.to_ascii_lowercase())) {
                return false;
            }
        }
        if !self.has.is_empty() && !self.has.iter().any(|feature| feature.is_present_in(session)) {
            return false;
        }
        true
    }
}

/// An encrypted `chat_sessions` row, handed to a [`ChatSessionRowDecryptor`].
pub struct EncryptedSessionRow<'r> {
    row: &'r AnyRow,
}

impl EncryptedSessionRow<'_> {
    /// The row's plaintext `session_id`.
    pub fn session_id(&self) -> ChatHistoryResult<String> {
        Ok(self.row.try_get("session_id")?)
    }
}

/// Decrypts session rows for the structured list and search.
///
/// [`EncryptedChatHistoryStore`] is the implementation used in production;
/// the trait exists so a test can observe exactly which rows are decrypted.
pub trait ChatSessionRowDecryptor: Sync {
    fn decrypt_row(&self, row: EncryptedSessionRow<'_>) -> ChatHistoryResult<DecryptedChatSession>;
}

impl ChatSessionRowDecryptor for EncryptedChatHistoryStore {
    fn decrypt_row(&self, row: EncryptedSessionRow<'_>) -> ChatHistoryResult<DecryptedChatSession> {
        self.decrypt_session_row(row.row)
    }
}

/// A search hit together with the session it was ranked from, so callers
/// need not decrypt the session a second time.
#[derive(Debug, Clone)]
pub struct ChatStructuredSearchHit {
    pub hit: ChatSearchHit,
    pub session: DecryptedChatSession,
}

/// One facet value and the number of sessions that have it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatHistoryFacetValue {
    pub value: String,
    pub count: u64,
}

/// A facet value scoped to the provider it was seen with (an account or a
/// browser profile belongs to one provider).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatHistoryScopedFacetValue {
    pub value: String,
    pub provider: String,
    pub count: u64,
}

/// Values that completion offers for the filter keys. Carries no titles,
/// snippets or turn content. Every list is ordered by descending count,
/// then by value.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatHistoryFacets {
    pub providers: Vec<ChatHistoryFacetValue>,
    pub accounts: Vec<ChatHistoryScopedFacetValue>,
    pub profiles: Vec<ChatHistoryScopedFacetValue>,
    pub models: Vec<ChatHistoryFacetValue>,
}

/// Identifies one state of one store for [`ChatModelFacetCache`].
///
/// The fingerprint covers every stored column the model facet is derived
/// from, for every row, so equal keys mean equal model facets no matter which
/// process wrote the store or how close together the writes were:
///
/// - `session_id`, so inserts and deletes change it;
/// - `content_hash`, the HMAC of the payload plaintext. The summary's `model`
///   is copied from the payload (`upsert_session`), and every write of the
///   summary blob rewrites `content_hash` with it;
/// - `provider`, `origin_kind` and `schema_version`, the summary's AAD
///   inputs, which decide whether the summary decrypts at all.
///
/// A timestamp or row-count fingerprint would be cheaper but is not exact:
/// two writes within one millisecond of `last_synced_at`, or an update that
/// leaves the count unchanged, would look like no write.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ModelFacetCacheKey {
    /// Distinguishes databases sharing a process (derived from the store's
    /// keys, which are unique per database salt).
    store_identity: [u8; 16],
    /// SHA-256 over the columns listed above, in `session_id` order.
    content_fingerprint: [u8; 32],
}

struct CachedModelFacets {
    key: ModelFacetCacheKey,
    models: Vec<ChatHistoryFacetValue>,
}

/// In-memory cache of the model facet, which needs every summary decrypted.
///
/// The daemon keeps one instance for its lifetime. An entry is reused only
/// while the store's model-relevant content is unchanged since it was
/// computed (see `ModelFacetCacheKey`): any session write, from any process,
/// invalidates it. Checking the key reads two narrow columns per row, which
/// is far cheaper than decrypting every summary.
#[derive(Default)]
pub struct ChatModelFacetCache {
    entry: Mutex<Option<CachedModelFacets>>,
    computations: AtomicU64,
}

impl ChatModelFacetCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// How many times the model facet has been computed from the store
    /// (cache misses), for diagnostics and tests.
    pub fn computations(&self) -> u64 {
        self.computations.load(Ordering::SeqCst)
    }

    fn lookup(&self, key: &ModelFacetCacheKey) -> Option<Vec<ChatHistoryFacetValue>> {
        let guard = self.entry.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .as_ref()
            .filter(|cached| &cached.key == key)
            .map(|cached| cached.models.clone())
    }

    fn store(&self, key: ModelFacetCacheKey, models: Vec<ChatHistoryFacetValue>) {
        self.computations.fetch_add(1, Ordering::SeqCst);
        let mut guard = self.entry.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Some(CachedModelFacets { key, models });
    }
}

fn sorted_facets(counts: BTreeMap<String, u64>) -> Vec<ChatHistoryFacetValue> {
    let mut out: Vec<ChatHistoryFacetValue> = counts
        .into_iter()
        .map(|(value, count)| ChatHistoryFacetValue { value, count })
        .collect();
    out.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.value.cmp(&b.value)));
    out
}

/// A table of chat-session records the structured reads run over: its
/// pool, the columns a full decode selects, and how a selected row is
/// decoded. Both chat-session stores provide one (SDS3 cutover step 2,
/// `crate::history::sessions`), so the SQL predicates, paging, ranking and
/// facet counts are one code for both.
pub(crate) struct RecordTable<'a> {
    pub(crate) pool: &'a sqlx::AnyPool,
    pub(crate) select: &'a str,
    pub(crate) decode: &'a (dyn Fn(&AnyRow) -> ChatHistoryResult<DecryptedChatSession> + Sync),
}

/// The structured listing over `table` (see
/// [`EncryptedChatHistoryStore::list_sessions_structured_with`]).
pub(crate) async fn list_structured_in(
    table: &RecordTable<'_>,
    filter: &ChatHistoryFilter,
    limit: usize,
) -> ChatHistoryResult<Vec<DecryptedChatSession>> {
    let limit = limit.max(1);
    let predicates = filter.sql_predicates();
    let page_size = if filter.needs_decrypted_content() {
        limit.saturating_mul(4).max(MIN_POST_FILTER_PAGE)
    } else {
        limit
    };
    let sql = format!(
        "SELECT {} FROM chat_sessions WHERE 1 = 1{} \
         ORDER BY updated_at DESC, session_id ASC LIMIT ? OFFSET ?",
        table.select,
        predicates.and_suffix()
    );

    let mut out = Vec::new();
    let mut offset = 0usize;
    loop {
        let mut query = sqlx::query(&sql);
        for bind in &predicates.binds {
            query = query.bind(bind);
        }
        let rows = query.bind(page_size as i64).bind(offset as i64).fetch_all(table.pool).await?;
        for row in &rows {
            let Ok(session) = (table.decode)(row) else {
                continue;
            };
            if filter.matches_decrypted(&session) {
                out.push(session);
                if out.len() >= limit {
                    break;
                }
            }
        }
        if out.len() >= limit || rows.len() < page_size {
            break;
        }
        offset += rows.len();
    }
    sort_sessions_newest_first(&mut out);
    Ok(out)
}

/// The structured search over `table`, given the candidate ids the store's
/// token index found for `probes` (see
/// [`EncryptedChatHistoryStore::search_sessions_structured_with`]).
pub(crate) async fn search_structured_in(
    table: &RecordTable<'_>,
    probes: &super::SearchProbes,
    candidate_ids: BTreeSet<String>,
    filter: &ChatHistoryFilter,
    limit: usize,
) -> ChatHistoryResult<Vec<ChatStructuredSearchHit>> {
    if candidate_ids.is_empty() {
        return Ok(Vec::new());
    }
    let predicates = filter.sql_predicates();
    let candidate_ids: Vec<String> = candidate_ids.into_iter().collect();
    let mut sessions = Vec::new();
    for chunk in candidate_ids.chunks(CANDIDATE_CHUNK) {
        let placeholders = vec!["?"; chunk.len()].join(", ");
        let sql = format!(
            "SELECT {} FROM chat_sessions WHERE session_id IN ({placeholders}){} \
             ORDER BY session_id",
            table.select,
            predicates.and_suffix()
        );
        let mut query = sqlx::query(&sql);
        for id in chunk {
            query = query.bind(id);
        }
        for bind in &predicates.binds {
            query = query.bind(bind);
        }
        for row in &query.fetch_all(table.pool).await? {
            let Ok(session) = (table.decode)(row) else {
                continue;
            };
            if filter.matches_decrypted(&session) {
                sessions.push(session);
            }
        }
    }
    if sessions.is_empty() {
        return Ok(Vec::new());
    }

    let hits = rank_decrypted_candidates(
        &sessions,
        &probes.query_words,
        &probes.query_lower,
        limit.max(1),
    );
    let mut by_id: BTreeMap<String, DecryptedChatSession> =
        sessions.into_iter().map(|s| (s.session_id.clone(), s)).collect();
    Ok(hits
        .into_iter()
        .filter_map(|hit| {
            by_id
                .remove(&hit.session_id)
                .map(|session| ChatStructuredSearchHit { hit, session })
        })
        .collect())
}

/// The structured search over `table` of the records the segment index
/// found and scored, in the ranking's order (`ranked`, from
/// `Fts5HistoryStore::index_scores`; `specs/Encrypted-Chat-History-Database.md`
/// § "One ranking for chat-history and coding-session search"). The filters
/// on the plaintext columns apply first, in SQL; then the records are read
/// in rank order, and only until `limit` pass the filters that need content
/// (`model`, `has`), so no other record is decompressed. A row that does not
/// decode is skipped, as [`search_structured_in`] skips it.
pub(crate) async fn search_structured_ranked_in(
    table: &RecordTable<'_>,
    probes: &super::SearchProbes,
    ranked: Vec<super::IndexRanked>,
    filter: &ChatHistoryFilter,
    limit: usize,
) -> ChatHistoryResult<Vec<ChatStructuredSearchHit>> {
    if ranked.is_empty() {
        return Ok(Vec::new());
    }
    let predicates = filter.sql_predicates();
    let mut admitted: BTreeSet<String> = BTreeSet::new();
    for chunk in ranked.chunks(CANDIDATE_CHUNK) {
        let placeholders = vec!["?"; chunk.len()].join(", ");
        let sql = format!(
            "SELECT session_id FROM chat_sessions WHERE session_id IN ({placeholders}){}",
            predicates.and_suffix()
        );
        let mut query = sqlx::query(&sql);
        for record in chunk {
            query = query.bind(record.session_id.as_str());
        }
        for bind in &predicates.binds {
            query = query.bind(bind);
        }
        for row in &query.fetch_all(table.pool).await? {
            admitted.insert(row.try_get("session_id")?);
        }
    }
    let row_sql = format!(
        "SELECT {} FROM chat_sessions WHERE session_id = ?",
        table.select
    );
    let mut out = Vec::new();
    for record in ranked {
        if out.len() >= limit.max(1) {
            break;
        }
        if !admitted.contains(&record.session_id) {
            continue;
        }
        let Some(row) = sqlx::query(&row_sql)
            .bind(record.session_id.as_str())
            .fetch_optional(table.pool)
            .await?
        else {
            continue;
        };
        let Ok(session) = (table.decode)(&row) else {
            continue;
        };
        if filter.matches_decrypted(&session) {
            let hit = super::index_search_hit(&session, probes, record.score);
            out.push(ChatStructuredSearchHit { hit, session });
        }
    }
    Ok(out)
}

/// The facets over a record table's pool (see
/// [`EncryptedChatHistoryStore::facets`]): `store_identity` tells two
/// databases apart in `cache`, `summary_select` selects what
/// `decode_summary` needs to open a row's summary.
pub(crate) async fn facets_in(
    pool: &sqlx::AnyPool,
    cache: &ChatModelFacetCache,
    store_identity: [u8; 16],
    summary_select: &str,
    decode_summary: &(dyn Fn(&AnyRow) -> ChatHistoryResult<ChatSessionSummary> + Sync),
) -> ChatHistoryResult<ChatHistoryFacets> {
    let providers =
        sqlx::query("SELECT provider AS value, COUNT(*) AS n FROM chat_sessions GROUP BY provider")
            .fetch_all(pool)
            .await?
            .iter()
            .map(|row| {
                Ok((
                    row.try_get::<String, _>("value")?,
                    row.try_get::<i64, _>("n")? as u64,
                ))
            })
            .collect::<ChatHistoryResult<BTreeMap<String, u64>>>()?;

    let accounts = scoped_facet(
        pool,
        "SELECT account_email AS value, provider, COUNT(*) AS n FROM chat_sessions \
         WHERE account_email IS NOT NULL AND account_email <> '' \
         GROUP BY account_email, provider",
    )
    .await?;
    // Only chat sessions have a browser profile: coding sessions carry
    // the synthetic `profile_name = 'coding'` (`index_coding_session`),
    // which completion must not offer as a profile.
    let profiles = scoped_facet(
        pool,
        "SELECT profile_name AS value, provider, COUNT(*) AS n FROM chat_sessions \
         WHERE session_kind = 'chat' GROUP BY profile_name, provider",
    )
    .await?;

    let key = model_facet_cache_key(pool, store_identity).await?;
    let models = match cache.lookup(&key) {
        Some(models) => models,
        None => {
            let rows = sqlx::query(&format!("SELECT {summary_select} FROM chat_sessions"))
                .fetch_all(pool)
                .await?;
            let mut counts: BTreeMap<String, u64> = BTreeMap::new();
            for row in &rows {
                let Ok(summary) = decode_summary(row) else {
                    continue;
                };
                if let Some(model) = summary.model.filter(|m| !m.trim().is_empty()) {
                    *counts.entry(model).or_default() += 1;
                }
            }
            let models = sorted_facets(counts);
            cache.store(key, models.clone());
            models
        }
    };

    Ok(ChatHistoryFacets {
        providers: sorted_facets(providers),
        accounts,
        profiles,
        models,
    })
}

async fn scoped_facet(
    pool: &sqlx::AnyPool,
    sql: &str,
) -> ChatHistoryResult<Vec<ChatHistoryScopedFacetValue>> {
    let mut out = sqlx::query(sql)
        .fetch_all(pool)
        .await?
        .iter()
        .map(|row| {
            Ok(ChatHistoryScopedFacetValue {
                value: row.try_get("value")?,
                provider: row.try_get("provider")?,
                count: row.try_get::<i64, _>("n")? as u64,
            })
        })
        .collect::<ChatHistoryResult<Vec<_>>>()?;
    out.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then_with(|| a.value.cmp(&b.value))
            .then_with(|| a.provider.cmp(&b.provider))
    });
    Ok(out)
}

async fn model_facet_cache_key(
    pool: &sqlx::AnyPool,
    store_identity: [u8; 16],
) -> ChatHistoryResult<ModelFacetCacheKey> {
    // Every column the summary's AAD binds (§ 7.1): a change to any of them
    // decides whether the summary still opens, so it changes the key.
    let rows = sqlx::query(
        "SELECT session_id, content_hash, provider, origin_kind, session_kind, schema_version \
         FROM chat_sessions ORDER BY session_id",
    )
    .fetch_all(pool)
    .await?;
    let mut hasher = Sha256::new();
    hasher.update(b"AH/chat-history/model-facet-fingerprint/v1");
    for row in &rows {
        // Length-prefix the variable-width fields so adjacent values
        // cannot run into each other.
        for field in ["session_id", "provider", "origin_kind", "session_kind"] {
            let value: String = row.try_get(field)?;
            hasher.update((value.len() as u64).to_le_bytes());
            hasher.update(value.as_bytes());
        }
        let content_hash: Vec<u8> = row.try_get("content_hash")?;
        hasher.update((content_hash.len() as u64).to_le_bytes());
        hasher.update(&content_hash);
        hasher.update(row.try_get::<i64, _>("schema_version")?.to_le_bytes());
    }
    Ok(ModelFacetCacheKey {
        store_identity,
        content_fingerprint: hasher.finalize().into(),
    })
}

impl EncryptedChatHistoryStore {
    /// List the most recently updated sessions matching `filter`, newest
    /// first, decrypting with the store itself.
    pub async fn list_sessions_structured(
        &self,
        filter: &ChatHistoryFilter,
        limit: usize,
    ) -> ChatHistoryResult<Vec<DecryptedChatSession>> {
        self.list_sessions_structured_with(filter, limit, self).await
    }

    /// The record table of this store, decrypting through `decryptor`.
    fn record_table<'a>(
        &'a self,
        decode: &'a (dyn Fn(&AnyRow) -> ChatHistoryResult<DecryptedChatSession> + Sync),
    ) -> RecordTable<'a> {
        RecordTable {
            pool: &self.pool,
            select: SESSION_ROW_COLUMNS,
            decode,
        }
    }

    /// [`Self::list_sessions_structured`] with an explicit decryptor.
    ///
    /// The routing-column filters run in SQL; only rows they keep reach
    /// `decryptor`. When `filter` also has content filters, rows are fetched
    /// in pages until `limit` sessions pass or the table is exhausted.
    /// Rows that fail to decrypt are skipped, as in `list_sessions`.
    pub async fn list_sessions_structured_with(
        &self,
        filter: &ChatHistoryFilter,
        limit: usize,
        decryptor: &dyn ChatSessionRowDecryptor,
    ) -> ChatHistoryResult<Vec<DecryptedChatSession>> {
        let decode = |row: &AnyRow| decryptor.decrypt_row(EncryptedSessionRow { row });
        list_structured_in(&self.record_table(&decode), filter, limit).await
    }

    /// Full-text search restricted by `filter`, decrypting with the store.
    pub async fn search_sessions_structured(
        &self,
        text: &str,
        filter: &ChatHistoryFilter,
        limit: usize,
    ) -> ChatHistoryResult<Vec<ChatStructuredSearchHit>> {
        self.search_sessions_structured_with(text, filter, limit, self).await
    }

    /// [`Self::search_sessions_structured`] with an explicit decryptor.
    ///
    /// The candidates are the most recently updated sessions
    /// ([`EncryptedChatHistoryStore::search_unified`]'s rule: this store keeps
    /// no search index, SDS30); the routing-column filters are applied to
    /// them in SQL; only the survivors are decrypted, checked against the
    /// content filters, verified and ranked by BM25 (§4).
    pub async fn search_sessions_structured_with(
        &self,
        text: &str,
        filter: &ChatHistoryFilter,
        limit: usize,
        decryptor: &dyn ChatSessionRowDecryptor,
    ) -> ChatHistoryResult<Vec<ChatStructuredSearchHit>> {
        let Some(probes) = super::SearchProbes::of(text) else {
            return Ok(Vec::new());
        };
        if !probes.has_terms() {
            return Ok(Vec::new());
        }
        let candidate_ids: BTreeSet<String> =
            self.newest_session_ids().await?.into_iter().collect();
        let decode = |row: &AnyRow| decryptor.decrypt_row(EncryptedSessionRow { row });
        search_structured_in(
            &self.record_table(&decode),
            &probes,
            candidate_ids,
            filter,
            limit,
        )
        .await
    }

    /// Distinct providers, accounts, profiles and models with session counts.
    ///
    /// Providers, accounts and profiles are `GROUP BY` queries over the
    /// routing columns; accounts skip rows without one, and profiles count
    /// chat sessions only. Models need every summary decrypted (only the
    /// summary blob, never the payload), so they come from `cache` while the
    /// store is unchanged.
    pub async fn facets(
        &self,
        cache: &ChatModelFacetCache,
    ) -> ChatHistoryResult<ChatHistoryFacets> {
        let identity = hmac_sha256(
            self.keys.blind_index_key().as_bytes(),
            b"AH/chat-history/model-facet-cache/v1",
        );
        let mut store_identity = [0u8; 16];
        store_identity.copy_from_slice(&identity[..16]);
        let decode = |row: &AnyRow| self.decrypt_summary_only(row);
        facets_in(
            &self.pool,
            cache,
            store_identity,
            "session_id, session_kind, provider, origin_kind, schema_version, \
             encrypted_summary_blob",
            &decode,
        )
        .await
    }

    fn decrypt_summary_only(&self, row: &AnyRow) -> ChatHistoryResult<ChatSessionSummary> {
        let session_id: String = row.try_get("session_id")?;
        // Strict, unlike `SessionColumns::from_row`: the AAD binds it.
        let session_kind: String = row.try_get("session_kind")?;
        let provider: String = row.try_get("provider")?;
        let origin_kind: String = row.try_get("origin_kind")?;
        let schema_version: i64 = row.try_get("schema_version")?;
        let blob: Vec<u8> = row.try_get("encrypted_summary_blob")?;
        let dek = self.keys.conversation_dek(&session_id);
        let columns = SessionAadColumns {
            session_id: &session_id,
            origin_kind: &origin_kind,
            session_kind: &session_kind,
            provider: &provider,
            schema_version: schema_version as u32,
        };
        let bytes = open_session_blob(&dek, &blob, "summary", &columns)?;
        Ok(serde_json::from_slice(&bytes)?)
    }
}
