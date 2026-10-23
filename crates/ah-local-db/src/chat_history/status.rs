// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What `ah chat-history status` reads (HBR7).
//!
//! The design is §7.1 of
//! [`specs/Chat-History-Sync-State.md`](../../../../specs/Chat-History-Sync-State.md)
//! and the "Reasons" subsection of §6.5 of
//! [`specs/Encrypted-Chat-History-Database.md`](../../../../specs/Encrypted-Chat-History-Database.md):
//!
//! - every backfill sweep that ran records its outcome for the profile in six
//!   columns of `chat_backfill_cursors` ([`BackfillOutcomeRecord`]), by their
//!   own statement, after the throttle-window state of §6.6 was written;
//! - `status` reads them back ([`BackfillProfileStatus`]), and an outcome
//!   recorded before they existed is read through the legacy mapping
//!   ([`SweepReason::from_legacy_outcome`]);
//! - the per-account counts, the account throttle windows, the session
//!   counts and the conversations stored under two emails come from
//!   plaintext columns only: nothing here decrypts a payload.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::Row;

use super::sync::{BARE_CONVERSATION_ID_SQL, SYNC_PROVIDERS_SQL, normalized_email};
use super::{ChatHistoryResult, EncryptedChatHistoryStore};

/// The six §7.1 columns, added to `chat_backfill_cursors` by `ensure_schema`'s
/// `ALTER TABLE … ADD COLUMN` guards (a column that exists makes its guard
/// fail, which is ignored; the numbered migrations are not involved, §6.1).
pub(super) const STATUS_COLUMN_ALTERS: [&str; 6] = [
    "ALTER TABLE chat_backfill_cursors ADD COLUMN last_outcome_at TEXT",
    "ALTER TABLE chat_backfill_cursors ADD COLUMN last_reason TEXT",
    "ALTER TABLE chat_backfill_cursors ADD COLUMN last_timeout_secs INTEGER",
    "ALTER TABLE chat_backfill_cursors ADD COLUMN last_error_detail TEXT",
    "ALTER TABLE chat_backfill_cursors ADD COLUMN last_success_at TEXT",
    "ALTER TABLE chat_backfill_cursors ADD COLUMN last_account_email TEXT",
];

/// Longest `last_error_detail` kept, in characters (§7.1).
pub const ERROR_DETAIL_MAX_CHARS: usize = 300;

/// Why a sweep did not end `ok`: the reason codes of
/// `specs/Encrypted-Chat-History-Database.md` §6.5 "Reasons". Each names one
/// outcome ([`Self::outcome`]), so a reason and the outcome `status` prints
/// from it cannot disagree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SweepReason {
    /// RPC `-32003`: the profile is not signed in to the provider.
    SignedOut,
    /// The profile holds no cookies for the provider.
    NoCookies,
    /// A throttle stop, throttled reads, or an open window (§6.6).
    Throttled,
    /// Failed or deferred reads, scraped conversations or a page listing.
    Incomplete,
    /// The automation host could not be started, did not report ready in
    /// time, or exited; or it answered `-32006`.
    BrowserUnreachable,
    /// A request to the host was not answered within `--timeout`.
    TimedOut,
    /// RPC `-32603` from a listing on a page the re-check saw signed in.
    ListingFailed,
    /// No account email could be resolved (Chat-History-Sync-State.md §4.1.1).
    AccountUnknown,
    /// The provider user id is recorded under another email, and the match
    /// is ambiguous, so it was not re-keyed (Chat-History-Sync-State.md §4.1.2).
    AccountEmailChanged,
    /// A store read or write failed, including an unrecorded sweep state.
    StoreError,
    /// Any other failure.
    HostError,
}

impl SweepReason {
    /// Every reason, in the order of the spec's table.
    pub const ALL: [Self; 11] = [
        Self::SignedOut,
        Self::NoCookies,
        Self::Throttled,
        Self::Incomplete,
        Self::BrowserUnreachable,
        Self::TimedOut,
        Self::ListingFailed,
        Self::AccountUnknown,
        Self::AccountEmailChanged,
        Self::StoreError,
        Self::HostError,
    ];

