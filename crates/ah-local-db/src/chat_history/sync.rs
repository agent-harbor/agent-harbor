// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-conversation sync state of the chat history backfill (HBR6).
//!
//! The design is [`specs/Chat-History-Sync-State.md`](../../../../specs/Chat-History-Sync-State.md).
//! A remote conversation is one row of `chat_sync_conversations`, keyed by
//! `(provider, account_key, provider_conversation_id)`: its **envelope**
//! (what the provider's listing says about it) and its **body state** (what
//! the store holds of its messages). The browser profile is an attribute,
//! kept in `chat_sync_listings`. A listing's own progress (its watermark and
//! completeness) is kept per `(provider, account, account context)` in
//! `chat_sync_accounts`, and the throttle window per `(provider, account)` in
//! `chat_sync_account_throttle`.
//!
//! The tables are created by [`EncryptedChatHistoryStore::ensure_schema`] on
//! every open (spec §6.1), followed by two idempotent, key-free data steps in
//! one `BEGIN IMMEDIATE` transaction: the duplicate-session merge (§6.3) and
//! the seeding of sync rows from existing sessions (§6.2). Every later state
//! change is committed in the transaction that makes it: one listing page
//! ([`EncryptedChatHistoryStore::apply_envelope_page`]), one read
//! ([`EncryptedChatHistoryStore::store_sync_read`] together with its session
//! write, invariant 4), one failure.
//!
//! Nothing here parses a `session_id`: rows are grouped by plaintext routing
//! columns only.
//!
//! Every row of these tables belongs to one member of one tenant (FSA12,
//! [`HistoryScope`]): every statement over them names the store's tenant and
//! member (`org_id = ? AND owner_user_id = ?`), and every insert writes them.
//! The SQLite keys are the ones HBR6 and HBR8 gave the tables (changing a key
//! is not backward compatible), so the `ON CONFLICT` targets name them; a
//! SQLite database holds tenant zero's one member only, which
//! [`EncryptedChatHistoryStore::for_scope`] enforces.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use sqlx::AnyConnection;
use sqlx::pool::PoolConnection;
use sqlx::{Any, AnyPool, Row};

use super::{
    BindHistoryScope as _, ChatAeadCipher, ChatHistoryResult, EncryptedChatHistoryStore,
    HistoryScope, compress_and_encrypt_bytes, decrypt_and_decompress_bytes, format_chat_timestamp,
    parse_chat_timestamp,
};

/// The providers the backfill reads, and so the providers whose chat sessions
/// carry sync state (spec §4.4 invariant 1).
pub const SYNC_PROVIDERS: [&str; 4] = ["chatgpt", "claude", "gemini", "grok"];

/// `provider IN (…)` for [`SYNC_PROVIDERS`], as SQL.
pub(crate) const SYNC_PROVIDERS_SQL: &str = "('chatgpt','claude','gemini','grok')";

/// A stored conversation id in its key form: Gemini ids appear both bare and
/// `c_`-prefixed (spec §4.1), and the key uses the bare form. As SQL over
/// `chat_sessions` (`substr` rather than `LIKE`, whose `_` is a wildcard).
pub(super) const BARE_CONVERSATION_ID_SQL: &str = "CASE WHEN provider = 'gemini' AND substr(provider_conversation_id, 1, 2) = 'c_' \
     THEN substr(provider_conversation_id, 3) ELSE provider_conversation_id END";

/// Final failed reads after which a conversation is parked `unreadable` (spec §5.5).
pub const MAX_READ_ATTEMPTS: i64 = 5;

/// Wait after a retryable failure (5xx, status 0) that ran out of attempts.
const RETRYABLE_RETRY_SECS: i64 = 15 * 60;

/// Longest backoff after a final failure (30 days).
const MAX_BACKOFF_SECS: i64 = 30 * 86_400;

/// HKDF salt (domain label) of the envelope key, see [`envelope_aad`].
const ENVELOPE_KEY_DOMAIN: &[u8] = b"AH/chat-history/envelope-dek/v1";

/// The sync tables (spec §4.2), appended to `ensure_schema`'s statement list.
///
/// HBR8 edited this list in place, by operator decision (spec §6.1): the
/// `provider_user_id` column of `chat_sync_accounts` is gone, and
/// `chat_accounts` is added. A store written before HBR8 gets the same schema
/// from the one-time migration (`specs/Chat-History-Account-Key-Migration.md`
/// §8), whose `CREATE TABLE chat_accounts` is this one's text without the
/// `IF NOT EXISTS`, which SQLite does not keep in `sqlite_master`; its
/// rehearsal compares the two schemas.
pub(super) const SYNC_SCHEMA_STATEMENTS: [&str; 7] = [
    r#"
    CREATE TABLE IF NOT EXISTS chat_sync_conversations (
        provider                   TEXT NOT NULL,
        account_key                TEXT NOT NULL,
        provider_conversation_id   TEXT NOT NULL,
        remote_created_at          TEXT,
        remote_updated_at          TEXT,
        remote_archived            INTEGER NOT NULL DEFAULT 0,
        encrypted_envelope_blob    BLOB,
        first_listed_at            TEXT,
        last_listed_at             TEXT,
        body_state                 TEXT NOT NULL,
        fetched_remote_updated_at  TEXT,
        fetched_at                 TEXT,
        fetched_turn_count         INTEGER,
        session_id                 TEXT UNIQUE,
        attempts                   INTEGER NOT NULL DEFAULT 0,
        last_error_status          INTEGER,
        last_error_kind            TEXT,
        next_attempt_at            TEXT,
        gone_at                    TEXT,
        PRIMARY KEY (provider, account_key, provider_conversation_id)
    ) WITHOUT ROWID
    "#,
    r#"
    CREATE INDEX IF NOT EXISTS idx_chat_sync_queue
        ON chat_sync_conversations (provider, account_key, body_state, remote_updated_at DESC)
    "#,
    r#"
    CREATE TABLE IF NOT EXISTS chat_sync_listings (
        provider                   TEXT NOT NULL,
        account_key                TEXT NOT NULL,
        provider_conversation_id   TEXT NOT NULL,
        profile_name               TEXT NOT NULL,
        account_context            TEXT NOT NULL,
        context_rank               INTEGER NOT NULL,
        last_listed_at             TEXT NOT NULL,
        PRIMARY KEY (provider, account_key, provider_conversation_id, profile_name, account_context),
        FOREIGN KEY (provider, account_key, provider_conversation_id)
            REFERENCES chat_sync_conversations (provider, account_key, provider_conversation_id)
            ON DELETE CASCADE ON UPDATE CASCADE
    ) WITHOUT ROWID
    "#,
    r#"
    CREATE TABLE IF NOT EXISTS chat_sync_accounts (
        provider                    TEXT NOT NULL,
        account_key                 TEXT NOT NULL,
        account_context             TEXT NOT NULL,
        watermark                   TEXT,
        archived_watermark          TEXT,
        last_listing_started_at     TEXT,
        last_listing_completed_at   TEXT,
        last_complete_listing_count INTEGER,
        listing_trusted             INTEGER NOT NULL DEFAULT 1,
        PRIMARY KEY (provider, account_key, account_context)
    ) WITHOUT ROWID
    "#,
    r#"
    CREATE TABLE IF NOT EXISTS chat_sync_account_throttle (
        provider                    TEXT NOT NULL,
        account_key                 TEXT NOT NULL,
        throttled_until             TEXT,
        last_outcome                TEXT,
        deferred_count              INTEGER NOT NULL DEFAULT 0,
        updated_at                  TEXT NOT NULL,
        PRIMARY KEY (provider, account_key)
    ) WITHOUT ROWID
    "#,
    // One row per account (spec §4.1, §4.2): its provider id and its email
    // label. An `id:` account is recorded by the first sweep that obtained
    // the id from the provider session; an `archived:<n>` account only by
    // the one-time migration (spec §4.1.4). The CHECK ties the key to the id.
    r#"
    CREATE TABLE IF NOT EXISTS chat_accounts (
        provider             TEXT NOT NULL,
        account_key          TEXT NOT NULL,
        provider_account_id  TEXT,
        email                TEXT,
        email_reported_at    TEXT,
        first_seen_at        TEXT NOT NULL,
        archived_at          TEXT,
        PRIMARY KEY (provider, account_key),
        CHECK ((archived_at IS NULL AND provider_account_id IS NOT NULL AND account_key = 'id:' || provider_account_id)
            OR (archived_at IS NOT NULL AND provider_account_id IS NULL AND account_key GLOB 'archived:[1-9]*'))
    ) WITHOUT ROWID
    "#,
    r#"
    CREATE TABLE IF NOT EXISTS chat_session_aliases (
        old_session_id             TEXT PRIMARY KEY NOT NULL,
        session_id                 TEXT NOT NULL,
        merged_at                  TEXT NOT NULL
    ) WITHOUT ROWID
    "#,
];

// ===========================================================================
// Identity helpers
// ===========================================================================

/// Whether `provider` is one of the [`SYNC_PROVIDERS`].
pub fn is_sync_provider(provider: &str) -> bool {
    SYNC_PROVIDERS.contains(&provider)
}

/// The key form of a provider conversation id: Gemini's bare form (a leading
/// `c_` stripped, spec §4.1), every other provider's id unchanged.
pub fn sync_conversation_id(provider: &str, id: &str) -> String {
    if provider == "gemini" {
        if let Some(bare) = id.strip_prefix("c_") {
            return bare.to_string();
        }
    }
    id.to_string()
}

/// The prefix of an account key that names a provider account id (spec §4.1).
const ID_KEY_PREFIX: &str = "id:";

/// The prefix of an archive account's key (spec §4.1.4).
const ARCHIVED_KEY_PREFIX: &str = "archived:";

/// Whether `id` has the shape of `provider`'s stable per-person account id
/// (spec §4.1.2): ChatGPT `user.id`, `user-` and 24 ASCII letters or digits;
/// Claude `account.uuid` and Grok `session.userId`, a lowercase UUID; Gemini
/// `WIZ_global_data.S06Grb`, 16 to 25 decimal digits. The automation host
/// validates the id it reports; the store checks the same shapes again for
/// every key it is asked to write, so that no value of another form (an
/// email, a profile name, a workspace id with a `:`) can become a key. Any
/// other provider has no account id.
pub fn is_valid_provider_account_id(provider: &str, id: &str) -> bool {
    match provider {
        "chatgpt" => id.strip_prefix("user-").is_some_and(|rest| {
            rest.len() == 24 && rest.bytes().all(|b| b.is_ascii_alphanumeric())
        }),
        "claude" | "grok" => is_lowercase_uuid(id),
        "gemini" => (16..=25).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit()),
        _ => false,
    }
}

/// `xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx` in lowercase hexadecimal digits.
fn is_lowercase_uuid(id: &str) -> bool {
    let groups: Vec<&str> = id.split('-').collect();
    groups.len() == 5
        && groups.iter().zip([8, 4, 4, 4, 12]).all(|(group, len)| {
            group.len() == len && group.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        })
}

/// The account key of a provider account id: `id:` and the id (spec §4.1).
/// The caller has checked the id with [`is_valid_provider_account_id`].
pub fn account_key_for_id(provider_account_id: &str) -> String {
    format!("{ID_KEY_PREFIX}{provider_account_id}")
}

/// The provider account id an `id:` key names.
pub fn provider_account_id_of_key(account_key: &str) -> Option<&str> {
    account_key.strip_prefix(ID_KEY_PREFIX).filter(|id| !id.is_empty())
}

/// Whether `account_key` is an archive account's key, `archived:<n>` with a
/// positive number written without leading zeros (spec §4.1.4; the
/// migration's map grammar, at most 15 characters).
pub fn is_archived_account_key(account_key: &str) -> bool {
    account_key.len() <= 15
        && account_key.strip_prefix(ARCHIVED_KEY_PREFIX).is_some_and(|n| {
            !n.is_empty() && !n.starts_with('0') && n.bytes().all(|b| b.is_ascii_digit())
        })
}

/// Whether `account_key` is a key the store accepts for a chat session of
/// `provider` (spec §4.1, §4.1.4): `id:` and an id of the provider's shape, or
/// an archive account's key. There is no other form: no email key, no
/// unknown key `''`, no profile name.
pub fn is_valid_account_key(provider: &str, account_key: &str) -> bool {
    match provider_account_id_of_key(account_key) {
        Some(id) => is_valid_provider_account_id(provider, id),
        None => is_sync_provider(provider) && is_archived_account_key(account_key),
    }
}

pub(crate) fn normalized_email(email: Option<&str>) -> Option<String> {
    email.map(str::trim).filter(|e| !e.is_empty()).map(str::to_lowercase)
}

/// AEAD associated data of a sealed envelope (spec §4.2).
pub fn envelope_aad(provider: &str, account_key: &str, conversation_id: &str) -> Vec<u8> {
    format!("AH/chat-history/envelope/v1|{provider}|{account_key}|{conversation_id}").into_bytes()
}

/// Strictly-newer comparison of two times (spec §4.3, §4.5): both are taken
/// in canonical form, truncated to milliseconds, so a precision difference
/// never reads as a change. An unparsable time is never newer.
pub fn time_is_newer(candidate: &str, than: &str) -> bool {
    match (parse_chat_timestamp(candidate), parse_chat_timestamp(than)) {
        (Some(a), Some(b)) => format_chat_timestamp(a) > format_chat_timestamp(b),
        _ => false,
    }
}

/// The canonical form of a provider time, or `None` when it does not parse.
pub fn canonical_remote_time(raw: Option<&str>) -> Option<String> {
    raw.and_then(parse_chat_timestamp).map(format_chat_timestamp)
}

pub(super) fn canonical_now(now: DateTime<Utc>) -> String {
    format_chat_timestamp(now)
}

// ===========================================================================
// Types
// ===========================================================================

/// What the store holds of a conversation's messages (spec §4.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SyncBodyState {
    /// Listed; no messages read yet.
    Discovered,
    /// Body stored from the provider's endpoint.
    Fetched,
    /// A body is stored, but it is older than the provider's latest, or it
    /// was scraped from the page.
    Stale,
    /// Read succeeded with zero turns.
    Empty,
    /// The last read failed; retried after `next_attempt_at`.
    Failed,
    /// Failed with a final status [`MAX_READ_ATTEMPTS`] times.
    Unreadable,
}

impl SyncBodyState {
    /// Every state, in report order.
    pub const ALL: [Self; 6] = [
        Self::Discovered,
        Self::Fetched,
        Self::Stale,
        Self::Empty,
        Self::Failed,
        Self::Unreadable,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Discovered => "discovered",
            Self::Fetched => "fetched",
            Self::Stale => "stale",
            Self::Empty => "empty",
            Self::Failed => "failed",
            Self::Unreadable => "unreadable",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.as_str() == raw)
    }
}

/// What the provider session reported about its account, recorded with a
/// sweep's first listing page (spec §4.1.3): the account's `chat_accounts`
/// row is created if it has none, and its label follows the reported email.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccountSighting<'a> {
    /// The id the key was made of (spec §4.1.2).
    pub provider_account_id: &'a str,
    /// The email the session reported, if any. `None` keeps the label.
    pub email: Option<&'a str>,
}