    /// The code as reports and the store spell it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SignedOut => "signed-out",
            Self::NoCookies => "no-cookies",
            Self::Throttled => "throttled",
            Self::Incomplete => "incomplete",
            Self::BrowserUnreachable => "browser-unreachable",
            Self::TimedOut => "timed-out",
            Self::ListingFailed => "listing-failed",
            Self::AccountUnknown => "account-unknown",
            Self::AccountEmailChanged => "account-email-changed",
            Self::StoreError => "store-error",
            Self::HostError => "host-error",
        }
    }

    /// The reason a stored code names, if it is one of [`Self::ALL`].
    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|r| r.as_str() == raw)
    }

    /// The sweep outcome this reason implies (the Outcome column of the table).
    pub fn outcome(self) -> &'static str {
        match self {
            Self::SignedOut => "not-authenticated",
            Self::NoCookies => "no-cookies",
            Self::Throttled => "throttled",
            Self::Incomplete => "partial",
            Self::BrowserUnreachable
            | Self::TimedOut
            | Self::ListingFailed
            | Self::AccountUnknown
            | Self::AccountEmailChanged
            | Self::StoreError
            | Self::HostError => "error",
        }
    }

    /// The reason of an outcome recorded by a release that recorded none
    /// (HBR3 to HBR6, §7.1): `signed-out` for `not-authenticated`, `throttled`
    /// for `throttled`, `host-error` for `error`. `partial` had only one
    /// reason, `incomplete`; `ok` and anything else have none.
    pub fn from_legacy_outcome(outcome: &str) -> Option<Self> {
        match outcome {
            "not-authenticated" => Some(Self::SignedOut),
            "throttled" => Some(Self::Throttled),
            "error" => Some(Self::HostError),
            "partial" => Some(Self::Incomplete),
            _ => None,
        }
    }
}

/// The first line of `error`, at most [`ERROR_DETAIL_MAX_CHARS`] characters:
/// what `last_error_detail` keeps of a sweep's error (§7.1).
pub fn error_detail(error: &str) -> String {
    error
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .chars()
        .take(ERROR_DETAIL_MAX_CHARS)
        .collect()
}

/// What a sweep that ran records for its `(provider, profile)` (§7.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackfillOutcomeRecord {
    /// When the sweep ended.
    pub outcome_at: DateTime<Utc>,
    /// `None` for `ok`.
    pub reason: Option<SweepReason>,
    /// The limit a `browser-unreachable` or `timed-out` sweep ran under.
    pub timeout_secs: Option<u64>,
    /// The sweep's error; only its first line is kept ([`error_detail`]).
    pub error: Option<String>,
    /// The email the sweep resolved under the rules of §4.1.1. `None` keeps
    /// the email an earlier sweep resolved.
    pub account_email: Option<String>,
}

impl BackfillOutcomeRecord {
    /// Whether the sweep ended `ok` or `partial`, which moves `last_success_at`.
    pub fn succeeded(&self) -> bool {
        matches!(self.reason, None | Some(SweepReason::Incomplete))
    }
}

/// One `(provider, profile)` of `chat_backfill_cursors`, as `status` reads it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackfillProfileStatus {
    pub provider: String,
    pub profile_name: String,
    /// The window state of §6.6 (`last_outcome` column).
    pub last_outcome: Option<String>,
    pub throttled_until: Option<String>,
    pub deferred_count: u64,
    pub last_outcome_at: Option<String>,
    pub last_reason: Option<String>,
    pub last_timeout_secs: Option<u64>,
    pub last_error_detail: Option<String>,
    pub last_success_at: Option<String>,
    pub last_account_email: Option<String>,
    /// The pre-HBR6 cursor columns, frozen since (`--details` only).
    pub legacy_backfill_complete: bool,
    pub legacy_consecutive_failures: u32,
    pub legacy_last_error: Option<String>,
    pub legacy_last_sync_started_at: Option<String>,
}

impl BackfillProfileStatus {
    /// The reason `status` uses (§7.1): `last_reason` once `last_outcome_at`
    /// is set (an unknown code, from a newer release, reads as
    /// `host-error`), else the legacy mapping of `last_outcome`.
    pub fn effective_reason(&self) -> Option<SweepReason> {
        if self.last_outcome_at.is_some() {
            return self
                .last_reason
                .as_deref()
                .map(|raw| SweepReason::parse(raw).unwrap_or(SweepReason::HostError));
        }
        self.last_outcome.as_deref().and_then(SweepReason::from_legacy_outcome)
    }

    /// The outcome `status` uses: the one the effective reason implies, `ok`
    /// for no reason once a reason could have been recorded, and for a
    /// legacy row its `last_outcome` (`None` when nothing was recorded).
    pub fn effective_outcome(&self) -> Option<&'static str> {
        if let Some(reason) = self.effective_reason() {
            return Some(reason.outcome());
        }
        if self.last_outcome_at.is_some() {
            return Some("ok");
        }
        match self.last_outcome.as_deref() {
            Some("ok") => Some("ok"),
            _ => None,
        }
    }

    /// Whether any pre-HBR6 cursor column holds a non-default value.
    pub fn has_legacy_values(&self) -> bool {
        self.legacy_backfill_complete
            || self.legacy_consecutive_failures > 0
            || self.legacy_last_error.is_some()
    }
}

/// Chat sessions of one `(provider, account email, profile)`, counted from
/// plaintext columns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatSessionCount {
    pub provider: String,
    /// Lowercased; `None` for a session recorded without an email.
    pub account_email: Option<String>,
    pub profile_name: String,
    pub sessions: u64,
}

/// The sync rows of one `(provider, account)`, over all its contexts, each
/// conversation counted once (§7.1 "State counts"). The counts partition the
/// rows that are not gone.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AccountSyncSummary {
    pub provider: String,
    /// `email:<email>`, or `''` for rows no listing has adopted yet.
    pub account_key: String,
    pub up_to_date: u64,
    /// `discovered` and `stale`.
    pub waiting: u64,
    pub empty: u64,
    pub failed: u64,
    pub unreadable: u64,
    /// Rows no listing has named (counted here only, not in their state).
    pub not_yet_confirmed: u64,
    pub gone: u64,
    /// The earliest `next_attempt_at` of a failed row.
    pub next_attempt_at: Option<String>,
    /// The newest `fetched_at` of the account's rows.
    pub newest_fetched_at: Option<String>,
}

/// The throttle window of one account (`chat_sync_account_throttle`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountThrottleRow {
    pub provider: String,
    pub account_key: String,
    pub throttled_until: Option<String>,
    pub deferred_count: u64,
}

/// One session of a conversation stored under two or more emails.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConflictingSession {
    pub session_id: String,
    pub account_email: Option<String>,
    pub profile_name: String,
    pub updated_at: String,
}

/// A `(provider, conversation)` group the §6.3 detection finds with two or
/// more distinct non-null emails.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConflictingConversation {
    pub provider: String,
    /// The bare (key) form of the conversation id.
    pub provider_conversation_id: String,
    pub sessions: Vec<ConflictingSession>,
}

impl ConflictingConversation {
    /// The distinct emails of the group, lowercased and sorted.
    pub fn emails(&self) -> BTreeSet<String> {
        self.sessions
            .iter()
            .filter_map(|s| normalized_email(s.account_email.as_deref()))
            .collect()
    }
}

fn opt_u64(value: Option<i64>) -> Option<u64> {
    value.map(|n| u64::try_from(n).unwrap_or(0))
}