/// Merge counts of one provider (spec §6.3 "reported as counts").
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderMergeCounts {
    /// Sets of duplicate sessions merged into one row.
    pub groups_merged: u64,
    /// Session rows removed (each aliased to its winner).
    pub rows_removed: u64,
}

/// What the open-time data steps did (spec §6.2, §6.3). Never carries ids.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenMaintenanceReport {
    /// Per provider, the duplicates merged at this open.
    pub merged_duplicates: BTreeMap<String, ProviderMergeCounts>,
    /// Conversations of one provider held by sessions of two or more account
    /// keys (never merged across accounts, spec §6.3), counted at this open.
    pub conflicting_account_groups: u64,
    /// Sync rows seeded for sessions that had none.
    pub seeded: u64,
}

impl OpenMaintenanceReport {
    /// Session rows the merge removed, over all providers.
    pub fn rows_removed(&self) -> u64 {
        self.merged_duplicates.values().map(|c| c.rows_removed).sum()
    }
}

/// One item of a listing page, as the CLI hands it to the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvelopeInput {
    /// The conversation id as the provider listed it.
    pub id: String,
    pub title: Option<String>,
    pub model: Option<String>,
    /// Canonical UTC (§4.5), when the listing gives one.
    pub created_at: Option<String>,
    /// Canonical UTC (§4.5), when the listing gives one.
    pub updated_at: Option<String>,
    /// It came from the archived listing (ChatGPT).
    pub archived: bool,
    /// The account context that listed it.
    pub account_context: String,
    /// The context's position in the profile's listing order.
    pub context_rank: i64,
}

/// A listing page to commit (spec §5.1).
#[derive(Debug, Clone)]
pub struct EnvelopePage<'a> {
    pub provider: &'a str,
    pub account_key: &'a str,
    pub profile_name: &'a str,
    /// The sweep's account as the provider session reported it, on the
    /// sweep's first page only (spec §4.1.3): recorded in `chat_accounts`
    /// in this page's transaction, with its label.
    pub sighting: Option<AccountSighting<'a>>,
    pub items: &'a [EnvelopeInput],
    /// Local time of this commit (`last_listed_at`).
    pub listed_at: DateTime<Utc>,
}

/// The comparison of one listed item with the store, taken **before** the
/// page was written (spec §5.1 step 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ItemComparison {
    /// The id was already known for this account.
    pub known: bool,
    /// Known, with the same `remote_updated_at` and `remote_archived`.
    pub unchanged: bool,
}

/// What committing a listing page found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PageComparison {
    /// Per item, in page order.
    pub items: Vec<ItemComparison>,
    /// Ids seen for the first time.
    pub new_count: u64,
    /// `fetched` / `empty` rows that became `stale` (and seeded rows found newer).
    pub stale_count: u64,
    /// `unreadable` rows revived by a newer update time.
    pub revived_count: u64,
    /// `fetched` rows the listing found unchanged.
    pub unchanged_fetched_count: u64,
}

impl PageComparison {
    /// Every item was known and unchanged (the first stop condition of §5.2).
    pub fn all_known_unchanged(&self) -> bool {
        !self.items.is_empty() && self.items.iter().all(|i| i.unchanged)
    }
}

/// The listing state of one `(provider, account, context)` (spec §4.2).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncAccountState {
    pub provider: String,
    pub account_key: String,
    pub account_context: String,
    pub watermark: Option<String>,
    pub archived_watermark: Option<String>,
    pub last_listing_started_at: Option<String>,
    pub last_listing_completed_at: Option<String>,
    pub last_complete_listing_count: Option<u64>,
    pub listing_trusted: bool,
}

/// A complete listing of one account context (spec §5.4).
#[derive(Debug, Clone)]
pub struct CompleteListing<'a> {
    pub provider: &'a str,
    pub account_key: &'a str,
    pub account_context: &'a str,
    /// Local time the listing sent its first request.
    pub started_at: DateTime<Utc>,
    pub completed_at: DateTime<Utc>,
    /// Conversations it returned.
    pub count: u64,
    /// The order held on every page (§5.3): trust is restored.
    pub order_held: bool,
    /// Whether this provider's complete listing may mark rows gone (Claude
    /// may not until its listing is confirmed uncapped, §5.4).
    pub may_mark_gone: bool,
}

/// What a complete listing marked gone.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GoneOutcome {
    /// Rows newly marked gone.
    pub marked: u64,
    /// Rows the listing did not name that were left alone by the "fewer than
    /// half" guard (or because the provider may not mark gone).
    pub withheld: u64,
}

/// One conversation of the body-fetch queue (spec §5.5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncQueueItem {
    /// Key form of the id (Gemini bare).
    pub conversation_id: String,
    /// The `remote_updated_at` stored before the read (invariant 3).
    pub remote_updated_at: Option<String>,
    pub body_state: SyncBodyState,
    pub session_id: Option<String>,
    /// The contexts this profile listed it in, lowest `context_rank` first.
    pub contexts: Vec<String>,
}

/// Which rows join the queue beyond the default three tiers.
#[derive(Debug, Clone, Copy)]
pub struct SyncQueueOptions {
    /// `--force`: `fetched` and `empty` rows as if `stale`.
    pub force: bool,
    /// `--retry-unreadable`: `unreadable` rows too.
    pub retry_unreadable: bool,
    /// `[ask] backfill-unversioned-refresh-days` (spec §5.6.1).
    pub unversioned_refresh: Duration,
    pub now: DateTime<Utc>,
}

/// Why a read failed (spec §4.2 `last_error_kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SyncFailureKind {
    NotFound,
    Forbidden,
    Client,
    Server,
    Network,
    Parse,
    PageOnly,
}

impl SyncFailureKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotFound => "not-found",
            Self::Forbidden => "forbidden",
            Self::Client => "client",
            Self::Server => "server",
            Self::Network => "network",
            Self::Parse => "parse",
            Self::PageOnly => "page-only",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        [
            Self::NotFound,
            Self::Forbidden,
            Self::Client,
            Self::Server,
            Self::Network,
            Self::Parse,
            Self::PageOnly,
        ]
        .into_iter()
        .find(|k| k.as_str() == raw)
    }

    /// The kind of an HTTP status, when the host named none.
    pub fn from_status(status: u16) -> Self {
        match status {
            0 => Self::Network,
            404 => Self::NotFound,
            403 => Self::Forbidden,
            400..=499 => Self::Client,
            _ => Self::Server,
        }
    }

    /// Whether the failure is retryable (5xx, status 0): it does not count
    /// toward `unreadable` (spec §5.5).
    pub const fn is_retryable(self) -> bool {
        matches!(self, Self::Server | Self::Network)
    }
}

/// A failed read to record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncReadFailure {
    /// HTTP status of the last attempt; 0 when it never completed.
    pub status: u16,
    pub kind: SyncFailureKind,
}

/// The sync side of a successful read, written with its session in one
/// transaction (invariant 4).
#[derive(Debug, Clone)]
pub struct SyncReadWrite {
    pub provider: String,
    pub account_key: String,
    /// Key form of the id.
    pub conversation_id: String,
    /// The row's `remote_updated_at` before the read was sent (invariant 3).
    pub pre_read_remote_updated_at: Option<String>,
    pub read_at: DateTime<Utc>,
    /// A Gemini read only the page could answer (§4.3): stored, and also a
    /// failed attempt.
    pub page_only: Option<SyncReadFailure>,
}

/// What [`EncryptedChatHistoryStore::store_sync_read`] did with the body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncReadStored {
    /// The body was written to this session.
    Written { session_id: String },
    /// A page-scraped body was not stored over this captured session (§6.6).
    KeptCaptured { session_id: String },
    /// An unversioned refresh (§5.6.1) found the same content; only
    /// `fetched_at` moved.
    Unchanged { session_id: String },
}

impl SyncReadStored {
    /// The session that holds the conversation's body.
    pub fn session_id(self) -> String {
        match self {
            Self::Written { session_id }
            | Self::KeptCaptured { session_id }
            | Self::Unchanged { session_id } => session_id,
        }
    }
}

/// One per-(provider, account, context) block of `ah chat-history status` (spec §7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncStatusBlock {
    pub provider: String,
    /// The account key, `id:<provider account id>` (or `archived:<n>`, spec
    /// §4.1.4).
    pub account: String,
    /// The account's label (`chat_accounts.email`, spec §4.1.3), if any.
    pub account_email: Option<String>,
    /// `None` for rows no listing has named yet (seeded rows).
    pub account_context: Option<String>,
    /// Conversations not gone.
    pub listed: u64,
    pub by_state: BTreeMap<String, u64>,
    pub gone: u64,
    pub last_complete_listing_at: Option<String>,
    pub listing_trusted: Option<bool>,
    /// The earliest `next_attempt_at` of a failed row.
    pub next_attempt_at: Option<String>,
}

// ===========================================================================
// Write transactions
// ===========================================================================

/// A `BEGIN IMMEDIATE` transaction on one pooled connection.
///
/// sqlx 0.8.0's `Pool::begin` issues a deferred `BEGIN`; a transaction that
/// reads before it writes can then fail with `SQLITE_BUSY_SNAPSHOT` when
/// another process commits in between (see `TaskStore::update`). Taking the
/// write lock first serializes the CLI and the daemon instead, and lets the
/// busy timeout apply (<https://www.sqlite.org/lang_transaction.html>).
///
/// Every statement of the transaction must run on [`Self::conn`]; a dropped,
/// unfinished transaction detaches (closes) its connection, which rolls it
/// back, instead of returning a connection with an open transaction to the
/// pool.
pub(crate) struct ImmediateTx {
    conn: Option<PoolConnection<Any>>,
}

impl ImmediateTx {
    pub(crate) async fn begin(pool: &AnyPool) -> ChatHistoryResult<Self> {
        let mut conn = pool.acquire().await?;
        sqlx::query("BEGIN IMMEDIATE").execute(&mut *conn).await?;
        Ok(Self { conn: Some(conn) })
    }

    pub(crate) fn conn(&mut self) -> &mut AnyConnection {
        self.conn.as_mut().expect("the transaction is open until commit or rollback")
    }

    pub(crate) async fn commit(mut self) -> ChatHistoryResult<()> {
        let mut conn = self.conn.take().expect("the transaction is open");
        match sqlx::query("COMMIT").execute(&mut *conn).await {
            Ok(_) => Ok(()),
            Err(err) => {
                if sqlx::query("ROLLBACK").execute(&mut *conn).await.is_err() {
                    drop(conn.detach());
                }
                Err(err.into())
            }
        }
    }

    pub(crate) async fn rollback(mut self) {
        if let Some(mut conn) = self.conn.take() {
            if sqlx::query("ROLLBACK").execute(&mut *conn).await.is_err() {
                drop(conn.detach());
            }
        }
    }

    /// Commit `result`'s transaction when it is `Ok`, roll it back otherwise.
    pub(crate) async fn finish<T>(self, result: ChatHistoryResult<T>) -> ChatHistoryResult<T> {
        match result {
            Ok(value) => {
                self.commit().await?;
                Ok(value)
            }
            Err(err) => {
                self.rollback().await;
                Err(err)
            }
        }
    }
}

impl Drop for ImmediateTx {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            drop(conn.detach());
        }
    }
}

// ===========================================================================
// Merge (spec §6.3)
// ===========================================================================

/// Where the session records a sync-state step reads and writes are.
///
/// The SDS8 store keeps them in `daemon.sqlite` beside the sync state, so a
/// step runs on the one connection of its transaction
/// ([`Self::SameAsState`]). The SDS3 store keeps them in `history.sqlite`
/// (SDS3 cutover step 2; `crate::history::fts_sessions`), so a step reads and
/// writes them on a second connection, in a transaction of that file
/// ([`Self::Paged`]); there a removed or relabelled session's conversation is
/// kept in step too, and its search index is the segment tables
/// (`crate::history::fts_segments`).
///
/// A single-owner hub's PostgreSQL content store keeps them in the
/// `conversations` relation of the same database as the sync state, as
/// `record` frames rather than `chat_sessions` columns
/// ([`Self::Content`]; `crate::history::pg_store`, HSS6): a step reaches
/// them on the sync state's connection, through [`ContentRecords`]. Only the
/// steps a single-owner hub serves (a listing page, a write's sync update)
/// handle them; the open-time merge and seeding, which read `chat_sessions`,
/// refuse them.
pub(crate) enum RecordConn<'a> {
    SameAsState,
    Paged(&'a mut AnyConnection),
    Content(&'a dyn ContentRecords),
}

impl RecordConn<'_> {
    /// The source-capture column of the records' table.
    ///
    /// [`Self::Content`] has no such table; the open-time steps that read
    /// one refuse it before they ask ([`open_maintenance_in`]).
    pub(crate) fn source_column(&self) -> &'static str {
        match self {
            Self::SameAsState => SEALED_SOURCE_COLUMN,
            Self::Paged(_) | Self::Content(_) => PAGED_SOURCE_COLUMN,
        }
    }
}

/// The records of a store that keeps them as whole records rather than
/// `chat_sessions` rows ([`RecordConn::Content`]), on the sync state's own
/// connection: what a sync-state step reads of them and changes in them.
#[async_trait::async_trait]
pub(crate) trait ContentRecords: Send + Sync {
    /// The stored `updated_at` of the session `session_id` (canonical, as a
    /// `chat_sessions` row keeps it), or `None` when it is not stored.
    async fn updated_at(
        &self,
        conn: &mut AnyConnection,
        session_id: &str,
    ) -> ChatHistoryResult<Option<String>>;

    /// Rewrite the label of every session of the account, as
    /// [`rewrite_account_labels`] does for a `chat_sessions` table.
    async fn relabel(
        &self,
        conn: &mut AnyConnection,
        provider: &str,
        account_key: &str,
        email: &str,
    ) -> ChatHistoryResult<()>;
}

/// The refusal of a step that reads a `chat_sessions` table over
/// [`RecordConn::Content`].
fn content_records_refused() -> super::ChatHistoryError {
    super::ChatHistoryError::InvalidArgument(
        "the open-time merge and seeding read a chat_sessions table; the PostgreSQL content \
         store keeps whole records and does not run them"
            .to_string(),
    )
}

/// The records connection of `records`, else the state connection. Over
/// [`RecordConn::Content`], which has no `chat_sessions` table, the caller
/// returns [`content_records_refused`].
macro_rules! records_conn {
    ($records:expr, $state:expr) => {
        match $records {
            RecordConn::Paged(conn) => &mut **conn,
            RecordConn::SameAsState => &mut *$state,
            RecordConn::Content(_) => return Err(content_records_refused()),
        }
    };
}