impl EncryptedChatHistoryStore {
    /// Record how a sweep that ran ended (§7.1), by its own statement,
    /// leaving every other column of the row as it is. `last_success_at`
    /// moves only for `ok` and `partial`, and `last_account_email` only when
    /// the sweep resolved one.
    pub async fn record_backfill_sweep_report(
        &self,
        provider: &str,
        profile_name: &str,
        record: &BackfillOutcomeRecord,
    ) -> ChatHistoryResult<()> {
        let at = record.outcome_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let success_at = record.succeeded().then(|| at.clone());
        let detail = record.error.as_deref().map(error_detail).filter(|d| !d.is_empty());
        let email = record
            .account_email
            .as_deref()
            .map(str::trim)
            .filter(|e| !e.is_empty())
            .map(str::to_string);
        sqlx::query(
            r#"
            INSERT INTO chat_backfill_cursors (
                provider, profile_name, last_outcome_at, last_reason, last_timeout_secs,
                last_error_detail, last_success_at, last_account_email
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT(provider, profile_name) DO UPDATE SET
                last_outcome_at    = excluded.last_outcome_at,
                last_reason        = excluded.last_reason,
                last_timeout_secs  = excluded.last_timeout_secs,
                last_error_detail  = excluded.last_error_detail,
                last_success_at    = COALESCE(excluded.last_success_at, last_success_at),
                last_account_email = COALESCE(excluded.last_account_email, last_account_email)
            "#,
        )
        .bind(provider)
        .bind(profile_name)
        .bind(&at)
        .bind(record.reason.map(SweepReason::as_str))
        .bind(record.timeout_secs.map(|s| i64::try_from(s).unwrap_or(i64::MAX)))
        .bind(detail)
        .bind(success_at)
        .bind(email)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Every `(provider, profile)` row of `chat_backfill_cursors`, with the
    /// §7.1 columns and the frozen legacy ones, by provider and profile.
    pub async fn list_backfill_profile_statuses(
        &self,
    ) -> ChatHistoryResult<Vec<BackfillProfileStatus>> {
        let rows = sqlx::query(
            r#"
            SELECT provider, profile_name, last_outcome, throttled_until, deferred_count,
                   last_outcome_at, last_reason, last_timeout_secs, last_error_detail,
                   last_success_at, last_account_email,
                   backfill_complete, consecutive_failures, last_error, last_sync_started_at
            FROM chat_backfill_cursors
            ORDER BY provider ASC, profile_name ASC
            "#,
        )
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            out.push(BackfillProfileStatus {
                provider: row.try_get("provider")?,
                profile_name: row.try_get("profile_name")?,
                last_outcome: row.try_get("last_outcome")?,
                throttled_until: row.try_get("throttled_until")?,
                deferred_count: u64::try_from(row.try_get::<i64, _>("deferred_count")?)
                    .unwrap_or(0),
                last_outcome_at: row.try_get("last_outcome_at")?,
                last_reason: row.try_get("last_reason")?,
                last_timeout_secs: opt_u64(row.try_get("last_timeout_secs")?),
                last_error_detail: row.try_get("last_error_detail")?,
                last_success_at: row.try_get("last_success_at")?,
                last_account_email: row.try_get("last_account_email")?,
                legacy_backfill_complete: row.try_get::<i64, _>("backfill_complete")? != 0,
                legacy_consecutive_failures: u32::try_from(
                    row.try_get::<i64, _>("consecutive_failures")?,
                )
                .unwrap_or(0),
                legacy_last_error: row.try_get("last_error")?,
                legacy_last_sync_started_at: row.try_get("last_sync_started_at")?,
            });
        }
        Ok(out)
    }

    /// Chat sessions of the backfill providers per `(provider, lowercased
    /// email, profile)`, from plaintext columns (§7.1; the header and the
    /// "recorded via" profiles of an unconfirmed account).
    pub async fn chat_session_counts(&self) -> ChatHistoryResult<Vec<ChatSessionCount>> {
        let rows = sqlx::query(&format!(
            "SELECT provider, LOWER(TRIM(account_email)) AS email, profile_name, COUNT(*) AS n \
             FROM chat_sessions WHERE session_kind = 'chat' AND provider IN {SYNC_PROVIDERS_SQL} \
             GROUP BY provider, LOWER(TRIM(account_email)), profile_name \
             ORDER BY provider, email, profile_name"
        ))
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            let email: Option<String> = row.try_get("email")?;
            out.push(ChatSessionCount {
                provider: row.try_get("provider")?,
                account_email: email.filter(|e| !e.is_empty()),
                profile_name: row.try_get("profile_name")?,
                sessions: u64::try_from(row.try_get::<i64, _>("n")?).unwrap_or(0),
            });
        }
        Ok(out)
    }