/// A statement over the sync-state tables in the dialect of `conn` (HSS6).
///
/// The statements are written for SQLite: `?` placeholders, and `ON
/// CONFLICT` targets naming SQLite's keys, which do not lead with the tenant
/// and the member (changing a SQLite key is not backward compatible,
/// `docs/Database-Migrations.md` rule 8). On PostgreSQL every key of these
/// tables leads with `org_id, owner_user_id` (migration
/// `20261117000100_chat_history_sync_state_tenancy`), so each target gains
/// the two columns, and the placeholders are numbered
/// ([`crate::dialect::to_pg_placeholders`]). Over SQLite the statement is
/// unchanged. No statement of these tables has a `?` inside a literal.
pub(crate) fn state_sql<'s>(conn: &mut AnyConnection, sql: &'s str) -> Cow<'s, str> {
    if !crate::db_time::conn_is_postgres(conn) {
        return Cow::Borrowed(sql);
    }
    Cow::Owned(
        crate::dialect::to_pg_placeholders(sql)
            .replace("ON CONFLICT(", "ON CONFLICT (")
            .replace("ON CONFLICT (", "ON CONFLICT (org_id, owner_user_id, "),
    )
}

/// Remove a merged-away session's search index entries: its FTS5 segments
/// in `history.sqlite`. Records kept beside the sync state have no index
/// (SDS30), so there is nothing to remove for them.
async fn remove_record_extras(
    records: &mut RecordConn<'_>,
    session_id: &str,
) -> ChatHistoryResult<()> {
    if let RecordConn::Paged(conn) = records {
        // Its segments, rendered from the payload still stored, before the
        // record goes (`crate::history::fts_segments`).
        let features = crate::history::fts_segments::stored_features(conn).await?;
        Box::pin(crate::history::fts_segments::drop_record_segments(
            conn, features, session_id,
        ))
        .await?;
    }
    Ok(())
}

/// Rewrite the label (`account_email`) of every session of an account
/// (spec §4.1.3). The conversations of Agent Harbor's own sources are derived
/// from the records on read, in both stores, so they follow it.
pub(crate) async fn rewrite_account_labels(
    records: &mut RecordConn<'_>,
    state: &mut AnyConnection,
    provider: &str,
    account_key: &str,
    email: &str,
) -> ChatHistoryResult<()> {
    if let RecordConn::Content(content) = records {
        return content.relabel(state, provider, account_key, email).await;
    }
    let conn = records_conn!(records, state);
    sqlx::query(
        "UPDATE chat_sessions SET account_email = ? WHERE provider = ? AND account_key = ?",
    )
    .bind(email)
    .bind(provider)
    .bind(account_key)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// A chat session taking part in the merge, from plaintext columns only.
#[derive(Debug, Clone)]
pub(super) struct CandidateRow {
    pub(super) session_id: String,
    /// The session's account (spec §4.4 invariant 1). `None` only for a row
    /// that breaks the invariant, which the merge leaves alone.
    pub(super) account_key: Option<String>,
    /// The account's label, as the session row holds it.
    pub(super) account_email: Option<String>,
    pub(super) origin_kind: String,
    pub(super) updated_at: String,
    pub(super) has_source: bool,
    pub(super) ahr_session_id: Option<String>,
    pub(super) ahr_path: Option<String>,
}

impl CandidateRow {
    fn is_agent_ask(&self) -> bool {
        self.origin_kind == "agent_ask"
    }
}

/// The columns [`candidate_from_row`] reads, over a table whose source
/// capture is in `source_column`.
pub(super) fn candidate_columns(source_column: &str) -> String {
    format!(
        "session_id, provider, account_key, account_email, origin_kind, updated_at, \
         ahr_session_id, ahr_path, CASE WHEN {source_column} IS NULL THEN 0 ELSE 1 END AS has_source"
    )
}

pub(super) fn candidate_from_row(row: &sqlx::any::AnyRow) -> ChatHistoryResult<CandidateRow> {
    Ok(CandidateRow {
        session_id: row.try_get("session_id")?,
        account_key: row.try_get("account_key")?,
        account_email: row.try_get("account_email")?,
        origin_kind: row.try_get("origin_kind")?,
        updated_at: row.try_get("updated_at")?,
        has_source: row.try_get::<i64, _>("has_source")? != 0,
        ahr_session_id: row.try_get("ahr_session_id")?,
        ahr_path: row.try_get("ahr_path")?,
    })
}

/// Compare two stored times chronologically; an unparsable time sorts first
/// (oldest), and equal-parsing times fall back to the text.
pub(super) fn time_cmp(a: &str, b: &str) -> Ordering {
    match (parse_chat_timestamp(a), parse_chat_timestamp(b)) {
        (Some(a), Some(b)) => a.cmp(&b),
        (Some(_), None) => Ordering::Greater,
        (None, Some(_)) => Ordering::Less,
        (None, None) => a.cmp(b),
    }
}

/// The merge precedence (spec §6.3 "The winner"), total: `Less` when `a`
/// wins over `b`. 1. `agent_ask` over human; 2. a source capture over none;
/// 3. the newer `updated_at`; 4. the smallest `session_id` (byte order).
pub(super) fn merge_precedence(a: &CandidateRow, b: &CandidateRow) -> Ordering {
    b.is_agent_ask()
        .cmp(&a.is_agent_ask())
        .then(b.has_source.cmp(&a.has_source))
        .then(time_cmp(&b.updated_at, &a.updated_at))
        .then(a.session_id.as_bytes().cmp(b.session_id.as_bytes()))
}

/// Split one `(provider, conversation id)` group into the sets the merge
/// turns into one row each (spec §6.3 "Detection"): one set per account key,
/// since sessions of two accounts are two accounts' rows. A row without an
/// account key breaks invariant 1 and is merged with nothing. Returns the
/// sets and whether the group holds two or more account keys.
pub(super) fn merge_sets(group: Vec<CandidateRow>) -> (Vec<Vec<CandidateRow>>, bool) {
    let mut by_key: BTreeMap<String, Vec<CandidateRow>> = BTreeMap::new();
    let mut alone = Vec::new();
    for row in group {
        match row.account_key.clone() {
            Some(key) => by_key.entry(key).or_default().push(row),
            None => alone.push(vec![row]),
        }
    }
    let conflicting = by_key.len() >= 2;
    let mut sets: Vec<Vec<CandidateRow>> = by_key.into_values().collect();
    sets.extend(alone);
    (sets, conflicting)
}

/// The key of the sync row linking `session_id`, if one does.
pub(crate) async fn sync_key_of_session(
    conn: &mut AnyConnection,
    scope: &HistoryScope,
    session_id: &str,
) -> ChatHistoryResult<Option<(String, String, String)>> {
    let row = sqlx::query(&state_sql(
        conn,
        "SELECT provider, account_key, provider_conversation_id FROM chat_sync_conversations \
         WHERE session_id = ? AND org_id = ? AND owner_user_id = ?",
    ))
    .bind(session_id)
    .bind_scope(scope)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(match row {
        Some(row) => Some((
            row.try_get("provider")?,
            row.try_get("account_key")?,
            row.try_get("provider_conversation_id")?,
        )),
        None => None,
    })
}

/// Delete a sync row and its listing rows (explicitly: the foreign key's
/// cascade applies only when the connection enforces foreign keys).
pub(super) async fn delete_sync_row(
    conn: &mut AnyConnection,
    scope: &HistoryScope,
    provider: &str,
    account_key: &str,
    conversation_id: &str,
) -> ChatHistoryResult<()> {
    sqlx::query(
        "DELETE FROM chat_sync_listings WHERE provider = ? AND account_key = ? AND provider_conversation_id = ? \
         AND org_id = ? AND owner_user_id = ?",
    )
    .bind(provider)
    .bind(account_key)
    .bind(conversation_id)
    .bind_scope(scope)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "DELETE FROM chat_sync_conversations WHERE provider = ? AND account_key = ? AND provider_conversation_id = ? \
         AND org_id = ? AND owner_user_id = ?",
    )
    .bind(provider)
    .bind(account_key)
    .bind(conversation_id)
    .bind_scope(scope)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Merge one set of sessions of one conversation into its winner, in the
/// caller's transaction (spec §6.3 "What happens to the losers"). Returns the
/// winner's id and how many rows were removed.
pub(super) async fn merge_set(
    conn: &mut AnyConnection,
    records: &mut RecordConn<'_>,
    scope: &HistoryScope,
    mut set: Vec<CandidateRow>,
    now: DateTime<Utc>,
) -> ChatHistoryResult<(String, u64)> {
    set.sort_by(merge_precedence);
    let winner = set.remove(0);
    if set.is_empty() {
        return Ok((winner.session_id, 0));
    }
    let now_str = canonical_now(now);
    // An `ah ask` winner keeps its origin (it is bound into the payload's
    // AAD); a newer or captured human copy only makes its body stale.
    let winner_needs_refresh = winner.is_agent_ask()
        && set.iter().any(|loser| {
            !loser.is_agent_ask()
                && (loser.has_source
                    || time_cmp(&loser.updated_at, &winner.updated_at) == Ordering::Greater)
        });
    let fill_email = set.iter().find_map(|l| l.account_email.clone());
    let fill_ahr_session = set.iter().find_map(|l| l.ahr_session_id.clone());
    let fill_ahr_path = set.iter().find_map(|l| l.ahr_path.clone());

    for loser in &set {
        remove_record_extras(records, &loser.session_id).await?;
        if let Some((provider, key, id)) =
            sync_key_of_session(conn, scope, &loser.session_id).await?
        {
            if sync_key_of_session(conn, scope, &winner.session_id).await?.is_some() {
                delete_sync_row(conn, scope, &provider, &key, &id).await?;
            } else {
                sqlx::query(
                    "UPDATE chat_sync_conversations SET session_id = ? WHERE session_id = ? \
                     AND org_id = ? AND owner_user_id = ?",
                )
                .bind(&winner.session_id)
                .bind(&loser.session_id)
                .bind_scope(scope)
                .execute(&mut *conn)
                .await?;
            }
        }
        // Aliases stay one hop: whatever pointed to the loser now points to
        // the winner.
        sqlx::query(
            "UPDATE chat_session_aliases SET session_id = ? WHERE session_id = ? \
             AND org_id = ? AND owner_user_id = ?",
        )
        .bind(&winner.session_id)
        .bind(&loser.session_id)
        .bind_scope(scope)
        .execute(&mut *conn)
        .await?;
        sqlx::query(
            "INSERT INTO chat_session_aliases (old_session_id, session_id, merged_at, org_id, \
             owner_user_id) VALUES (?, ?, ?, ?, ?) \
             ON CONFLICT(old_session_id) DO UPDATE SET session_id = excluded.session_id, \
             merged_at = excluded.merged_at",
        )
        .bind(&loser.session_id)
        .bind(&winner.session_id)
        .bind(&now_str)
        .bind_scope(scope)
        .execute(&mut *conn)
        .await?;
        sqlx::query("DELETE FROM chat_sessions WHERE session_id = ?")
            .bind(&loser.session_id)
            .execute(records_conn!(records, conn))
            .await?;
    }
    sqlx::query(
        "UPDATE chat_sessions SET account_email = COALESCE(account_email, ?), \
         ahr_session_id = COALESCE(ahr_session_id, ?), ahr_path = COALESCE(ahr_path, ?) \
         WHERE session_id = ?",
    )
    .bind(&fill_email)
    .bind(&fill_ahr_session)
    .bind(&fill_ahr_path)
    .bind(&winner.session_id)
    .execute(records_conn!(records, conn))
    .await?;
    if winner_needs_refresh {
        sqlx::query(
            "UPDATE chat_sync_conversations SET body_state = 'stale' WHERE session_id = ? \
             AND body_state IN ('fetched', 'empty') AND org_id = ? AND owner_user_id = ?",
        )
        .bind(&winner.session_id)
        .bind_scope(scope)
        .execute(&mut *conn)
        .await?;
    }
    Ok((winner.session_id, set.len() as u64))
}

/// The open-time data steps: the duplicate merge, then the seeding, in one
/// `BEGIN IMMEDIATE` transaction taken before the first read (spec §6.1).
///
/// They run when a SQLite store opens, before it is scoped, and so for the
/// only scope a SQLite database holds: tenant zero's one member (FSA12).
pub(super) async fn run_open_maintenance(
    pool: &AnyPool,
) -> ChatHistoryResult<OpenMaintenanceReport> {
    let scope = HistoryScope::single_user();
    let mut tx = ImmediateTx::begin(pool).await?;
    let result =
        open_maintenance_in(tx.conn(), &mut RecordConn::SameAsState, &scope, Utc::now()).await;
    tx.finish(result).await
}

/// The open-time data steps over the records `records` names and the sync
/// state on `conn` (see [`run_open_maintenance`]); the SDS3 store runs them
/// over `history.sqlite`'s records (`crate::history::fts_sessions`).
pub(crate) async fn open_maintenance_in(
    conn: &mut AnyConnection,
    records: &mut RecordConn<'_>,
    scope: &HistoryScope,
    now: DateTime<Utc>,
) -> ChatHistoryResult<OpenMaintenanceReport> {
    if matches!(records, RecordConn::Content(_)) {
        return Err(content_records_refused());
    }
    let mut report = OpenMaintenanceReport::default();

    // No release writes a merged-away id again (every write resolves an
    // alias first, spec §6.4), so HBR6's removal of an alias whose old id
    // exists again went with the older binaries it served (§6.3).

    // Duplicates: one grouped query; nothing more when it finds nothing.
    let groups = sqlx::query(&format!(
        "SELECT provider, {BARE_CONVERSATION_ID_SQL} AS bare_id, COUNT(*) AS n FROM chat_sessions \
         WHERE session_kind = 'chat' AND provider IN {SYNC_PROVIDERS_SQL} \
         AND provider_conversation_id IS NOT NULL \
         GROUP BY provider, bare_id HAVING COUNT(*) > 1 ORDER BY provider, bare_id"
    ))
    .fetch_all(records_conn!(records, conn))
    .await?;
    let candidate_columns = candidate_columns(records.source_column());
    let mut merged_any = false;
    for group in &groups {
        let provider: String = group.try_get("provider")?;
        let bare_id: String = group.try_get("bare_id")?;
        let rows = sqlx::query(&format!(
            "SELECT {candidate_columns}, {BARE_CONVERSATION_ID_SQL} AS bare_id FROM chat_sessions \
             WHERE session_kind = 'chat' AND provider = ? AND provider_conversation_id IS NOT NULL \
             AND {BARE_CONVERSATION_ID_SQL} = ? ORDER BY session_id"
        ))
        .bind(&provider)
        .bind(&bare_id)
        .fetch_all(records_conn!(records, conn))
        .await?;
        let candidates =
            rows.iter().map(candidate_from_row).collect::<ChatHistoryResult<Vec<_>>>()?;
        let (sets, conflicting) = merge_sets(candidates);
        if conflicting {
            report.conflicting_account_groups += 1;
        }
        for set in sets {
            if set.len() < 2 {
                continue;
            }
            let (_, removed) = merge_set(conn, records, scope, set, now).await?;
            let counts = report.merged_duplicates.entry(provider.clone()).or_default();
            counts.groups_merged += 1;
            counts.rows_removed += removed;
            merged_any = true;
        }
    }
    if merged_any {
        tracing::info!(
            rows_removed = report.rows_removed(),
            "chat history: merged duplicate sessions of one conversation"
        );
    }

    report.seeded = seed_sync_rows(conn, records, scope).await?;
    Ok(report)
}

/// The seeded state of a session with or without a source capture (spec §6.2).
fn seeded_state(has_source: bool) -> SyncBodyState {
    if has_source {
        SyncBodyState::Fetched
    } else {
        SyncBodyState::Stale
    }
}

/// Give every chat session of a sync provider that no sync row links one
/// (spec §6.2), under the session's own account key. One query; nothing more
/// when it finds nothing. A session without an account key breaks invariant
/// 1 (only a store an older release wrote and the migration did not convert
/// has one) and is not seeded: there is no account to key its row by.
async fn seed_sync_rows(
    conn: &mut AnyConnection,
    records: &mut RecordConn<'_>,
    scope: &HistoryScope,
) -> ChatHistoryResult<u64> {
    let rows = match records {
        RecordConn::SameAsState => sqlx::query(&format!(
        "SELECT s.session_id AS session_id, s.provider AS provider, s.account_key AS account_key, \
         CASE WHEN s.encrypted_source_blob IS NULL THEN 0 ELSE 1 END AS has_source, \
         {bare} AS bare_id \
         FROM chat_sessions s WHERE s.session_kind = 'chat' AND s.provider IN {SYNC_PROVIDERS_SQL} \
         AND s.provider_conversation_id IS NOT NULL \
         AND NOT EXISTS (SELECT 1 FROM chat_sync_conversations c WHERE c.session_id = s.session_id \
             AND c.org_id = ? AND c.owner_user_id = ?) \
         ORDER BY s.session_id",
        bare = BARE_CONVERSATION_ID_SQL
    ))
    .bind_scope(scope)
    .fetch_all(&mut *conn)
    .await?,
        // `history.sqlite`'s records and `daemon.sqlite`'s sync rows are two
        // files: the candidates are read from the records, and the ones a
        // sync row already links are left out by asking the sync state.
        RecordConn::Paged(records) => {
            // The candidates' ids first; the source-capture column is read
            // only for the ones no sync row links, as the SDS8 statement
            // reads it only for those.
            let candidates = sqlx::query(&format!(
                "SELECT s.session_id AS session_id FROM chat_sessions s \
                 WHERE s.session_kind = 'chat' AND s.provider IN {SYNC_PROVIDERS_SQL} \
                 AND s.provider_conversation_id IS NOT NULL ORDER BY s.session_id"
            ))
            .fetch_all(&mut **records)
            .await?;
            // Every session a sync row links, in one statement of the sync
            // state, rather than one per candidate.
            let linked: std::collections::BTreeSet<String> = sqlx::query(
                "SELECT session_id FROM chat_sync_conversations \
                 WHERE session_id IS NOT NULL AND org_id = ? AND owner_user_id = ?",
            )
            .bind_scope(scope)
            .fetch_all(&mut *conn)
            .await?
            .iter()
            .map(|row| row.try_get::<String, _>("session_id"))
            .collect::<Result<_, _>>()?;
            let mut unlinked = Vec::new();
            for row in candidates {
                let session_id: String = row.try_get("session_id")?;
                if linked.contains(&session_id) {
                    continue;
                }
                let row = sqlx::query(&format!(
                    "SELECT s.session_id AS session_id, s.provider AS provider, \
                     s.account_key AS account_key, \
                     CASE WHEN s.{PAGED_SOURCE_COLUMN} IS NULL THEN 0 ELSE 1 END AS has_source, \
                     {BARE_CONVERSATION_ID_SQL} AS bare_id \
                     FROM chat_sessions s WHERE s.session_id = ?"
                ))
                .bind(&session_id)
                .fetch_one(&mut **records)
                .await?;
                unlinked.push(row);
            }
            unlinked
        }
        RecordConn::Content(_) => return Err(content_records_refused()),
    };
    let mut seeded = 0u64;
    let mut without_key = 0u64;
    for row in &rows {
        let session_id: String = row.try_get("session_id")?;
        let provider: String = row.try_get("provider")?;
        let Some(key) = row.try_get::<Option<String>, _>("account_key")? else {
            without_key += 1;
            continue;
        };
        let has_source = row.try_get::<i64, _>("has_source")? != 0;
        let bare_id: String = row.try_get("bare_id")?;
        if link_or_insert_seeded(
            conn,
            scope,
            &provider,
            &key,
            &bare_id,
            &session_id,
            has_source,
        )
        .await?
        {
            seeded += 1;
        }
    }
    if without_key > 0 {
        tracing::warn!(
            sessions = without_key,
            "chat history: chat sessions without an account key are not given a sync row \
             (a store written before HBR8 needs the one-time account-key migration)"
        );
    }
    Ok(seeded)
}

/// Link `session_id` to the sync row of `(provider, key, id)`, creating the
/// row in its seeded state when there is none (spec §6.2, §6.4). A row that
/// links another session is left alone (and nothing is linked). Returns
/// whether the session is now linked.
#[allow(clippy::too_many_arguments)]
async fn link_or_insert_seeded(
    conn: &mut AnyConnection,
    scope: &HistoryScope,
    provider: &str,
    account_key: &str,
    conversation_id: &str,
    session_id: &str,
    has_source: bool,
) -> ChatHistoryResult<bool> {
    let existing = sqlx::query(&state_sql(
        conn,
        "SELECT session_id FROM chat_sync_conversations \
         WHERE provider = ? AND account_key = ? AND provider_conversation_id = ? \
         AND org_id = ? AND owner_user_id = ?",
    ))
    .bind(provider)
    .bind(account_key)
    .bind(conversation_id)
    .bind_scope(scope)
    .fetch_optional(&mut *conn)
    .await?;
    let state = seeded_state(has_source).as_str();
    match existing {
        None => {
            sqlx::query(&state_sql(
                conn,
                "INSERT INTO chat_sync_conversations \
                 (provider, account_key, provider_conversation_id, body_state, session_id, \
                 org_id, owner_user_id) \
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
            ))
            .bind(provider)
            .bind(account_key)
            .bind(conversation_id)
            .bind(state)
            .bind(session_id)
            .bind_scope(scope)
            .execute(&mut *conn)
            .await?;
            Ok(true)
        }
        Some(row) => {
            let linked: Option<String> = row.try_get("session_id")?;
            match linked {
                Some(linked) if linked == session_id => Ok(true),
                Some(_) => {
                    tracing::warn!(
                        provider,
                        "chat history: a conversation's sync row links another session; not linking"
                    );
                    Ok(false)
                }
                None => {
                    // Listed but never read: the session (imported, or left
                    // unlinked by a merge) is its body, compared again at
                    // the next listing.
                    sqlx::query(&state_sql(
                        conn,
                        "UPDATE chat_sync_conversations SET session_id = ?, body_state = ?, \
                         fetched_remote_updated_at = NULL \
                         WHERE provider = ? AND account_key = ? AND provider_conversation_id = ? \
                         AND org_id = ? AND owner_user_id = ?",
                    ))
                    .bind(session_id)
                    .bind(state)
                    .bind(provider)
                    .bind(account_key)
                    .bind(conversation_id)
                    .bind_scope(scope)
                    .execute(&mut *conn)
                    .await?;
                    Ok(true)
                }
            }
        }
    }
}

// ===========================================================================
// Write-path resolution (spec §6.4)
// ===========================================================================

/// The stored session a write updates.
#[derive(Debug, Clone)]
pub(crate) struct ExistingSession {
    pub(crate) session_id: String,
    pub(crate) origin_kind: String,
    pub(crate) in_agent_shell: i64,
    pub(crate) incognito: i64,
    pub(crate) ahr_session_id: Option<String>,
    pub(crate) ahr_path: Option<String>,
    pub(crate) has_source: bool,
    pub(crate) content_hash: Vec<u8>,
}

/// The columns [`existing_from_row`] reads, over a `chat_sessions` table whose
/// source capture is in the column `source_column` (`encrypted_source_blob`
/// in `daemon.sqlite`; `source_frame` in the SDS3 `history.sqlite`).
fn existing_columns(source_column: &str) -> String {
    format!(
        "session_id, origin_kind, in_agent_shell, incognito, ahr_session_id, ahr_path, \
         content_hash, CASE WHEN {source_column} IS NULL THEN 0 ELSE 1 END AS has_source"
    )
}

/// The source-capture column of `daemon.sqlite`'s `chat_sessions`.
pub(crate) const SEALED_SOURCE_COLUMN: &str = "encrypted_source_blob";

/// The source-capture column of `history.sqlite`'s `chat_sessions`.
pub(crate) const PAGED_SOURCE_COLUMN: &str = "source_frame";

fn existing_from_row(row: &sqlx::any::AnyRow) -> ChatHistoryResult<ExistingSession> {
    Ok(ExistingSession {
        session_id: row.try_get("session_id")?,
        origin_kind: row.try_get("origin_kind")?,
        in_agent_shell: row.try_get("in_agent_shell")?,
        incognito: row.try_get("incognito")?,
        ahr_session_id: row.try_get("ahr_session_id")?,
        ahr_path: row.try_get("ahr_path")?,
        has_source: row.try_get::<i64, _>("has_source")? != 0,
        content_hash: row.try_get("content_hash")?,
    })
}

/// Resolve an alias to the session it names; `session_id` itself when it is
/// not a merged-away id.
pub(crate) async fn resolve_alias(
    conn: &mut AnyConnection,
    scope: &HistoryScope,
    session_id: &str,
) -> ChatHistoryResult<String> {
    let exists = sqlx::query("SELECT 1 AS one FROM chat_sessions WHERE session_id = ?")
        .bind(session_id)
        .fetch_optional(&mut *conn)
        .await?
        .is_some();
    if exists {
        return Ok(session_id.to_string());
    }
    Ok(alias_target_in(conn, scope, session_id)
        .await?
        .unwrap_or_else(|| session_id.to_string()))
}

/// What a write is about, for [`resolve_write_target`].
pub(crate) struct WriteIdentity<'a> {
    pub(crate) session_id: &'a str,
    pub(crate) provider: &'a str,
    pub(crate) profile_name: &'a str,
    pub(crate) provider_conversation_id: Option<&'a str>,
    /// The write is a chat session (not a coding session).
    pub(crate) is_chat: bool,
    /// The account the write belongs to (spec §4.1). Required for a chat
    /// session of a sync provider; the callers refuse such a write without
    /// one before they get here.
    pub(crate) account_key: Option<&'a str>,
}

/// Find the stored session a write updates (spec §6.4).
///
/// A chat session of a sync provider is matched by provider, account key and
/// conversation id (Gemini bare), ignoring the profile, after resolving an
/// alias. The account applies to every match, by id or by alias too: a row
/// of another account key is never matched, so the same profile name holding
/// different accounts on two devices never mixes their conversations. Among
/// the matching rows (two exist only before the next open merges them) the
/// session the write names is taken, then a captured one, then the smallest
/// id. Anything else keeps the earlier rule (provider, profile and
/// conversation id, or the session id).
pub(super) async fn resolve_write_target(
    conn: &mut AnyConnection,
    scope: &HistoryScope,
    write: &WriteIdentity<'_>,
) -> ChatHistoryResult<Option<ExistingSession>> {
    let target_id = if write_is_keyed(write) {
        resolve_alias(conn, scope, write.session_id).await?
    } else {
        write.session_id.to_string()
    };
    resolve_write_target_in(conn, write, &target_id, SEALED_SOURCE_COLUMN).await
}

/// Whether a write is matched by its account ([`resolve_write_target`]): a
/// chat session of a sync provider with a conversation id and an account.
pub(crate) fn write_is_keyed(write: &WriteIdentity<'_>) -> bool {
    write.provider_conversation_id.is_some()
        && write.account_key.is_some()
        && write.is_chat
        && is_sync_provider(write.provider)
}

/// [`resolve_write_target`] over the `chat_sessions` table `conn` holds, for a
/// keyed write whose session id (or the session its alias names) is
/// `target_id`. The SDS3 chat-session store calls this on `history.sqlite`,
/// whose aliases it resolves in `daemon.sqlite` first; `source_column` names
/// the table's source-capture column.
pub(crate) async fn resolve_write_target_in(
    conn: &mut AnyConnection,
    write: &WriteIdentity<'_>,
    target_id: &str,
    source_column: &str,
) -> ChatHistoryResult<Option<ExistingSession>> {
    let existing_columns = existing_columns(source_column);
    let (conversation, account_key) = match (write.provider_conversation_id, write.account_key) {
        (Some(c), Some(key)) if write.is_chat && is_sync_provider(write.provider) => (c, key),
        _ => {
            let row =
                match write.provider_conversation_id {
                    Some(conversation) => {
                        sqlx::query(&format!(
                            "SELECT {existing_columns} FROM chat_sessions \
                     WHERE (provider = ? AND profile_name = ? AND provider_conversation_id = ?) \
                     OR session_id = ? LIMIT 1"
                        ))
                        .bind(write.provider)
                        .bind(write.profile_name)
                        .bind(conversation)
                        .bind(write.session_id)
                        .fetch_optional(&mut *conn)
                        .await?
                    }
                    None => sqlx::query(&format!(
                        "SELECT {existing_columns} FROM chat_sessions WHERE session_id = ? LIMIT 1"
                    ))
                    .bind(write.session_id)
                    .fetch_optional(&mut *conn)
                    .await?,
                };
            return row.as_ref().map(existing_from_row).transpose();
        }
    };
    let bare = sync_conversation_id(write.provider, conversation);
    let rows = sqlx::query(&format!(
        "SELECT {existing_columns} FROM chat_sessions \
         WHERE account_key = ? AND ( \
               (provider = ? AND session_kind = 'chat' AND provider_conversation_id IS NOT NULL \
                AND {BARE_CONVERSATION_ID_SQL} = ?) \
            OR session_id = ?) \
         ORDER BY session_id"
    ))
    .bind(account_key)
    .bind(write.provider)
    .bind(&bare)
    .bind(target_id)
    .fetch_all(&mut *conn)
    .await?;
    let mut candidates =
        rows.iter().map(existing_from_row).collect::<ChatHistoryResult<Vec<_>>>()?;
    // The session the write names first, then a captured one, then the
    // smallest id: deterministic between opens.
    candidates.sort_by(|a, b| {
        (b.session_id == target_id)
            .cmp(&(a.session_id == target_id))
            .then(b.has_source.cmp(&a.has_source))
            .then(a.session_id.cmp(&b.session_id))
    });
    Ok(candidates.into_iter().next())
}

/// Whether a write that [`resolve_write_target`] matched to no row would
/// still collide with a stored row: one holding its `session_id`, the
/// primary key. Such a row belongs to another account (the account rule
/// refused to match it, spec §6.4), so writing the session would overwrite
/// that account's conversation. The bundle import plans such an entry as
/// skipped (`account-conflict`) and `upsert_session` refuses it, both
/// through this one check, so a dry run reports exactly what the real import
/// does. (HBR8 removed the profile-keyed unique index of `chat_sessions`,
/// which was the other way to collide.)
pub(crate) async fn unmatched_write_collides(
    conn: &mut AnyConnection,
    write: &WriteIdentity<'_>,
) -> ChatHistoryResult<bool> {
    let row = sqlx::query("SELECT 1 AS one FROM chat_sessions WHERE session_id = ? LIMIT 1")
        .bind(write.session_id)
        .fetch_optional(&mut *conn)
        .await?;
    Ok(row.is_some())
}