    /// The number of coding sessions in the store.
    pub async fn coding_session_count(&self) -> ChatHistoryResult<u64> {
        let row =
            sqlx::query("SELECT COUNT(*) AS n FROM chat_sessions WHERE session_kind = 'coding'")
                .fetch_one(&self.pool)
                .await?;
        Ok(u64::try_from(row.try_get::<i64, _>("n")?).unwrap_or(0))
    }

    /// The sync rows per `(provider, account)` (§7.1 "State counts"). One
    /// query over `chat_sync_conversations`, whose key is a conversation of
    /// one account, so a conversation two contexts listed counts once.
    pub async fn account_sync_summaries(&self) -> ChatHistoryResult<Vec<AccountSyncSummary>> {
        let rows = sqlx::query(
            "SELECT c.provider AS provider, c.account_key AS account_key, c.body_state AS body_state, \
             c.gone_at AS gone_at, c.next_attempt_at AS next_attempt_at, c.fetched_at AS fetched_at, \
             CASE WHEN EXISTS (SELECT 1 FROM chat_sync_listings l WHERE l.provider = c.provider \
               AND l.account_key = c.account_key \
               AND l.provider_conversation_id = c.provider_conversation_id) THEN 1 ELSE 0 END AS listed \
             FROM chat_sync_conversations c ORDER BY c.provider, c.account_key",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut out: BTreeMap<(String, String), AccountSyncSummary> = BTreeMap::new();
        for row in &rows {
            let provider: String = row.try_get("provider")?;
            let account_key: String = row.try_get("account_key")?;
            let state: String = row.try_get("body_state")?;
            let gone: Option<String> = row.try_get("gone_at")?;
            let next: Option<String> = row.try_get("next_attempt_at")?;
            let fetched: Option<String> = row.try_get("fetched_at")?;
            let listed = row.try_get::<i64, _>("listed")? != 0;
            let summary = out.entry((provider.clone(), account_key.clone())).or_insert_with(|| {
                AccountSyncSummary {
                    provider,
                    account_key,
                    ..AccountSyncSummary::default()
                }
            });
            if let Some(fetched) = fetched {
                if summary.newest_fetched_at.as_ref().is_none_or(|n| fetched > *n) {
                    summary.newest_fetched_at = Some(fetched);
                }
            }
            if gone.is_some() {
                summary.gone += 1;
                continue;
            }
            if !listed {
                summary.not_yet_confirmed += 1;
                continue;
            }
            match state.as_str() {
                "fetched" => summary.up_to_date += 1,
                "discovered" | "stale" => summary.waiting += 1,
                "empty" => summary.empty += 1,
                "failed" => {
                    summary.failed += 1;
                    if let Some(next) = next {
                        if summary.next_attempt_at.as_ref().is_none_or(|n| next < *n) {
                            summary.next_attempt_at = Some(next);
                        }
                    }
                }
                "unreadable" => summary.unreadable += 1,
                // A state a newer release added: waiting, as far as this
                // release can tell.
                _ => summary.waiting += 1,
            }
        }
        Ok(out.into_values().collect())
    }

    /// Every account's throttle window (`chat_sync_account_throttle`).
    pub async fn list_account_throttles(&self) -> ChatHistoryResult<Vec<AccountThrottleRow>> {
        let rows = sqlx::query(
            "SELECT provider, account_key, throttled_until, deferred_count \
             FROM chat_sync_account_throttle ORDER BY provider, account_key",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            out.push(AccountThrottleRow {
                provider: row.try_get("provider")?,
                account_key: row.try_get("account_key")?,
                throttled_until: row.try_get("throttled_until")?,
                deferred_count: u64::try_from(row.try_get::<i64, _>("deferred_count")?)
                    .unwrap_or(0),
            });
        }
        Ok(out)
    }

    /// The conversations stored under two or more account emails (§7.1
    /// "Conversations under two emails"): the groups of the §6.3 detection
    /// (chat sessions of a backfill provider, by provider and bare
    /// conversation id) with two or more distinct non-null emails, from
    /// plaintext columns only, so the list agrees with
    /// `conflictingAccountGroups`.
    pub async fn conflicting_account_conversations(
        &self,
    ) -> ChatHistoryResult<Vec<ConflictingConversation>> {
        let rows = sqlx::query(&format!(
            "SELECT provider, {BARE_CONVERSATION_ID_SQL} AS bare_id, session_id, account_email, \
             profile_name, updated_at FROM chat_sessions \
             WHERE session_kind = 'chat' AND provider IN {SYNC_PROVIDERS_SQL} \
             AND provider_conversation_id IS NOT NULL \
             ORDER BY provider, bare_id, session_id"
        ))
        .fetch_all(&self.pool)
        .await?;
        let mut groups: BTreeMap<(String, String), Vec<ConflictingSession>> = BTreeMap::new();
        for row in &rows {
            let provider: String = row.try_get("provider")?;
            let bare_id: String = row.try_get("bare_id")?;
            groups.entry((provider, bare_id)).or_default().push(ConflictingSession {
                session_id: row.try_get("session_id")?,
                account_email: row.try_get("account_email")?,
                profile_name: row.try_get("profile_name")?,
                updated_at: row.try_get("updated_at")?,
            });
        }
        Ok(groups
            .into_iter()
            .map(|((provider, id), sessions)| ConflictingConversation {
                provider,
                provider_conversation_id: id,
                sessions,
            })
            .filter(|group| group.emails().len() >= 2)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reasons_round_trip_and_name_one_outcome() {
        for reason in SweepReason::ALL {
            assert_eq!(SweepReason::parse(reason.as_str()), Some(reason));
            assert_eq!(
                serde_json::to_value(reason).expect("serialize"),
                serde_json::json!(reason.as_str())
            );
        }
        assert_eq!(SweepReason::parse("not-a-reason"), None);
        assert_eq!(SweepReason::SignedOut.outcome(), "not-authenticated");
        assert_eq!(SweepReason::Incomplete.outcome(), "partial");
        assert_eq!(SweepReason::TimedOut.outcome(), "error");
    }

    #[test]
    fn legacy_outcomes_map_as_the_spec_says() {
        let legacy = |outcome: &str| BackfillProfileStatus {
            last_outcome: Some(outcome.to_string()),
            ..BackfillProfileStatus::default()
        };
        assert_eq!(
            legacy("not-authenticated").effective_reason(),
            Some(SweepReason::SignedOut)
        );
        assert_eq!(
            legacy("throttled").effective_reason(),
            Some(SweepReason::Throttled)
        );
        assert_eq!(
            legacy("error").effective_reason(),
            Some(SweepReason::HostError)
        );
        assert_eq!(legacy("ok").effective_outcome(), Some("ok"));
        assert_eq!(BackfillProfileStatus::default().effective_outcome(), None);

        // Once the §7.1 columns are written, `last_outcome` is not read: a
        // `no-cookies` sweep leaves it as the earlier `not-authenticated`.
        let newer = BackfillProfileStatus {
            last_outcome: Some("not-authenticated".to_string()),
            last_outcome_at: Some("2026-10-22T08:00:00Z".to_string()),
            last_reason: Some("no-cookies".to_string()),
            ..BackfillProfileStatus::default()
        };
        assert_eq!(newer.effective_reason(), Some(SweepReason::NoCookies));
        assert_eq!(newer.effective_outcome(), Some("no-cookies"));
        let ok = BackfillProfileStatus {
            last_reason: None,
            ..newer.clone()
        };
        assert_eq!(ok.effective_outcome(), Some("ok"));
        let unknown = BackfillProfileStatus {
            last_reason: Some("from-a-newer-release".to_string()),
            ..newer
        };
        assert_eq!(unknown.effective_reason(), Some(SweepReason::HostError));
    }

    #[test]
    fn error_detail_keeps_the_first_line_and_300_characters() {
        assert_eq!(error_detail("first line\nsecond"), "first line");
        assert_eq!(error_detail(&"é".repeat(400)).chars().count(), 300);
        assert_eq!(error_detail(""), "");
    }
}