/// How a session write updates the sync state (spec §6.4).
pub(crate) enum SyncWriteMode<'a> {
    /// Any writer: the session gets its sync row if it has none.
    Generic,
    /// A bundle import that replaced the body: the next listing compares again.
    Import,
    /// A backfill read of a listed conversation.
    Read(&'a SyncReadWrite),
}

/// After a chat session of a sync provider was written: make the sync state
/// match (in the write's transaction). `account_key` is the session's account.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn update_sync_after_write(
    conn: &mut AnyConnection,
    scope: &HistoryScope,
    mode: &SyncWriteMode<'_>,
    provider: &str,
    conversation_id: &str,
    session_id: &str,
    account_key: &str,
    has_source: bool,
    turn_count: usize,
) -> ChatHistoryResult<()> {
    let bare = sync_conversation_id(provider, conversation_id);
    match mode {
        SyncWriteMode::Generic | SyncWriteMode::Import => {
            // The row that links the session, else the account's row of the
            // conversation, which the session now becomes the body of.
            let key = match sync_key_of_session(conn, scope, session_id).await? {
                Some((_, key, _)) => key,
                None => {
                    link_or_insert_seeded(
                        conn,
                        scope,
                        provider,
                        account_key,
                        &bare,
                        session_id,
                        has_source,
                    )
                    .await?;
                    account_key.to_string()
                }
            };
            if matches!(mode, SyncWriteMode::Import) {
                sqlx::query(&state_sql(
                    conn,
                    "UPDATE chat_sync_conversations SET fetched_remote_updated_at = NULL, \
                     body_state = CASE WHEN ? = 1 THEN 'fetched' ELSE 'stale' END \
                     WHERE session_id = ? AND provider = ? AND account_key = ? \
                     AND org_id = ? AND owner_user_id = ?",
                ))
                .bind(i64::from(has_source))
                .bind(session_id)
                .bind(provider)
                .bind(&key)
                .bind_scope(scope)
                .execute(&mut *conn)
                .await?;
            }
            Ok(())
        }
        SyncWriteMode::Read(read) => {
            // The read's row links this session, and no other row does.
            sqlx::query(&state_sql(
                conn,
                "UPDATE chat_sync_conversations SET session_id = NULL WHERE session_id = ? \
                 AND NOT (provider = ? AND account_key = ? AND provider_conversation_id = ?) \
                 AND org_id = ? AND owner_user_id = ?",
            ))
            .bind(session_id)
            .bind(&read.provider)
            .bind(&read.account_key)
            .bind(&read.conversation_id)
            .bind_scope(scope)
            .execute(&mut *conn)
            .await?;
            ensure_sync_row(
                conn,
                scope,
                &read.provider,
                &read.account_key,
                &read.conversation_id,
            )
            .await?;
            let state = if has_source {
                SyncBodyState::Fetched
            } else {
                SyncBodyState::Stale
            };
            sqlx::query(&state_sql(
                conn,
                "UPDATE chat_sync_conversations SET session_id = ?, body_state = ?, \
                 fetched_remote_updated_at = ?, fetched_at = ?, fetched_turn_count = ?, \
                 attempts = 0, last_error_status = NULL, last_error_kind = NULL, next_attempt_at = NULL \
                 WHERE provider = ? AND account_key = ? AND provider_conversation_id = ? \
                 AND org_id = ? AND owner_user_id = ?",
            ))
            .bind(session_id)
            .bind(state.as_str())
            .bind(&read.pre_read_remote_updated_at)
            .bind(canonical_now(read.read_at))
            .bind(i64::try_from(turn_count).unwrap_or(i64::MAX))
            .bind(&read.provider)
            .bind(&read.account_key)
            .bind(&read.conversation_id)
            .bind_scope(scope)
            .execute(&mut *conn)
            .await?;
            if let Some(failure) = &read.page_only {
                record_failure_in(
                    conn,
                    scope,
                    &read.provider,
                    &read.account_key,
                    &read.conversation_id,
                    failure,
                    read.read_at,
                )
                .await?;
            }
            Ok(())
        }
    }
}

/// What a backfill read of a stored session does without writing its body
/// (spec §6.4, §6.6, §5.6.1), on the sync state `state`: `None` when the
/// read writes the body, as any other write does.
///
/// - A page-scraped body never replaces one read through the endpoint
///   (§6.6 of the domain spec), not even under `--force`: the session is
///   kept, and a page-only read is still a failed attempt.
/// - An unversioned refresh (§5.6.1) replaces the body only when its
///   content changed; otherwise only `fetched_at` moves. That holds for a
///   captured read too (Gemini's `hNvQHb`); only a read that would add a
///   capture to a row without one is written.
///
/// `payload_hash` is the store's `content_hash` of the request's payload,
/// compared with the stored session's.
pub(crate) async fn read_without_write_in(
    state: &mut AnyConnection,
    scope: &HistoryScope,
    mode: &SyncWriteMode<'_>,
    existing: &ExistingSession,
    req: &super::UpsertChatSessionRequest,
    payload_hash: &[u8],
) -> ChatHistoryResult<Option<SyncReadStored>> {
    let SyncWriteMode::Read(read) = mode else {
        return Ok(None);
    };
    if req.source.is_none() && existing.has_source {
        if let Some(failure) = &read.page_only {
            record_failure_in(
                state,
                scope,
                &read.provider,
                &read.account_key,
                &read.conversation_id,
                failure,
                read.read_at,
            )
            .await?;
        }
        return Ok(Some(SyncReadStored::KeptCaptured {
            session_id: existing.session_id.clone(),
        }));
    }
    if read.pre_read_remote_updated_at.is_none()
        && existing.content_hash == payload_hash
        && (existing.has_source || req.source.is_none())
    {
        update_sync_after_write(
            state,
            scope,
            mode,
            &req.provider,
            req.provider_conversation_id.as_deref().unwrap_or_default(),
            &existing.session_id,
            &read.account_key,
            existing.has_source,
            req.payload.turns.len(),
        )
        .await?;
        return Ok(Some(SyncReadStored::Unchanged {
            session_id: existing.session_id.clone(),
        }));
    }
    Ok(None)
}

/// Make sure a sync row exists for the key (a read of a row the listing
/// committed always finds one; this covers a row deleted since).
async fn ensure_sync_row(
    conn: &mut AnyConnection,
    scope: &HistoryScope,
    provider: &str,
    account_key: &str,
    conversation_id: &str,
) -> ChatHistoryResult<()> {
    sqlx::query(&state_sql(
        conn,
        "INSERT INTO chat_sync_conversations (provider, account_key, provider_conversation_id, body_state, \
         org_id, owner_user_id) \
         VALUES (?, ?, ?, 'discovered', ?, ?) \
         ON CONFLICT(provider, account_key, provider_conversation_id) DO NOTHING",
    ))
    .bind(provider)
    .bind(account_key)
    .bind(conversation_id)
    .bind_scope(scope)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// The columns of one sync row the store logic needs.
#[derive(Debug, Clone)]
pub(super) struct SyncRow {
    pub(super) remote_updated_at: Option<String>,
    pub(super) remote_archived: bool,
    pub(super) body_state: SyncBodyState,
    pub(super) fetched_remote_updated_at: Option<String>,
    pub(super) session_id: Option<String>,
}

pub(super) async fn load_sync_row(
    conn: &mut AnyConnection,
    scope: &HistoryScope,
    provider: &str,
    account_key: &str,
    conversation_id: &str,
) -> ChatHistoryResult<Option<SyncRow>> {
    let row = sqlx::query(&state_sql(
        conn,
        "SELECT remote_updated_at, remote_archived, body_state, fetched_remote_updated_at, session_id \
         FROM chat_sync_conversations WHERE provider = ? AND account_key = ? AND provider_conversation_id = ? \
         AND org_id = ? AND owner_user_id = ?",
    ))
    .bind(provider)
    .bind(account_key)
    .bind(conversation_id)
    .bind_scope(scope)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let state: String = row.try_get("body_state")?;
    Ok(Some(SyncRow {
        remote_updated_at: row.try_get("remote_updated_at")?,
        remote_archived: row.try_get::<i64, _>("remote_archived")? != 0,
        body_state: SyncBodyState::parse(&state).unwrap_or(SyncBodyState::Discovered),
        fetched_remote_updated_at: row.try_get("fetched_remote_updated_at")?,
        session_id: row.try_get("session_id")?,
    }))
}

/// Record one failed read (spec §5.5).
pub(crate) async fn record_failure_in(
    conn: &mut AnyConnection,
    scope: &HistoryScope,
    provider: &str,
    account_key: &str,
    conversation_id: &str,
    failure: &SyncReadFailure,
    now: DateTime<Utc>,
) -> ChatHistoryResult<()> {
    let row = sqlx::query(&state_sql(
        conn,
        "SELECT attempts FROM chat_sync_conversations \
         WHERE provider = ? AND account_key = ? AND provider_conversation_id = ? \
         AND org_id = ? AND owner_user_id = ?",
    ))
    .bind(provider)
    .bind(account_key)
    .bind(conversation_id)
    .bind_scope(scope)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(row) = row else {
        return Ok(());
    };
    let attempts: i64 = row.try_get("attempts")?;
    let (attempts, next, state) = if failure.kind.is_retryable() {
        (
            attempts,
            now + Duration::seconds(RETRYABLE_RETRY_SECS),
            SyncBodyState::Failed,
        )
    } else {
        let attempts = attempts + 1;
        let state = if attempts >= MAX_READ_ATTEMPTS {
            SyncBodyState::Unreadable
        } else {
            SyncBodyState::Failed
        };
        (
            attempts,
            now + Duration::seconds(final_backoff_secs(attempts)),
            state,
        )
    };
    sqlx::query(&state_sql(
        conn,
        "UPDATE chat_sync_conversations SET body_state = ?, attempts = ?, last_error_status = ?, \
         last_error_kind = ?, next_attempt_at = ? \
         WHERE provider = ? AND account_key = ? AND provider_conversation_id = ? \
         AND org_id = ? AND owner_user_id = ?",
    ))
    .bind(state.as_str())
    .bind(attempts)
    .bind(i64::from(failure.status))
    .bind(failure.kind.as_str())
    .bind(canonical_now(next))
    .bind(provider)
    .bind(account_key)
    .bind(conversation_id)
    .bind_scope(scope)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// `min(30 days, 1 h × 4^(attempts−1))` (spec §5.5).
pub fn final_backoff_secs(attempts: i64) -> i64 {
    let exponent = u32::try_from(attempts.saturating_sub(1).clamp(0, 16)).unwrap_or(16);
    3600i64.saturating_mul(4i64.saturating_pow(exponent)).min(MAX_BACKOFF_SECS)
}

// ===========================================================================
// Accounts (spec §4.1, §4.1.3)
// ===========================================================================

/// Record the account a sweep's provider session reported, in the
/// transaction of the sweep's first listing page (spec §4.1.3): create its
/// `chat_accounts` row on its first sweep, and make the label follow the
/// reported email. A new email sets `email` and `email_reported_at` and
/// rewrites every `chat_sessions.account_email` of the account (one
/// plaintext `UPDATE`; no payload is opened or sealed again); the same email
/// moves only `email_reported_at`; no email changes nothing.
pub(super) async fn record_account_sighting_in(
    conn: &mut AnyConnection,
    records: &mut RecordConn<'_>,
    scope: &HistoryScope,
    provider: &str,
    account_key: &str,
    sighting: &AccountSighting<'_>,
    now: DateTime<Utc>,
) -> ChatHistoryResult<()> {
    if !is_valid_provider_account_id(provider, sighting.provider_account_id)
        || account_key != account_key_for_id(sighting.provider_account_id)
    {
        return Err(super::ChatHistoryError::InvalidArgument(format!(
            "account key {account_key} is not the key of a valid {provider} account id"
        )));
    }
    let at = canonical_now(now);
    sqlx::query(&state_sql(
        conn,
        "INSERT INTO chat_accounts (provider, account_key, provider_account_id, first_seen_at, \
         org_id, owner_user_id) \
         VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT(provider, account_key) DO NOTHING",
    ))
    .bind(provider)
    .bind(account_key)
    .bind(sighting.provider_account_id)
    .bind(&at)
    .bind_scope(scope)
    .execute(&mut *conn)
    .await?;
    let Some(email) = normalized_email(sighting.email) else {
        return Ok(());
    };
    let stored: Option<String> = sqlx::query(&state_sql(
        conn,
        "SELECT email FROM chat_accounts WHERE provider = ? AND account_key = ? \
         AND org_id = ? AND owner_user_id = ?",
    ))
    .bind(provider)
    .bind(account_key)
    .bind_scope(scope)
    .fetch_one(&mut *conn)
    .await?
    .try_get("email")?;
    sqlx::query(&state_sql(
        conn,
        "UPDATE chat_accounts SET email = ?, email_reported_at = ? \
         WHERE provider = ? AND account_key = ? AND org_id = ? AND owner_user_id = ?",
    ))
    .bind(&email)
    .bind(&at)
    .bind(provider)
    .bind(account_key)
    .bind_scope(scope)
    .execute(&mut *conn)
    .await?;
    if stored.as_deref() != Some(email.as_str()) {
        rewrite_account_labels(records, conn, provider, account_key, &email).await?;
    }
    Ok(())
}

/// Make sure `account_key` of `provider` has its `chat_accounts` row, before
/// a session of the account is written (spec §6.4: a session the import or
/// `upsert_session` inserts gets its account's row when there is none), and
/// return the account's label. A new row takes `label` (lowercased); a
/// stored row keeps its own label. An `archived:<n>` key makes an archive
/// row (spec §4.1.4), which only a bundle carrying such an account creates
/// outside the one-time migration.
pub(crate) async fn ensure_account_row_in(
    conn: &mut AnyConnection,
    scope: &HistoryScope,
    provider: &str,
    account_key: &str,
    label: Option<&str>,
    now: DateTime<Utc>,
) -> ChatHistoryResult<Option<String>> {
    if !is_valid_account_key(provider, account_key) {
        return Err(super::ChatHistoryError::InvalidArgument(format!(
            "{account_key:?} is not an account key of {provider} (spec §4.1: `id:<provider account id>` or `archived:<n>`)"
        )));
    }
    let at = canonical_now(now);
    let label = normalized_email(label);
    let archived = is_archived_account_key(account_key);
    sqlx::query(&state_sql(
        conn,
        "INSERT INTO chat_accounts (provider, account_key, provider_account_id, email, first_seen_at, archived_at, \
         org_id, owner_user_id) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(provider, account_key) DO NOTHING",
    ))
    .bind(provider)
    .bind(account_key)
    .bind(provider_account_id_of_key(account_key))
    .bind(&label)
    .bind(&at)
    .bind(archived.then_some(at.as_str()))
    .bind_scope(scope)
    .execute(&mut *conn)
    .await?;
    Ok(sqlx::query(&state_sql(
        conn,
        "SELECT email FROM chat_accounts WHERE provider = ? AND account_key = ? \
         AND org_id = ? AND owner_user_id = ?",
    ))
    .bind(provider)
    .bind(account_key)
    .bind_scope(scope)
    .fetch_one(&mut *conn)
    .await?
    .try_get("email")?)
}

// ===========================================================================
// Store API
// ===========================================================================

/// The `chat_sync_accounts` columns, for [`SyncAccountState`].
const ACCOUNT_COLUMNS: &str = "provider, account_key, account_context, watermark, \
     archived_watermark, last_listing_started_at, last_listing_completed_at, \
     last_complete_listing_count, listing_trusted";

fn account_state_from_row(row: &sqlx::any::AnyRow) -> ChatHistoryResult<SyncAccountState> {
    Ok(SyncAccountState {
        provider: row.try_get("provider")?,
        account_key: row.try_get("account_key")?,
        account_context: row.try_get("account_context")?,
        watermark: row.try_get("watermark")?,
        archived_watermark: row.try_get("archived_watermark")?,
        last_listing_started_at: row.try_get("last_listing_started_at")?,
        last_listing_completed_at: row.try_get("last_listing_completed_at")?,
        last_complete_listing_count: row
            .try_get::<Option<i64>, _>("last_complete_listing_count")?
            .map(|n| u64::try_from(n).unwrap_or(0)),
        listing_trusted: row.try_get::<i64, _>("listing_trusted")? != 0,
    })
}

impl EncryptedChatHistoryStore {
    /// What the duplicate merge and the seeding did when this store was opened.
    pub fn open_report(&self) -> &OpenMaintenanceReport {
        self.open_report.as_ref()
    }

    /// The session a merged-away id now names (spec §6.3 aliases).
    pub async fn resolve_session_alias(
        &self,
        session_id: &str,
    ) -> ChatHistoryResult<Option<String>> {
        let mut conn = self.pool.acquire().await?;
        alias_target_in(&mut conn, &self.scope, session_id).await
    }

    pub(super) fn envelope_key(
        &self,
        provider: &str,
        account_key: &str,
        conversation_id: &str,
    ) -> super::SymmetricKey {
        let info = format!("{provider}|{account_key}|{conversation_id}");
        let bytes = ah_vault_crypto::hkdf_util::hkdf_sha256::<{ super::KEY_LEN }>(
            ENVELOPE_KEY_DOMAIN,
            self.keys.payload_aead_key().as_bytes(),
            info.as_bytes(),
        )
        .expect("32-byte HKDF with non-empty info label cannot fail");
        super::SymmetricKey::from_bytes(bytes)
    }

    /// Seal a listed conversation's `{ title, model }` (spec §4.2).
    pub(crate) fn seal_envelope(
        &self,
        provider: &str,
        account_key: &str,
        conversation_id: &str,
        item: &EnvelopeInput,
    ) -> ChatHistoryResult<Vec<u8>> {
        let plain = serde_json::to_vec(&SealedEnvelope {
            title: item.title.clone(),
            model: item.model.clone(),
        })?;
        let key = self.envelope_key(provider, account_key, conversation_id);
        let aad = envelope_aad(provider, account_key, conversation_id);
        Ok(compress_and_encrypt_bytes(ChatAeadCipher::Aes256Gcm, &key, &plain, &aad)?.0)
    }

    /// Open a stored envelope (`None` for a row no listing has named yet).
    pub async fn sync_envelope_title(
        &self,
        provider: &str,
        account_key: &str,
        conversation_id: &str,
    ) -> ChatHistoryResult<Option<String>> {
        let mut conn = self.pool.acquire().await?;
        let Some(blob) = envelope_blob_in(
            &mut conn,
            &self.scope,
            provider,
            account_key,
            conversation_id,
        )
        .await?
        else {
            return Ok(None);
        };
        let key = self.envelope_key(provider, account_key, conversation_id);
        let plain = decrypt_and_decompress_bytes(
            &key,
            &blob,
            &envelope_aad(provider, account_key, conversation_id),
        )?;
        let envelope: SealedEnvelope = serde_json::from_slice(&plain)?;
        Ok(envelope.title)
    }

    /// Commit one listing page (spec §5.1), comparing every item with the
    /// store before writing anything. One transaction: a throttle stop or a
    /// kill after it keeps the page.
    pub async fn apply_envelope_page(
        &self,
        page: &EnvelopePage<'_>,
    ) -> ChatHistoryResult<PageComparison> {
        // Seal outside the write lock; the key does not depend on the store.
        let mut sealed = Vec::with_capacity(page.items.len());
        for item in page.items {
            let id = sync_conversation_id(page.provider, &item.id);
            sealed.push(self.seal_envelope(page.provider, page.account_key, &id, item)?);
        }
        let mut tx = ImmediateTx::begin(&self.pool).await?;
        let result = apply_page_in(
            tx.conn(),
            &mut RecordConn::SameAsState,
            &self.scope,
            page,
            &sealed,
        )
        .await;
        tx.finish(result).await
    }

    /// The listing state of one account context.
    pub async fn get_sync_account_state(
        &self,
        provider: &str,
        account_key: &str,
        account_context: &str,
    ) -> ChatHistoryResult<Option<SyncAccountState>> {
        let mut conn = self.pool.acquire().await?;
        get_sync_account_state_in(
            &mut conn,
            &self.scope,
            provider,
            account_key,
            account_context,
        )
        .await
    }

    /// Every account context's listing state.
    pub async fn list_sync_account_states(&self) -> ChatHistoryResult<Vec<SyncAccountState>> {
        let mut conn = self.pool.acquire().await?;
        list_sync_account_states_in(&mut conn, &self.scope).await
    }

    /// A listing of the account context started (spec §4.2
    /// `last_listing_started_at`).
    pub async fn record_sync_listing_started(
        &self,
        provider: &str,
        account_key: &str,
        account_context: &str,
        started_at: DateTime<Utc>,
    ) -> ChatHistoryResult<()> {
        let mut conn = self.pool.acquire().await?;
        record_sync_listing_started_in(
            &mut conn,
            &self.scope,
            provider,
            account_key,
            account_context,
            started_at,
        )
        .await
    }

    /// An order violation (spec §5.3): the early stop is not trusted until a
    /// complete, ordered listing.
    pub async fn record_sync_listing_untrusted(
        &self,
        provider: &str,
        account_key: &str,
        account_context: &str,
    ) -> ChatHistoryResult<()> {
        let mut conn = self.pool.acquire().await?;
        record_sync_listing_untrusted_in(
            &mut conn,
            &self.scope,
            provider,
            account_key,
            account_context,
        )
        .await
    }

    /// A listing that ended cleanly moves the watermark (spec §5.2): `archived`
    /// selects the ChatGPT archived listing's own watermark.
    pub async fn record_sync_watermark(
        &self,
        provider: &str,
        account_key: &str,
        account_context: &str,
        archived: bool,
        watermark: &str,
    ) -> ChatHistoryResult<()> {
        let mut conn = self.pool.acquire().await?;
        record_sync_watermark_in(
            &mut conn,
            &self.scope,
            provider,
            account_key,
            account_context,
            archived,
            watermark,
        )
        .await
    }

    /// Record a complete listing and mark what it did not name gone (spec §5.4).
    pub async fn record_complete_listing(
        &self,
        listing: &CompleteListing<'_>,
    ) -> ChatHistoryResult<GoneOutcome> {
        let mut tx = ImmediateTx::begin(&self.pool).await?;
        let result = complete_listing_in(tx.conn(), &self.scope, listing).await;
        tx.finish(result).await
    }

    /// The body-fetch queue of one account for one profile (spec §5.5):
    /// `discovered` newest first, then `stale` newest first, then `failed`
    /// rows due, oldest `next_attempt_at` first. Gone rows and rows this
    /// profile has never listed are left out.
    pub async fn sync_fetch_queue(
        &self,
        provider: &str,
        account_key: &str,
        profile_name: &str,
        options: &SyncQueueOptions,
    ) -> ChatHistoryResult<Vec<SyncQueueItem>> {
        let mut conn = self.pool.acquire().await?;
        sync_fetch_queue_in(
            &mut conn,
            &self.scope,
            provider,
            account_key,
            profile_name,
            options,
        )
        .await
    }

    /// Write a successful read: the session (through the same resolution as
    /// [`Self::upsert_session`]) and the sync row, in one transaction
    /// (invariant 4). A page-scraped body is never stored over a captured
    /// session.
    pub async fn store_sync_read(
        &self,
        req: &super::UpsertChatSessionRequest,
        read: &SyncReadWrite,
    ) -> ChatHistoryResult<SyncReadStored> {
        self.upsert_session_with(req, SyncWriteMode::Read(read)).await
    }

    /// A read that succeeded with zero turns (spec §4.3 `empty`).
    pub async fn record_sync_empty(
        &self,
        provider: &str,
        account_key: &str,
        conversation_id: &str,
        pre_read_remote_updated_at: Option<&str>,
        read_at: DateTime<Utc>,
    ) -> ChatHistoryResult<()> {
        let mut tx = ImmediateTx::begin(&self.pool).await?;
        let result = record_sync_empty_in(
            tx.conn(),
            &self.scope,
            provider,
            account_key,
            conversation_id,
            pre_read_remote_updated_at,
            read_at,
        )
        .await;
        tx.finish(result).await
    }

    /// A failed read (spec §5.5): a final status counts toward `unreadable`
    /// with backoff; a retryable one waits 15 minutes.
    pub async fn record_sync_failure(
        &self,
        provider: &str,
        account_key: &str,
        conversation_id: &str,
        failure: &SyncReadFailure,
        now: DateTime<Utc>,
    ) -> ChatHistoryResult<()> {
        let mut tx = ImmediateTx::begin(&self.pool).await?;
        let result = record_failure_in(
            tx.conn(),
            &self.scope,
            provider,
            account_key,
            conversation_id,
            failure,
            now,
        )
        .await;
        tx.finish(result).await
    }

    /// The throttle window of an account (spec §4.2 "Throttle state").
    pub async fn get_account_throttle(
        &self,
        provider: &str,
        account_key: &str,
    ) -> ChatHistoryResult<super::BackfillSweepState> {
        let mut conn = self.pool.acquire().await?;
        get_account_throttle_in(&mut conn, &self.scope, provider, account_key).await
    }

    /// Record an account's sweep outcome and throttle window.
    pub async fn record_account_throttle(
        &self,
        provider: &str,
        account_key: &str,
        state: &super::BackfillSweepState,
        now: DateTime<Utc>,
    ) -> ChatHistoryResult<()> {
        let mut conn = self.pool.acquire().await?;
        record_account_throttle_in(&mut conn, &self.scope, provider, account_key, state, now).await
    }

    /// The per-(provider, account, context) blocks of `ah chat-history
    /// status` (spec §7), computed from the store.
    pub async fn sync_status(&self) -> ChatHistoryResult<Vec<SyncStatusBlock>> {
        let mut conn = self.pool.acquire().await?;
        sync_status_in(&mut conn, &self.scope).await
    }
}

// ===========================================================================
// The sync state's statements, on the connection of either backend
// ===========================================================================
//
// Each operation of the sync state is one function over a connection (an
// open transaction where it writes more than one statement), so the SDS8
// store, the SDS3 store and a single-owner hub's PostgreSQL content store run
// the same code (`specs/Encrypted-Chat-History-Database.md`, "A single-owner
// hub on PostgreSQL serves them"). Every statement goes through
// [`state_sql`].

/// The session `session_id`'s alias names, if it is a merged-away id.
pub(crate) async fn alias_target_in(
    conn: &mut AnyConnection,
    scope: &HistoryScope,
    session_id: &str,
) -> ChatHistoryResult<Option<String>> {
    let row = sqlx::query(&state_sql(
        conn,
        "SELECT session_id FROM chat_session_aliases WHERE old_session_id = ? \
         AND org_id = ? AND owner_user_id = ?",
    ))
    .bind(session_id)
    .bind_scope(scope)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(match row {
        Some(row) => Some(row.try_get("session_id")?),
        None => None,
    })
}

/// The stored envelope of a sync row, sealed or framed as its store keeps
/// it (`None` for a row no listing has named yet).
pub(crate) async fn envelope_blob_in(
    conn: &mut AnyConnection,
    scope: &HistoryScope,
    provider: &str,
    account_key: &str,
    conversation_id: &str,
) -> ChatHistoryResult<Option<Vec<u8>>> {
    let row = sqlx::query(&state_sql(
        conn,
        "SELECT encrypted_envelope_blob FROM chat_sync_conversations \
         WHERE provider = ? AND account_key = ? AND provider_conversation_id = ? \
         AND org_id = ? AND owner_user_id = ?",
    ))
    .bind(provider)
    .bind(account_key)
    .bind(conversation_id)
    .bind_scope(scope)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(row
        .map(|r| r.try_get::<Option<Vec<u8>>, _>("encrypted_envelope_blob"))
        .transpose()?
        .flatten())
}

/// A listed conversation's `{ title, model }` as the `AHZ1` frame a store
/// without keys keeps (a single-owner hub on PostgreSQL, where nothing is
/// sealed: the spec's "At rest").
pub(crate) fn frame_envelope(item: &EnvelopeInput) -> ChatHistoryResult<Vec<u8>> {
    let plain = serde_json::to_vec(&SealedEnvelope {
        title: item.title.clone(),
        model: item.model.clone(),
    })?;
    Ok(super::compress_framed(&plain)?.0)
}

/// The title of an envelope [`frame_envelope`] framed.
pub(crate) fn framed_envelope_title(blob: &[u8]) -> ChatHistoryResult<Option<String>> {
    let envelope: SealedEnvelope = serde_json::from_slice(&super::decompress_framed(blob)?)?;
    Ok(envelope.title)
}

pub(crate) async fn get_sync_account_state_in(
    conn: &mut AnyConnection,
    scope: &HistoryScope,
    provider: &str,
    account_key: &str,
    account_context: &str,
) -> ChatHistoryResult<Option<SyncAccountState>> {
    let row = sqlx::query(&state_sql(
        conn,
        &format!(
            "SELECT {ACCOUNT_COLUMNS} FROM chat_sync_accounts \
             WHERE provider = ? AND account_key = ? AND account_context = ? \
             AND org_id = ? AND owner_user_id = ?"
        ),
    ))
    .bind(provider)
    .bind(account_key)
    .bind(account_context)
    .bind_scope(scope)
    .fetch_optional(&mut *conn)
    .await?;
    row.as_ref().map(account_state_from_row).transpose()
}

pub(crate) async fn list_sync_account_states_in(
    conn: &mut AnyConnection,
    scope: &HistoryScope,
) -> ChatHistoryResult<Vec<SyncAccountState>> {
    let rows = sqlx::query(&state_sql(
        conn,
        &format!(
            "SELECT {ACCOUNT_COLUMNS} FROM chat_sync_accounts \
             WHERE org_id = ? AND owner_user_id = ? \
             ORDER BY provider, account_key, account_context"
        ),
    ))
    .bind_scope(scope)
    .fetch_all(&mut *conn)
    .await?;
    let mut states =
        rows.iter().map(account_state_from_row).collect::<ChatHistoryResult<Vec<_>>>()?;
    // In byte order on both backends (PostgreSQL's `ORDER BY` follows the
    // database's collation).
    states.sort_by(|a, b| {
        (&a.provider, &a.account_key, &a.account_context).cmp(&(
            &b.provider,
            &b.account_key,
            &b.account_context,
        ))
    });
    Ok(states)
}

pub(crate) async fn record_sync_listing_started_in(
    conn: &mut AnyConnection,
    scope: &HistoryScope,
    provider: &str,
    account_key: &str,
    account_context: &str,
    started_at: DateTime<Utc>,
) -> ChatHistoryResult<()> {
    sqlx::query(&state_sql(
        conn,
        "INSERT INTO chat_sync_accounts (provider, account_key, account_context, \
         last_listing_started_at, org_id, owner_user_id) VALUES (?, ?, ?, ?, ?, ?) \
         ON CONFLICT(provider, account_key, account_context) DO UPDATE SET \
         last_listing_started_at = excluded.last_listing_started_at",
    ))
    .bind(provider)
    .bind(account_key)
    .bind(account_context)
    .bind(canonical_now(started_at))
    .bind_scope(scope)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

pub(crate) async fn record_sync_listing_untrusted_in(
    conn: &mut AnyConnection,
    scope: &HistoryScope,
    provider: &str,
    account_key: &str,
    account_context: &str,
) -> ChatHistoryResult<()> {
    sqlx::query(&state_sql(
        conn,
        "INSERT INTO chat_sync_accounts (provider, account_key, account_context, listing_trusted, \
         org_id, owner_user_id) \
         VALUES (?, ?, ?, 0, ?, ?) ON CONFLICT(provider, account_key, account_context) DO UPDATE SET \
         listing_trusted = 0",
    ))
    .bind(provider)
    .bind(account_key)
    .bind(account_context)
    .bind_scope(scope)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

pub(crate) async fn record_sync_watermark_in(
    conn: &mut AnyConnection,
    scope: &HistoryScope,
    provider: &str,
    account_key: &str,
    account_context: &str,
    archived: bool,
    watermark: &str,
) -> ChatHistoryResult<()> {
    let column = if archived {
        "archived_watermark"
    } else {
        "watermark"
    };
    sqlx::query(&state_sql(
        conn,
        &format!(
            "INSERT INTO chat_sync_accounts (provider, account_key, account_context, {column}, \
             org_id, owner_user_id) \
             VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT(provider, account_key, account_context) DO UPDATE SET \
             {column} = excluded.{column}"
        ),
    ))
    .bind(provider)
    .bind(account_key)
    .bind(account_context)
    .bind(watermark)
    .bind_scope(scope)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

pub(crate) async fn sync_fetch_queue_in(
    conn: &mut AnyConnection,
    scope: &HistoryScope,
    provider: &str,
    account_key: &str,
    profile_name: &str,
    options: &SyncQueueOptions,
) -> ChatHistoryResult<Vec<SyncQueueItem>> {
    let listings = sqlx::query(&state_sql(
        conn,
        "SELECT provider_conversation_id, account_context, context_rank FROM chat_sync_listings \
         WHERE provider = ? AND account_key = ? AND profile_name = ? \
         AND org_id = ? AND owner_user_id = ?",
    ))
    .bind(provider)
    .bind(account_key)
    .bind(profile_name)
    .bind_scope(scope)
    .fetch_all(&mut *conn)
    .await?;
    // Ordered here, not by the statement: PostgreSQL orders text by the
    // database's collation, SQLite by its bytes, and the contexts must come
    // in the same order from both.
    let mut listed: Vec<(String, i64, String)> = Vec::with_capacity(listings.len());
    for row in &listings {
        listed.push((
            row.try_get("provider_conversation_id")?,
            row.try_get("context_rank")?,
            row.try_get("account_context")?,
        ));
    }
    listed.sort();
    let mut contexts: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (id, _, context) in listed {
        contexts.entry(id).or_default().push(context);
    }
    let rows = sqlx::query(&state_sql(
        conn,
        "SELECT provider_conversation_id, remote_updated_at, body_state, session_id, \
         next_attempt_at, fetched_at FROM chat_sync_conversations \
         WHERE provider = ? AND account_key = ? AND gone_at IS NULL \
         AND org_id = ? AND owner_user_id = ?",
    ))
    .bind(provider)
    .bind(account_key)
    .bind_scope(scope)
    .fetch_all(&mut *conn)
    .await?;
    let now = canonical_now(options.now);
    let refresh_before = canonical_now(options.now - options.unversioned_refresh);
    // (tier, sort key, item)
    let mut tiers: Vec<(u8, String, bool, SyncQueueItem)> = Vec::new();
    for row in &rows {
        let id: String = row.try_get("provider_conversation_id")?;
        let Some(item_contexts) = contexts.get(&id) else {
            continue;
        };
        let state: String = row.try_get("body_state")?;
        let Some(state) = SyncBodyState::parse(&state) else {
            continue;
        };
        let remote: Option<String> = row.try_get("remote_updated_at")?;
        let next_attempt: Option<String> = row.try_get("next_attempt_at")?;
        let fetched_at: Option<String> = row.try_get("fetched_at")?;
        let unversioned_due = remote.is_none()
            && fetched_at.as_deref().is_some_and(|at| at < refresh_before.as_str());
        let tier = match state {
            SyncBodyState::Discovered => Some(1),
            SyncBodyState::Stale => Some(2),
            SyncBodyState::Fetched | SyncBodyState::Empty if options.force || unversioned_due => {
                Some(2)
            }
            SyncBodyState::Unreadable if options.retry_unreadable => Some(2),
            SyncBodyState::Failed
                if next_attempt.as_deref().is_none_or(|at| at <= now.as_str()) =>
            {
                Some(3)
            }
            _ => None,
        };
        let Some(tier) = tier else {
            continue;
        };
        let (key, missing) = if tier == 3 {
            (next_attempt.clone().unwrap_or_default(), false)
        } else {
            (remote.clone().unwrap_or_default(), remote.is_none())
        };
        tiers.push((
            tier,
            key,
            missing,
            SyncQueueItem {
                conversation_id: id.clone(),
                remote_updated_at: remote,
                body_state: state,
                session_id: row.try_get("session_id")?,
                contexts: item_contexts.clone(),
            },
        ));
    }
    tiers.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| {
                if a.0 == 3 {
                    a.1.cmp(&b.1)
                } else {
                    // Newest first, rows without a time last.
                    a.2.cmp(&b.2).then(b.1.cmp(&a.1))
                }
            })
            .then(a.3.conversation_id.cmp(&b.3.conversation_id))
    });
    Ok(tiers.into_iter().map(|t| t.3).collect())
}

pub(crate) async fn record_sync_empty_in(
    conn: &mut AnyConnection,
    scope: &HistoryScope,
    provider: &str,
    account_key: &str,
    conversation_id: &str,
    pre_read_remote_updated_at: Option<&str>,
    read_at: DateTime<Utc>,
) -> ChatHistoryResult<()> {
    ensure_sync_row(conn, scope, provider, account_key, conversation_id).await?;
    sqlx::query(&state_sql(
        conn,
        "UPDATE chat_sync_conversations SET body_state = 'empty', fetched_remote_updated_at = ?, \
         fetched_at = ?, fetched_turn_count = 0, attempts = 0, last_error_status = NULL, \
         last_error_kind = NULL, next_attempt_at = NULL \
         WHERE provider = ? AND account_key = ? AND provider_conversation_id = ? \
         AND org_id = ? AND owner_user_id = ?",
    ))
    .bind(pre_read_remote_updated_at)
    .bind(canonical_now(read_at))
    .bind(provider)
    .bind(account_key)
    .bind(conversation_id)
    .bind_scope(scope)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

pub(crate) async fn get_account_throttle_in(
    conn: &mut AnyConnection,
    scope: &HistoryScope,
    provider: &str,
    account_key: &str,
) -> ChatHistoryResult<super::BackfillSweepState> {
    let row = sqlx::query(&state_sql(
        conn,
        "SELECT throttled_until, last_outcome, deferred_count FROM chat_sync_account_throttle \
         WHERE provider = ? AND account_key = ? AND org_id = ? AND owner_user_id = ?",
    ))
    .bind(provider)
    .bind(account_key)
    .bind_scope(scope)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(row) = row else {
        return Ok(super::BackfillSweepState::default());
    };
    Ok(super::BackfillSweepState {
        throttled_until: row.try_get("throttled_until")?,
        last_outcome: row.try_get("last_outcome")?,
        deferred_count: u64::try_from(row.try_get::<i64, _>("deferred_count")?).unwrap_or(0),
    })
}

pub(crate) async fn record_account_throttle_in(
    conn: &mut AnyConnection,
    scope: &HistoryScope,
    provider: &str,
    account_key: &str,
    state: &super::BackfillSweepState,
    now: DateTime<Utc>,
) -> ChatHistoryResult<()> {
    sqlx::query(&state_sql(
        conn,
        "INSERT INTO chat_sync_account_throttle \
         (provider, account_key, throttled_until, last_outcome, deferred_count, updated_at, \
         org_id, owner_user_id) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(provider, account_key) DO UPDATE SET \
         throttled_until = excluded.throttled_until, last_outcome = excluded.last_outcome, \
         deferred_count = excluded.deferred_count, updated_at = excluded.updated_at",
    ))
    .bind(provider)
    .bind(account_key)
    .bind(&state.throttled_until)
    .bind(&state.last_outcome)
    .bind(i64::try_from(state.deferred_count).unwrap_or(i64::MAX))
    .bind(canonical_now(now))
    .bind_scope(scope)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

pub(crate) async fn sync_status_in(
    conn: &mut AnyConnection,
    scope: &HistoryScope,
) -> ChatHistoryResult<Vec<SyncStatusBlock>> {
    let rows = sqlx::query(&state_sql(
        conn,
        "SELECT c.provider AS provider, c.account_key AS account_key, l.account_context AS account_context, \
         c.provider_conversation_id AS conversation_id, c.body_state AS body_state, \
         c.gone_at AS gone_at, c.next_attempt_at AS next_attempt_at, a.email AS account_email \
         FROM chat_sync_conversations c LEFT JOIN chat_sync_listings l \
         ON l.provider = c.provider AND l.account_key = c.account_key \
         AND l.provider_conversation_id = c.provider_conversation_id \
         AND l.org_id = c.org_id AND l.owner_user_id = c.owner_user_id \
         LEFT JOIN chat_accounts a ON a.provider = c.provider AND a.account_key = c.account_key \
         AND a.org_id = c.org_id AND a.owner_user_id = c.owner_user_id \
         WHERE c.org_id = ? AND c.owner_user_id = ?",
    ))
    .bind_scope(scope)
    .fetch_all(&mut *conn)
    .await?;
    let accounts = list_sync_account_states_in(conn, scope).await?;
    // Per (provider, account, context): the ids counted so far, and the block.
    type BlockKey = (String, String, Option<String>);
    let mut blocks: BTreeMap<BlockKey, (BTreeSet<String>, SyncStatusBlock)> = BTreeMap::new();
    for row in &rows {
        let provider: String = row.try_get("provider")?;
        let account: String = row.try_get("account_key")?;
        let context: Option<String> = row.try_get("account_context")?;
        let id: String = row.try_get("conversation_id")?;
        let state: String = row.try_get("body_state")?;
        let gone: Option<String> = row.try_get("gone_at")?;
        let next: Option<String> = row.try_get("next_attempt_at")?;
        let label: Option<String> = row.try_get("account_email")?;
        let key = (provider.clone(), account.clone(), context.clone());
        let (seen, block) = blocks.entry(key).or_insert_with(|| {
            let state_row = context.as_deref().and_then(|ctx| {
                accounts.iter().find(|a| {
                    a.provider == provider && a.account_key == account && a.account_context == ctx
                })
            });
            (
                BTreeSet::new(),
                SyncStatusBlock {
                    provider: provider.clone(),
                    account: account.clone(),
                    account_email: label.clone(),
                    account_context: context.clone(),
                    listed: 0,
                    by_state: SyncBodyState::ALL
                        .iter()
                        .map(|s| (s.as_str().to_string(), 0))
                        .collect(),
                    gone: 0,
                    last_complete_listing_at: state_row
                        .and_then(|s| s.last_listing_completed_at.clone()),
                    listing_trusted: state_row.map(|s| s.listing_trusted),
                    next_attempt_at: None,
                },
            )
        });
        if !seen.insert(id) {
            continue;
        }
        if gone.is_some() {
            block.gone += 1;
            continue;
        }
        block.listed += 1;
        *block.by_state.entry(state.clone()).or_insert(0) += 1;
        if state == SyncBodyState::Failed.as_str() {
            if let Some(next) = next {
                if block.next_attempt_at.as_ref().is_none_or(|current| next < *current) {
                    block.next_attempt_at = Some(next);
                }
            }
        }
    }
    Ok(blocks.into_values().map(|(_, block)| block).collect())
}

/// The sealed form of an envelope.
#[derive(Debug, Serialize, Deserialize)]
struct SealedEnvelope {
    title: Option<String>,
    model: Option<String>,
}

/// One listing page on the sync state `conn`, reading and relabelling the
/// sessions `records` names (see
/// [`EncryptedChatHistoryStore::apply_envelope_page`]).
pub(crate) async fn apply_page_in(
    conn: &mut AnyConnection,
    records: &mut RecordConn<'_>,
    scope: &HistoryScope,
    page: &EnvelopePage<'_>,
    sealed: &[Vec<u8>],
) -> ChatHistoryResult<PageComparison> {
    let now = canonical_now(page.listed_at);
    if let Some(sighting) = &page.sighting {
        record_account_sighting_in(
            conn,
            records,
            scope,
            page.provider,
            page.account_key,
            sighting,
            page.listed_at,
        )
        .await?;
    }
    let mut out = PageComparison::default();
    let mut seen: BTreeMap<String, ItemComparison> = BTreeMap::new();
    for (item, blob) in page.items.iter().zip(sealed) {
        let id = sync_conversation_id(page.provider, &item.id);
        if let Some(first) = seen.get(&id) {
            // Listed twice on one page: compared once, before the first write.
            out.items.push(*first);
            continue;
        }
        // Step 1: compare before writing.
        let stored = load_sync_row(conn, scope, page.provider, page.account_key, &id).await?;
        let comparison = match &stored {
            None => ItemComparison {
                known: false,
                unchanged: false,
            },
            Some(row) => ItemComparison {
                known: true,
                unchanged: row.remote_updated_at.is_some()
                    && row.remote_updated_at == item.updated_at
                    && row.remote_archived == item.archived,
            },
        };
        out.items.push(comparison);
        seen.insert(id.clone(), comparison);
        // Step 2: the new body state.
        let mut fetched_remote_override: Option<Option<String>> = None;
        let mut reset_attempts = false;
        let state = match &stored {
            None => {
                out.new_count += 1;
                SyncBodyState::Discovered
            }
            Some(row) => match (row.body_state, &item.updated_at) {
                (SyncBodyState::Fetched, Some(listed))
                    if row.fetched_remote_updated_at.is_none() =>
                {
                    // A seeded row (§6.2): compare with the session's own time.
                    let session_updated = match &row.session_id {
                        Some(session) => {
                            if let RecordConn::Content(content) = records {
                                content.updated_at(conn, session).await?
                            } else {
                                sqlx::query(
                                    "SELECT updated_at FROM chat_sessions WHERE session_id = ?",
                                )
                                .bind(session)
                                .fetch_optional(records_conn!(records, conn))
                                .await?
                                .map(|r| r.try_get::<String, _>("updated_at"))
                                .transpose()?
                            }
                        }
                        None => None,
                    };
                    match session_updated {
                        Some(updated) if !time_is_newer(listed, &updated) => {
                            fetched_remote_override = Some(Some(listed.clone()));
                            out.unchanged_fetched_count += 1;
                            SyncBodyState::Fetched
                        }
                        _ => {
                            out.stale_count += 1;
                            SyncBodyState::Stale
                        }
                    }
                }
                (SyncBodyState::Fetched | SyncBodyState::Empty, Some(listed))
                    if row
                        .fetched_remote_updated_at
                        .as_deref()
                        .is_some_and(|fetched| time_is_newer(listed, fetched)) =>
                {
                    out.stale_count += 1;
                    SyncBodyState::Stale
                }
                (SyncBodyState::Unreadable, Some(listed))
                    if row
                        .remote_updated_at
                        .as_deref()
                        .is_none_or(|stored| time_is_newer(listed, stored)) =>
                {
                    out.revived_count += 1;
                    reset_attempts = true;
                    if row.session_id.is_some() {
                        SyncBodyState::Stale
                    } else {
                        SyncBodyState::Discovered
                    }
                }
                (SyncBodyState::Fetched, _) => {
                    if comparison.unchanged {
                        out.unchanged_fetched_count += 1;
                    }
                    SyncBodyState::Fetched
                }
                (state, _) => state,
            },
        };
        match stored {
            None => {
                sqlx::query(&state_sql(
                    conn,
                    "INSERT INTO chat_sync_conversations (provider, account_key, provider_conversation_id, \
                     remote_created_at, remote_updated_at, remote_archived, encrypted_envelope_blob, \
                     first_listed_at, last_listed_at, body_state, org_id, owner_user_id) \
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 'discovered', ?, ?)",
                ))
                .bind(page.provider)
                .bind(page.account_key)
                .bind(&id)
                .bind(&item.created_at)
                .bind(&item.updated_at)
                .bind(i64::from(item.archived))
                .bind(blob)
                .bind(&now)
                .bind(&now)
                .bind_scope(scope)
                .execute(&mut *conn)
                .await?;
            }
            Some(row) => {
                let fetched_remote = match fetched_remote_override {
                    Some(value) => value,
                    None => row.fetched_remote_updated_at.clone(),
                };
                sqlx::query(&state_sql(
                    conn,
                    "UPDATE chat_sync_conversations SET \
                     remote_created_at = COALESCE(?, remote_created_at), \
                     remote_updated_at = COALESCE(?, remote_updated_at), \
                     remote_archived = ?, encrypted_envelope_blob = ?, \
                     first_listed_at = COALESCE(first_listed_at, ?), last_listed_at = ?, \
                     body_state = ?, fetched_remote_updated_at = ?, gone_at = NULL, \
                     attempts = CASE WHEN ? = 1 THEN 0 ELSE attempts END, \
                     next_attempt_at = CASE WHEN ? = 1 THEN NULL ELSE next_attempt_at END \
                     WHERE provider = ? AND account_key = ? AND provider_conversation_id = ? \
                     AND org_id = ? AND owner_user_id = ?",
                ))
                .bind(&item.created_at)
                .bind(&item.updated_at)
                .bind(i64::from(item.archived))
                .bind(blob)
                .bind(&now)
                .bind(&now)
                .bind(state.as_str())
                .bind(&fetched_remote)
                .bind(i64::from(reset_attempts))
                .bind(i64::from(reset_attempts))
                .bind(page.provider)
                .bind(page.account_key)
                .bind(&id)
                .bind_scope(scope)
                .execute(&mut *conn)
                .await?;
            }
        }
        sqlx::query(&state_sql(
            conn,
            "INSERT INTO chat_sync_listings (provider, account_key, provider_conversation_id, profile_name, \
             account_context, context_rank, last_listed_at, org_id, owner_user_id) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT(provider, account_key, provider_conversation_id, profile_name, account_context) \
             DO UPDATE SET context_rank = excluded.context_rank, last_listed_at = excluded.last_listed_at",
        ))
        .bind(page.provider)
        .bind(page.account_key)
        .bind(&id)
        .bind(page.profile_name)
        .bind(&item.account_context)
        .bind(item.context_rank)
        .bind(&now)
        .bind_scope(scope)
        .execute(&mut *conn)
        .await?;
    }
    Ok(out)
}

pub(crate) async fn complete_listing_in(
    conn: &mut AnyConnection,
    scope: &HistoryScope,
    listing: &CompleteListing<'_>,
) -> ChatHistoryResult<GoneOutcome> {
    let started = canonical_now(listing.started_at);
    sqlx::query(&state_sql(
        conn,
        "INSERT INTO chat_sync_accounts (provider, account_key, account_context, last_listing_completed_at, \
         last_complete_listing_count, listing_trusted, org_id, owner_user_id) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT(provider, account_key, account_context) DO UPDATE SET \
         last_listing_completed_at = excluded.last_listing_completed_at, \
         last_complete_listing_count = excluded.last_complete_listing_count, \
         listing_trusted = CASE WHEN ? = 1 THEN 1 ELSE chat_sync_accounts.listing_trusted END",
    ))
    .bind(listing.provider)
    .bind(listing.account_key)
    .bind(listing.account_context)
    .bind(canonical_now(listing.completed_at))
    .bind(i64::try_from(listing.count).unwrap_or(i64::MAX))
    .bind(i64::from(listing.order_held))
    .bind_scope(scope)
    .bind(i64::from(listing.order_held))
    .execute(&mut *conn)
    .await?;

    // Rows of this context, not gone, that no listing named since this one
    // started (any profile, any context).
    let in_context = "SELECT c.provider_conversation_id AS id, \
         CAST(CASE WHEN EXISTS (SELECT 1 FROM chat_sync_listings l2 WHERE l2.provider = c.provider \
              AND l2.account_key = c.account_key AND l2.provider_conversation_id = c.provider_conversation_id \
              AND l2.org_id = c.org_id AND l2.owner_user_id = c.owner_user_id \
              AND l2.last_listed_at >= ?) THEN 1 ELSE 0 END AS BIGINT) AS listed_now \
         FROM chat_sync_conversations c WHERE c.provider = ? AND c.account_key = ? AND c.gone_at IS NULL \
         AND c.org_id = ? AND c.owner_user_id = ? \
         AND EXISTS (SELECT 1 FROM chat_sync_listings l WHERE l.provider = c.provider \
              AND l.account_key = c.account_key AND l.provider_conversation_id = c.provider_conversation_id \
              AND l.org_id = c.org_id AND l.owner_user_id = c.owner_user_id \
              AND l.account_context = ?)";
    let rows = sqlx::query(&state_sql(conn, in_context))
        .bind(&started)
        .bind(listing.provider)
        .bind(listing.account_key)
        .bind_scope(scope)
        .bind(listing.account_context)
        .fetch_all(&mut *conn)
        .await?;
    let not_gone = rows.len() as u64;
    let mut unnamed = Vec::new();
    for row in &rows {
        if row.try_get::<i64, _>("listed_now")? == 0 {
            unnamed.push(row.try_get::<String, _>("id")?);
        }
    }
    if unnamed.is_empty() {
        return Ok(GoneOutcome::default());
    }
    if !listing.may_mark_gone {
        tracing::info!(
            provider = listing.provider,
            unnamed = unnamed.len(),
            "chat history: this provider's complete listing marks nothing gone"
        );
        return Ok(GoneOutcome {
            marked: 0,
            withheld: unnamed.len() as u64,
        });
    }
    // A truncated or misread listing must not mark the archive gone.
    if listing.count.saturating_mul(2) < not_gone {
        tracing::warn!(
            provider = listing.provider,
            listed = listing.count,
            known = not_gone,
            "chat history: the complete listing named fewer than half of the known conversations; marking nothing gone"
        );
        return Ok(GoneOutcome {
            marked: 0,
            withheld: unnamed.len() as u64,
        });
    }
    let completed = canonical_now(listing.completed_at);
    for id in &unnamed {
        sqlx::query(&state_sql(
            conn,
            "UPDATE chat_sync_conversations SET gone_at = ? \
             WHERE provider = ? AND account_key = ? AND provider_conversation_id = ? \
             AND org_id = ? AND owner_user_id = ?",
        ))
        .bind(&completed)
        .bind(listing.provider)
        .bind(listing.account_key)
        .bind(id)
        .bind_scope(scope)
        .execute(&mut *conn)
        .await?;
    }
    Ok(GoneOutcome {
        marked: unnamed.len() as u64,
        withheld: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(
        id: &str,
        account_key: Option<&str>,
        origin: &str,
        updated: &str,
        source: bool,
    ) -> CandidateRow {
        CandidateRow {
            session_id: id.to_string(),
            account_key: account_key.map(String::from),
            account_email: None,
            origin_kind: origin.to_string(),
            updated_at: updated.to_string(),
            has_source: source,
            ahr_session_id: None,
            ahr_path: None,
        }
    }

    #[test]
    fn merge_precedence_is_total_and_ordered() {
        let ask = row("z", None, "agent_ask", "2026-01-01T00:00:00.000Z", false);
        let captured = row("y", None, "human", "2026-01-01T00:00:00.000Z", true);
        let newer = row("x", None, "human", "2026-02-01T00:00:00.000Z", false);
        let older_small = row("a", None, "human", "2026-01-01T00:00:00.000Z", false);
        let older_large = row("b", None, "human", "2026-01-01T00:00:00.000Z", false);
        let mut rows = [older_large, newer, captured, older_small, ask];
        rows.sort_by(merge_precedence);
        let order: Vec<&str> = rows.iter().map(|r| r.session_id.as_str()).collect();
        assert_eq!(order, ["z", "y", "x", "a", "b"]);
    }

    /// Spec §6.3 "Detection": one set per account key; sessions of two keys
    /// are never merged, and a row without a key is merged with nothing.
    #[test]
    fn merge_sets_follow_the_account_key() {
        let first = "id:user-Ex4mpleAcc0untId00000001";
        let second = "id:user-Ex4mpleAcc0untId00000002";
        let group = vec![
            row("a", Some(first), "human", "t", false),
            row("b", Some(second), "human", "t", false),
            row("c", None, "human", "t", false),
            row("d", Some(first), "human", "t", false),
        ];
        let (sets, conflicting) = merge_sets(group);
        assert!(conflicting);
        let mut ids: Vec<Vec<String>> =
            sets.iter().map(|s| s.iter().map(|r| r.session_id.clone()).collect()).collect();
        ids.sort();
        assert_eq!(ids, [vec!["a", "d"], vec!["b"], vec!["c"]]);
        let (sets, conflicting) = merge_sets(vec![
            row("a", Some(first), "human", "t", false),
            row("c", None, "human", "t", false),
        ]);
        assert!(!conflicting);
        assert_eq!(
            sets.len(),
            2,
            "the key-less row is not merged into the account's"
        );
    }

    #[test]
    fn backoff_follows_the_schedule() {
        assert_eq!(final_backoff_secs(1), 3600);
        assert_eq!(final_backoff_secs(2), 4 * 3600);
        assert_eq!(final_backoff_secs(3), 16 * 3600);
        assert_eq!(final_backoff_secs(5), 256 * 3600);
        assert_eq!(final_backoff_secs(6), MAX_BACKOFF_SECS);
        assert_eq!(final_backoff_secs(60), MAX_BACKOFF_SECS);
    }

    #[test]
    fn ids_keys_and_times() {
        assert_eq!(sync_conversation_id("gemini", "c_abc"), "abc");
        assert_eq!(sync_conversation_id("gemini", "abc"), "abc");
        assert_eq!(sync_conversation_id("chatgpt", "c_abc"), "c_abc");
        assert!(time_is_newer(
            "2026-10-21T10:00:00.0019Z",
            "2026-10-21T10:00:00.000Z"
        ));
        assert!(!time_is_newer(
            "2026-10-21T10:00:00.0004Z",
            "2026-10-21T10:00:00.000Z"
        ));
        assert!(!time_is_newer("garbage", "2026-10-21T10:00:00.000Z"));
    }

    /// Spec §4.1, §4.1.2, §4.1.4: the shapes of the per-provider ids, and the
    /// two key forms the store accepts. An email, a profile name, the unknown
    /// key and an id of another provider's shape are never keys.
    #[test]
    fn account_keys_are_provider_ids_or_archive_keys() {
        let valid = [
            ("chatgpt", "user-Ex4mpleAcc0untId00000001"),
            ("claude", "0e0e0e0e-1111-4222-8333-944444444444"),
            ("grok", "0e0e0e0e-1111-4222-8333-944444444445"),
            ("gemini", "123456789012345678901"),
        ];
        for (provider, id) in valid {
            assert!(
                is_valid_provider_account_id(provider, id),
                "{provider} {id}"
            );
            let key = account_key_for_id(id);
            assert_eq!(provider_account_id_of_key(&key), Some(id));
            assert!(is_valid_account_key(provider, &key), "{key}");
        }
        let invalid = [
            ("chatgpt", "user-short"),
            ("chatgpt", "user-Ex4mpleAcc0untId0000000!"),
            ("chatgpt", "0e0e0e0e-1111-4222-8333-944444444444"),
            ("claude", "0E0E0E0E-1111-4222-8333-944444444444"),
            ("claude", "0e0e0e0e11114222833394444444444444"),
            ("grok", "user-Ex4mpleAcc0untId00000001"),
            ("gemini", "123456789012345"),
            ("gemini", "12345678901234567890123456"),
            ("gemini", "12345678901234567a"),
            ("coding", "anything"),
        ];
        for (provider, id) in invalid {
            assert!(
                !is_valid_provider_account_id(provider, id),
                "{provider} {id}"
            );
            assert!(
                !is_valid_account_key(provider, &account_key_for_id(id)),
                "{id}"
            );
        }
        for key in ["archived:1", "archived:42", "archived:999999"] {
            assert!(is_archived_account_key(key), "{key}");
            assert!(is_valid_account_key("claude", key), "{key}");
        }
        for key in [
            "",
            "archived:0",
            "archived:01",
            "archived:",
            "archived:1234567",
            "email:avery@example.test",
            "avery@example.test",
            "profile-2",
            "id:",
        ] {
            assert!(!is_valid_account_key("chatgpt", key), "{key:?}");
        }
        assert!(!is_valid_account_key("coding", "archived:1"));
    }
}
