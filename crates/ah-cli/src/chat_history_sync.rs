// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! One `ah chat-history backfill` sweep of a `(provider, profile)` over the
//! per-conversation sync state (HBR6, `specs/Chat-History-Sync-State.md` §5).
//!
//! A sweep has two phases, as a mail client has:
//!
//! 1. **Envelope sync** (§5.1–§5.4): the listing is requested one page per
//!    request, and each page is committed before the next is requested. The
//!    CLI checks the order (and, at ChatGPT, the one-item overlap that detects
//!    offset shifts), stops early once a page is fully known and reaches below
//!    the watermark less [`WATERMARK_MARGIN`], moves the watermark only after a
//!    listing that ended cleanly, and marks conversations gone only after a
//!    complete listing.
//! 2. **Body fetch** (§5.5): the queue is computed from the store and read one
//!    conversation per request, each result committed before the next request
//!    is sent, so a kill loses at most the read in flight.
//!
//! Every request goes to one automation host for the whole sweep
//! ([`BackfillHostSession`]).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

use ah_local_db::chat_history::{
    AccountEmailChange, AccountRekeyRecord, AccountRekeyRequest, AccountRekeyResult,
    BackfillSweepState, ChatAeadCipher, ChatConversationPayload, ChatOrigin, ChatSurface,
    CompleteListing, EncryptedChatHistoryStore, EnvelopeInput, EnvelopePage, PageComparison,
    SweepReason, SyncAccountState, SyncFailureKind, SyncQueueOptions, SyncReadFailure,
    SyncReadStored, SyncReadWrite, UpsertChatSessionRequest, account_key_for_email,
    canonical_remote_time, email_of_account_key, format_chat_timestamp, parse_chat_timestamp,
    sync_conversation_id,
};
use chrono::{DateTime, Utc};

use crate::chat_history_cmd::{
    SweepOutcome, TIMESTAMP_SOURCE_KEY, build_chat_turns, persist_profile_metadata_email,
    resolve_session_times,
};
use crate::cloud_coding::{
    self, BackfillFailure, BackfillHostSession, BackfillPacing, BackfillThrottleStop,
    EnvelopePageRequest, EnvelopePageResponse, FetchConversationsResponse, FetchItem,
    HostFailureKind,
};

/// `δ`, the watermark margin (spec §5.2; a first guess, §10 question 7).
pub(crate) const WATERMARK_MARGIN: chrono::Duration = chrono::Duration::minutes(10);

/// Providers whose listing allows the watermark early stop (spec §5.6).
const EARLY_STOP_PROVIDERS: [&str; 2] = ["chatgpt", "grok"];

/// Providers whose listing answers everything in one page (spec §5.7).
const WHOLE_LISTING_PROVIDERS: [&str; 2] = ["claude", "gemini"];

/// The account context of a listing that names none.
const DEFAULT_CONTEXT: &str = "default";

/// What one sweep is asked to do.
pub(crate) struct SweepSettings<'a> {
    pub(crate) provider: &'a str,
    pub(crate) profile_name: &'a str,
    pub(crate) profile_path: &'a Path,
    /// The profile's recorded email for the provider (`metadata.json`).
    pub(crate) metadata_email: Option<&'a str>,
    pub(crate) request_spacing_ms: u64,
    /// Per-request automation timeout.
    pub(crate) timeout: Duration,
    /// Most conversations to read (`--limit`).
    pub(crate) limit: usize,
    pub(crate) force: bool,
    pub(crate) retry_unreadable: bool,
    pub(crate) full_listing: bool,
    pub(crate) ignore_throttle: bool,
    /// `[ask] backfill-full-listing-interval-days`.
    pub(crate) full_listing_interval: chrono::Duration,
    /// `[ask] backfill-unversioned-refresh-days`.
    pub(crate) unversioned_refresh: chrono::Duration,
    /// Print progress on stderr.
    pub(crate) progress: bool,
}

/// Which request of a sweep a failure came from: the reason of an RPC
/// `-32603` depends on it (a failed listing is `listing-failed`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HostRequest {
    Listing,
    Read,
}

/// The reason of a failed host request, and the limit that elapsed when one
/// did (`specs/Encrypted-Chat-History-Database.md` §6.5 "Reasons"). Decided
/// from the JSON-RPC code the host answered with, or from the type of the
/// RPC client's error, never from a message.
pub(crate) fn reason_of_host_failure(
    err: &anyhow::Error,
    request: HostRequest,
) -> (SweepReason, Option<u64>) {
    if let Some(rpc) = cloud_coding::automation_rpc_error(err) {
        return match rpc.code {
            cloud_coding::RPC_AUTHENTICATION_FAILED => (SweepReason::SignedOut, None),
            cloud_coding::RPC_BROWSER_UNAVAILABLE => {
                // `data.timeoutMs`, rounded up to whole seconds.
                let limit = rpc
                    .data
                    .as_ref()
                    .and_then(|d| d.get("timeoutMs"))
                    .and_then(serde_json::Value::as_u64)
                    .map(|ms| ms.div_ceil(1000));
                (SweepReason::BrowserUnreachable, limit)
            }
            cloud_coding::RPC_INTERNAL_ERROR if request == HostRequest::Listing => {
                (SweepReason::ListingFailed, None)
            }
            _ => (SweepReason::HostError, None),
        };
    }
    match cloud_coding::host_transport_error(err) {
        Some(transport) => match transport.kind {
            HostFailureKind::CallTimeout => (SweepReason::TimedOut, transport.timeout_secs),
            HostFailureKind::Start | HostFailureKind::NotReady | HostFailureKind::Exited => {
                (SweepReason::BrowserUnreachable, transport.timeout_secs)
            }
        },
        None => (SweepReason::HostError, None),
    }
}

/// Why a sweep ended early.
#[derive(Debug, Clone)]
pub(crate) struct SweepStop {
    pub(crate) outcome: SweepOutcome,
    /// Why (never `None`: a stop is never `ok`).
    pub(crate) reason: SweepReason,
    /// The limit of a `browser-unreachable` or `timed-out` stop, when known.
    pub(crate) timeout_secs: Option<u64>,
    pub(crate) message: String,
    /// The JSON-RPC code the automation host answered with, if it did.
    pub(crate) code: Option<i32>,
    /// Nothing about the account was recorded, and nothing may be (spec §4.1:
    /// an unknown account, or an email change).
    pub(crate) write_nothing: bool,
}

impl SweepStop {
    fn with_reason(reason: SweepReason, message: String) -> Self {
        Self {
            outcome: SweepOutcome::of_reason(Some(reason)),
            reason,
            timeout_secs: None,
            message,
            code: None,
            write_nothing: false,
        }
    }

    pub(crate) fn from_rpc(err: &anyhow::Error, request: HostRequest) -> Self {
        let (reason, timeout_secs) = reason_of_host_failure(err, request);
        Self {
            timeout_secs,
            code: cloud_coding::automation_rpc_error(err).map(|e| e.code),
            ..Self::with_reason(reason, format!("{err:#}"))
        }
    }

    fn identity(reason: SweepReason, message: String) -> Self {
        Self {
            write_nothing: true,
            ..Self::with_reason(reason, message)
        }
    }

    fn store(what: &str, err: &ah_local_db::ChatHistoryError) -> Self {
        Self::with_reason(
            SweepReason::StoreError,
            format!("Failed to {what}: {err:#}"),
        )
    }
}

/// Everything a sweep found and did, for its report and its recorded state.
#[derive(Debug, Default)]
pub(crate) struct SyncSweep {
    pub(crate) account_email: Option<String>,
    /// The email resolved under the rules of §4.1.1 (lowercased), for the
    /// profile's recorded outcome (`last_account_email`, §7.1). `None` when
    /// none was resolved, unlike [`Self::account_email`], which starts as the
    /// profile's recorded email for the report.
    pub(crate) resolved_email: Option<String>,
    /// The account key, once the account is known.
    pub(crate) account_key: Option<String>,
    /// Distinct conversations listed by this sweep.
    pub(crate) listed: BTreeSet<String>,
    /// Every account context ended with a complete listing (§5.4).
    pub(crate) listing_complete: bool,
    /// A listing stopped early at its watermark (§5.2).
    pub(crate) early_stop: bool,
    pub(crate) new_count: usize,
    pub(crate) stale_count: usize,
    pub(crate) empty_count: usize,
    /// Listed rows that were `fetched` and unchanged.
    pub(crate) skipped_existing: usize,
    pub(crate) synced: usize,
    pub(crate) scraped: usize,
    pub(crate) kept_captured: usize,
    /// Reads that failed, by id.
    pub(crate) failures: BTreeMap<String, BackfillFailure>,
    pub(crate) stop: Option<SweepStop>,
    pub(crate) listing_source: Option<String>,
    /// Queued conversations the sweep did not read (§7: never "skipped").
    pub(crate) deferred_count: usize,
    /// Reads the host deferred without a throttle stop (its time budget).
    pub(crate) stop_deferred: usize,
    pub(crate) throttle_stop: Option<(BackfillThrottleStop, DateTime<Utc>)>,
    pub(crate) saw_429: bool,
    /// A listing page after the first failed; the listing is incomplete.
    pub(crate) listing_error: Option<String>,
    /// The account's throttle window was open: the sweep did not run (or
    /// stopped after the first listing response, when only the host could
    /// name the account). Its stored state is left as it is.
    pub(crate) account_window: Option<String>,
    /// For a sweep that did not run: the deferred count the account recorded.
    pub(crate) recorded_deferred: u64,
    /// The email change this sweep re-keyed (§4.1.2), if it did.
    pub(crate) account_rekeyed: Option<AccountRekeyRecord>,
}

/// Run one sweep. Never fails: what went wrong is in [`SyncSweep::stop`].
pub(crate) async fn run_sweep(
    store: &EncryptedChatHistoryStore,
    settings: &SweepSettings<'_>,
) -> SyncSweep {
    let mut sweep = SyncSweep {
        account_email: settings.metadata_email.map(String::from),
        ..SyncSweep::default()
    };
    let mut host = BackfillHostSession::new(settings.profile_path);
    if let Err(stop) = sweep_with_host(store, settings, &mut host, &mut sweep).await {
        sweep.stop = Some(stop);
    }
    host.close().await;
    sweep
}

/// The open throttle window of an account's recorded state, if any.
fn open_window(state: &BackfillSweepState, now: DateTime<Utc>) -> Option<String> {
    let until = state.throttled_until.as_deref()?;
    let parsed = DateTime::parse_from_rfc3339(until).ok()?.with_timezone(&Utc);
    (parsed > now).then(|| until.to_string())
}

/// Providers whose email comes only from the provider session
/// (`specs/Chat-History-Sync-State.md` §4.1.1): ChatGPT `user.email`, Claude
/// `account.email_address`.
const SESSION_EMAIL_PROVIDERS: [&str; 2] = ["chatgpt", "claude"];

/// The profile's recorded email for a sweep whose provider reported none,
/// when §4.1.1 allows it.
///
/// - ChatGPT and Claude: only when the session gave a provider user id, and
///   the `chat_sync_accounts` rows recording that user id for the provider
///   all have the account key of the recorded email, and at least one does.
///   A recorded email is otherwise not evidence of the signed-in account: it
///   may be another provider's, or the previous session's.
/// - Gemini and Grok: the recorded email (the login label is their only
///   source, and it gave none this time).
async fn recorded_email_fallback(
    store: &EncryptedChatHistoryStore,
    provider: &str,
    recorded: Option<&str>,
    provider_user_id: Option<&str>,
) -> Result<Option<String>, SweepStop> {
    let Some(recorded) = recorded.map(str::trim).filter(|e| !e.is_empty()) else {
        return Ok(None);
    };
    if !SESSION_EMAIL_PROVIDERS.contains(&provider) {
        return Ok(Some(recorded.to_string()));
    }
    let Some(user_id) = provider_user_id else {
        return Ok(None);
    };
    let keys = store
        .sync_accounts_with_user_id(provider, user_id)
        .await
        .map_err(|e| SweepStop::store("read the recorded accounts", &e))?;
    let expected = account_key_for_email(Some(recorded));
    let confirmed = !keys.is_empty() && keys.iter().all(|key| *key == expected);
    Ok(confirmed.then(|| recorded.to_string()))
}

fn pacing(settings: &SweepSettings<'_>, sweep: &SyncSweep) -> BackfillPacing {
    BackfillPacing {
        request_spacing_ms: settings.request_spacing_ms,
        throttled_earlier: sweep.saw_429,
    }
}

/// One listing page, with one restart of a host that died (spec §5: the CLI
/// starts a new host and continues from the store).
async fn list_page(
    host: &mut BackfillHostSession,
    settings: &SweepSettings<'_>,
    request: &EnvelopePageRequest,
    pacing: BackfillPacing,
) -> anyhow::Result<EnvelopePageResponse> {
    match host.list_envelopes(settings.provider, request, pacing, settings.timeout).await {
        Err(err) if cloud_coding::automation_rpc_error(&err).is_none() => {
            tracing::warn!(error = %format!("{err:#}"), "automation host failed; starting a new one");
            host.restart().await;
            host.list_envelopes(settings.provider, request, pacing, settings.timeout).await
        }
        other => other,
    }
}

/// One read, with one restart of a host that died.
async fn fetch_one(
    host: &mut BackfillHostSession,
    settings: &SweepSettings<'_>,
    item: &FetchItem,
    pacing: BackfillPacing,
) -> anyhow::Result<FetchConversationsResponse> {
    let items = std::slice::from_ref(item);
    match host
        .fetch_conversations(settings.provider, items, pacing, settings.timeout)
        .await
    {
        Err(err) if cloud_coding::automation_rpc_error(&err).is_none() => {
            tracing::warn!(error = %format!("{err:#}"), "automation host failed; starting a new one");
            host.restart().await;
            host.fetch_conversations(settings.provider, items, pacing, settings.timeout)
                .await
        }
        other => other,
    }
}

/// The `account-email-changed` stop, naming the condition that failed
/// (`specs/Chat-History-Sync-State.md` §4.1.2).
fn email_changed_stop(
    provider: &str,
    old_key: Option<&str>,
    new_email: &str,
    why: &str,
) -> SweepStop {
    let change = match old_key {
        Some(k) => format!(
            "this {provider} account was recorded as {}, and the session now reports {new_email}",
            email_of_account_key(k).unwrap_or(k)
        ),
        None => format!(
            "the session now reports {new_email} for a {provider} account recorded under another \
             email"
        ),
    };
    SweepStop::identity(
        SweepReason::AccountEmailChanged,
        format!(
            "the account's email changed: {change}; it was not re-keyed automatically because \
             {why}, so nothing was recorded"
        ),
    )
}

/// §4.1.2: the session reported user id `user_id` with the account key `key`.
/// When the store records the user id under one other key, unambiguously,
/// the account's rows are re-keyed to `key` and the sweep goes on; when the
/// match is ambiguous, the sweep stops `account-email-changed` and records
/// nothing. After a re-key, the other profiles the store tied to the account
/// record the new email.
// A re-key is reported on stderr with the sweep's other progress lines.
#[allow(clippy::disallowed_methods)]
async fn handle_email_change(
    store: &EncryptedChatHistoryStore,
    settings: &SweepSettings<'_>,
    user_id: &str,
    key: &str,
    reported: Option<&str>,
    sweep: &mut SyncSweep,
) -> Result<(), SweepStop> {
    let provider = settings.provider;
    let new_email = email_of_account_key(key).unwrap_or(key).to_string();
    let from_key = match store
        .account_email_change(provider, user_id, key)
        .await
        .map_err(|e| SweepStop::store("read the recorded accounts", &e))?
    {
        AccountEmailChange::Unchanged => return Ok(()),
        AccountEmailChange::Ambiguous(why) => {
            return Err(email_changed_stop(
                provider,
                why.old_account_key(),
                &new_email,
                &why.describe(),
            ));
        }
        AccountEmailChange::Rekey { from_account_key } => from_account_key,
    };
    // Condition 1: only an email the session reported moves an account. A
    // recorded email is accepted only for the key the user id is recorded
    // under (§4.1.1), so this holds by construction; it is still checked.
    let Some(reported) = reported else {
        return Err(email_changed_stop(
            provider,
            Some(&from_key),
            &new_email,
            "the new email was not reported by the provider session",
        ));
    };
    if !SESSION_EMAIL_PROVIDERS.contains(&provider) {
        return Err(email_changed_stop(
            provider,
            Some(&from_key),
            &new_email,
            "only ChatGPT and Claude accounts are re-keyed by their user id",
        ));
    }
    let request = AccountRekeyRequest {
        provider,
        provider_user_id: user_id,
        new_email: reported,
        profile_name: settings.profile_name,
        now: Utc::now(),
    };
    match store
        .rekey_account(&request)
        .await
        .map_err(|e| SweepStop::store("re-key the account whose email changed", &e))?
    {
        // Another sweep of the account re-keyed it first (§4.1.2 "What moves").
        AccountRekeyResult::Unchanged => Ok(()),
        AccountRekeyResult::Ambiguous(why) => Err(email_changed_stop(
            provider,
            why.old_account_key(),
            &new_email,
            &why.describe(),
        )),
        AccountRekeyResult::Rekeyed(outcome) => {
            let record = outcome.record;
            crate::chat_history_cmd::rewrite_rekeyed_profile_emails(
                &outcome.tied_profiles,
                settings.profile_name,
                provider,
                record.from_email(),
                record.to_email(),
            );
            if settings.progress {
                eprintln!(
                    "[chat-history]   -> account email changed: {} -> {}; moved {} conversation(s) \
                     and {} session(s), merged {}",
                    record.from_email(),
                    record.to_email(),
                    record.conversations_moved,
                    record.sessions_moved,
                    record.sessions_merged
                );
            }
            sweep.account_rekeyed = Some(record);
            Ok(())
        }
    }
}

// Progress lines go to stderr, as the rest of the backfill's do.
#[allow(clippy::disallowed_methods)]
async fn sweep_with_host(
    store: &EncryptedChatHistoryStore,
    settings: &SweepSettings<'_>,
    host: &mut BackfillHostSession,
    sweep: &mut SyncSweep,
) -> Result<(), SweepStop> {
    let provider = settings.provider;
    let initial_key = settings
        .metadata_email
        .map(|email| account_key_for_email(Some(email)))
        .filter(|key| !key.is_empty());

    // The account's throttle window (§4.2 "Throttle state"): every profile of
    // the account shares it. A window that cannot be read is never taken to
    // be closed.
    if let (Some(key), false) = (&initial_key, settings.ignore_throttle) {
        let state = store
            .get_account_throttle(provider, key)
            .await
            .map_err(|e| SweepStop::store("read the account's throttle window", &e))?;
        if let Some(until) = open_window(&state, Utc::now()) {
            sweep.account_key = Some(key.clone());
            sweep.account_window = Some(until);
            sweep.recorded_deferred = state.deferred_count;
            return Ok(());
        }
    }

    // --- Envelope sync: the first page names the account and its contexts.
    let started = Utc::now();
    let first = list_page(
        host,
        settings,
        &EnvelopePageRequest::default(),
        pacing(settings, sweep),
    )
    .await
    .map_err(|e| SweepStop::from_rpc(&e, HostRequest::Listing))?;
    sweep.listing_source = Some(first.listing_source.clone().unwrap_or_else(|| "api".into()));
    let provider_user_id = first
        .provider_user_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(String::from);
    // §4.1.1: the email the provider reported, else the profile's recorded
    // one where the rules allow it. Only a reported email is recorded.
    let reported = first
        .account_email
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .map(String::from);
    let email = match &reported {
        Some(email) => Some(email.clone()),
        None => {
            recorded_email_fallback(
                store,
                provider,
                settings.metadata_email,
                provider_user_id.as_deref(),
            )
            .await?
        }
    };
    sweep.account_email = email.clone();
    let Some(email) = email else {
        return Err(SweepStop::identity(
            SweepReason::AccountUnknown,
            "account identity unknown: the provider session names no account email, and the \
             profile's recorded email cannot be confirmed for this session, so nothing was read \
             or recorded"
                .to_string(),
        ));
    };
    sweep.resolved_email = Some(email.to_lowercase());
    let key = account_key_for_email(Some(&email));
    if let Some(user_id) = &provider_user_id {
        handle_email_change(store, settings, user_id, &key, reported.as_deref(), sweep).await?;
    }
    sweep.account_key = Some(key.clone());
    if let Some(reported) = &reported {
        persist_profile_metadata_email(settings.profile_path, provider, reported);
    }
    if initial_key.as_deref() != Some(key.as_str()) && !settings.ignore_throttle {
        let state = store
            .get_account_throttle(provider, &key)
            .await
            .map_err(|e| SweepStop::store("read the account's throttle window", &e))?;
        if let Some(until) = open_window(&state, Utc::now()) {
            sweep.account_window = Some(until);
            sweep.recorded_deferred = state.deferred_count;
            return Ok(());
        }
    }

    let contexts: Vec<String> = first
        .contexts
        .clone()
        .filter(|c| !c.is_empty())
        .unwrap_or_else(|| vec![DEFAULT_CONTEXT.to_string()]);
    let page_listing = sweep.listing_source.as_deref() == Some("page");
    let account = Account {
        key: &key,
        email: &email,
        contexts: &contexts,
        provider_user_id: provider_user_id.as_deref(),
    };

    let listing_finished = if WHOLE_LISTING_PROVIDERS.contains(&provider) || page_listing {
        whole_listing(
            store,
            settings,
            &account,
            first,
            started,
            page_listing,
            sweep,
        )
        .await?
    } else {
        paged_listings(store, settings, host, &account, first, started, sweep).await?
    };
    if settings.progress {
        eprintln!(
            "[chat-history]   -> listed {} conversation(s): {} new, {} changed{}{}",
            sweep.listed.len(),
            sweep.new_count,
            sweep.stale_count,
            if sweep.early_stop {
                "; stopped early at the watermark"
            } else {
                ""
            },
            if sweep.listing_complete {
                "; complete"
            } else {
                ""
            }
        );
    }

    // --- Body fetch.
    let queue = store
        .sync_fetch_queue(
            provider,
            &key,
            settings.profile_name,
            &SyncQueueOptions {
                force: settings.force,
                retry_unreadable: settings.retry_unreadable,
                unversioned_refresh: settings.unversioned_refresh,
                now: Utc::now(),
            },
        )
        .await
        .map_err(|e| SweepStop::store("compute the read queue", &e))?;
    sweep.deferred_count = queue.len();
    if !listing_finished {
        // A throttle stop while listing: nothing more is sent (§6.6).
        return Ok(());
    }
    let mut settled = 0usize;
    for item in queue.iter().take(settings.limit) {
        let fetch = FetchItem {
            id: item.conversation_id.clone(),
            account_context: item.contexts.first().cloned(),
            other_contexts: item.contexts.iter().skip(1).cloned().collect(),
        };
        let answer = match fetch_one(host, settings, &fetch, pacing(settings, sweep)).await {
            Ok(answer) => answer,
            Err(err) => {
                sweep.deferred_count = queue.len() - settled;
                return Err(SweepStop::from_rpc(&err, HostRequest::Read));
            }
        };
        let read_at = Utc::now();
        let outcome =
            store_read(store, settings, &key, &email, item, &answer, read_at, sweep).await;
        if let Err(stop) = outcome {
            sweep.deferred_count = queue.len() - settled;
            return Err(stop);
        }
        let deferred = answer.deferred.contains(&item.conversation_id);
        if !deferred {
            settled += 1;
        }
        sweep.deferred_count = queue.len() - settled;
        if let Some(stop) = answer.throttle_stop {
            sweep.saw_429 |= stop.status == 429;
            sweep.throttle_stop = Some((stop, Utc::now()));
            break;
        }
        if deferred {
            sweep.stop_deferred += 1;
        }
    }
    if settings.progress {
        eprintln!(
            "[chat-history]   -> read {} of {} queued ({} stored, {} empty, {} failed)",
            settled,
            queue.len(),
            sweep.synced,
            sweep.empty_count,
            sweep.failures.len()
        );
    }
    Ok(())
}

/// The account a sweep lists.
struct Account<'a> {
    key: &'a str,
    email: &'a str,
    contexts: &'a [String],
    provider_user_id: Option<&'a str>,
}

impl Account<'_> {
    fn rank(&self, context: &str) -> i64 {
        self.contexts
            .iter()
            .position(|c| c == context)
            .map_or(self.contexts.len() as i64, |i| i as i64)
    }
}

/// Commit one page and add it to the sweep's counts.
async fn commit_page(
    store: &EncryptedChatHistoryStore,
    settings: &SweepSettings<'_>,
    account: &Account<'_>,
    default_context: &str,
    page: &EnvelopePageResponse,
    sweep: &mut SyncSweep,
) -> Result<PageComparison, SweepStop> {
    let items: Vec<EnvelopeInput> = page
        .items
        .iter()
        .map(|item| {
            let context = item
                .account_context
                .clone()
                .filter(|c| !c.is_empty())
                .unwrap_or_else(|| default_context.to_string());
            EnvelopeInput {
                id: item.id.clone(),
                title: item.title.clone(),
                model: item.model.clone(),
                created_at: canonical_remote_time(item.created_at.as_deref()),
                updated_at: canonical_remote_time(item.updated_at.as_deref()),
                archived: item.archived,
                context_rank: account.rank(&context),
                account_context: context,
            }
        })
        .collect();
    let comparison = store
        .apply_envelope_page(&EnvelopePage {
            provider: settings.provider,
            account_key: account.key,
            profile_name: settings.profile_name,
            account_email: Some(account.email),
            items: &items,
            listed_at: Utc::now(),
        })
        .await
        .map_err(|e| SweepStop::store("store a listing page", &e))?;
    for item in &items {
        sweep.listed.insert(sync_conversation_id(settings.provider, &item.id));
    }
    sweep.new_count += comparison.new_count as usize;
    sweep.stale_count += (comparison.stale_count + comparison.revived_count) as usize;
    sweep.skipped_existing += comparison.unchanged_fetched_count as usize;
    Ok(comparison)
}

/// Record a throttle stop received with a listing page.
fn note_throttle(sweep: &mut SyncSweep, stop: BackfillThrottleStop) {
    sweep.saw_429 |= stop.status == 429;
    sweep.throttle_stop = Some((stop, Utc::now()));
}

/// Claude and Gemini (and any page listing): one page is the whole listing
/// of every context (spec §5.6, §5.7). Returns whether the sweep may go on
/// to read.
async fn whole_listing(
    store: &EncryptedChatHistoryStore,
    settings: &SweepSettings<'_>,
    account: &Account<'_>,
    page: EnvelopePageResponse,
    started: DateTime<Utc>,
    page_listing: bool,
    sweep: &mut SyncSweep,
) -> Result<bool, SweepStop> {
    for context in account.contexts {
        store
            .record_sync_listing_started(
                settings.provider,
                account.key,
                context,
                started,
                account.provider_user_id,
            )
            .await
            .map_err(|e| SweepStop::store("record the listing start", &e))?;
    }
    commit_page(store, settings, account, &account.contexts[0], &page, sweep).await?;
    if let Some(stop) = page.throttle_stop {
        note_throttle(sweep, stop);
        return Ok(false);
    }
    // A page listing is never complete (§5.2, §5.4).
    if !page.end || page_listing {
        return Ok(true);
    }
    let completed = Utc::now();
    for context in account.contexts {
        let count = page
            .items
            .iter()
            .filter(|i| i.account_context.as_deref().unwrap_or(&account.contexts[0]) == context)
            .count();
        store
            .record_complete_listing(&CompleteListing {
                provider: settings.provider,
                account_key: account.key,
                account_context: context,
                started_at: started,
                completed_at: completed,
                count: count as u64,
                order_held: true,
                // Until the live check confirms that Claude's listing is not
                // capped, a Claude listing marks nothing gone (§5.4).
                may_mark_gone: settings.provider != "claude",
            })
            .await
            .map_err(|e| SweepStop::store("record a complete listing", &e))?;
    }
    sweep.listing_complete = true;
    Ok(true)
}

/// How one paged listing ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ListingEnd {
    /// Reached the end without a shift; `order_held` when no page broke the order.
    Complete { order_held: bool },
    /// Stopped early at the watermark.
    EarlyStop,
    /// Ended without being complete (a shift, the host's page cap).
    Incomplete,
    /// The provider throttled the account.
    Throttled,
    /// A page after the first failed.
    Failed,
}

/// ChatGPT and Grok: every context's listings, page by page. Returns whether
/// the sweep may go on to read.
async fn paged_listings(
    store: &EncryptedChatHistoryStore,
    settings: &SweepSettings<'_>,
    host: &mut BackfillHostSession,
    account: &Account<'_>,
    first: EnvelopePageResponse,
    started: DateTime<Utc>,
    sweep: &mut SyncSweep,
) -> Result<bool, SweepStop> {
    let mut first = Some(first);
    let mut all_complete = true;
    let kinds: &[bool] = if settings.provider == "chatgpt" {
        &[false, true]
    } else {
        &[false]
    };
    for context in account.contexts {
        let context_started = if first.is_some() { started } else { Utc::now() };
        let state = store
            .get_sync_account_state(settings.provider, account.key, context)
            .await
            .map_err(|e| SweepStop::store("read the listing state", &e))?
            .unwrap_or_else(|| SyncAccountState {
                listing_trusted: true,
                ..SyncAccountState::default()
            });
        store
            .record_sync_listing_started(
                settings.provider,
                account.key,
                context,
                context_started,
                account.provider_user_id,
            )
            .await
            .map_err(|e| SweepStop::store("record the listing start", &e))?;
        let full_due = settings.full_listing
            || state
                .last_listing_completed_at
                .as_deref()
                .and_then(parse_chat_timestamp)
                .is_none_or(|at| at + settings.full_listing_interval <= Utc::now());
        let mut context_ids = BTreeSet::new();
        let mut context_complete = true;
        let mut order_held = true;
        for &archived in kinds {
            let first_page = first.take();
            let end = one_listing(
                store,
                settings,
                host,
                account,
                context,
                archived,
                &state,
                full_due,
                first_page,
                &mut context_ids,
                sweep,
            )
            .await?;
            match end {
                ListingEnd::Complete { order_held: held } => order_held &= held,
                ListingEnd::EarlyStop | ListingEnd::Incomplete => context_complete = false,
                ListingEnd::Throttled => return Ok(false),
                ListingEnd::Failed => {
                    // The listing is incomplete; what it stored stays, and
                    // the sweep goes on to read.
                    return Ok(true);
                }
            }
        }
        if context_complete {
            store
                .record_complete_listing(&CompleteListing {
                    provider: settings.provider,
                    account_key: account.key,
                    account_context: context,
                    started_at: context_started,
                    completed_at: Utc::now(),
                    count: context_ids.len() as u64,
                    order_held,
                    may_mark_gone: true,
                })
                .await
                .map_err(|e| SweepStop::store("record a complete listing", &e))?;
        } else {
            all_complete = false;
        }
    }
    sweep.listing_complete = all_complete;
    Ok(true)
}

/// One listing (one context; at ChatGPT the default or the archived one),
/// page by page (spec §5.1–§5.3).
#[allow(clippy::too_many_arguments)]
async fn one_listing(
    store: &EncryptedChatHistoryStore,
    settings: &SweepSettings<'_>,
    host: &mut BackfillHostSession,
    account: &Account<'_>,
    context: &str,
    archived: bool,
    state: &SyncAccountState,
    full_due: bool,
    mut first_page: Option<EnvelopePageResponse>,
    context_ids: &mut BTreeSet<String>,
    sweep: &mut SyncSweep,
) -> Result<ListingEnd, SweepStop> {
    let provider = settings.provider;
    let listing_started = Utc::now();
    let watermark = if archived {
        state.archived_watermark.as_deref()
    } else {
        state.watermark.as_deref()
    };
    let stop_below = watermark
        .and_then(parse_chat_timestamp)
        .map(|w| w - WATERMARK_MARGIN)
        .filter(|_| EARLY_STOP_PROVIDERS.contains(&provider) && state.listing_trusted && !full_due);
    let shift_check = provider == "chatgpt";
    let mut cursor: Option<String> = None;
    let mut page_index = 0usize;
    let mut prev_time: Option<DateTime<Utc>> = None;
    let mut prev_last_id: Option<String> = None;
    let mut violated = false;
    let mut shifted = false;
    let mut first_newest: Option<DateTime<Utc>> = None;
    loop {
        let page = match first_page.take() {
            Some(page) => page,
            None => {
                let request = EnvelopePageRequest {
                    context: Some(context.to_string()),
                    archived,
                    page_cursor: cursor.clone(),
                };
                match list_page(host, settings, &request, pacing(settings, sweep)).await {
                    Ok(page) => page,
                    Err(err) => {
                        // A signed-out page ends the sweep; any other
                        // failure of a later page ends only the listing.
                        let stop = SweepStop::from_rpc(&err, HostRequest::Listing);
                        if stop.reason == SweepReason::SignedOut {
                            return Err(stop);
                        }
                        sweep.listing_error = Some(format!("{err:#}"));
                        return Ok(ListingEnd::Failed);
                    }
                }
            }
        };
        let times: Vec<Option<DateTime<Utc>>> = page
            .items
            .iter()
            .map(|i| i.updated_at.as_deref().and_then(parse_chat_timestamp))
            .collect();
        // §5.3: the overlap item `X` (the previous page's last) must be on
        // this page; the items up to it were listed already.
        let mut fresh_from = 0usize;
        if page_index > 0 && shift_check {
            if let Some(x) = &prev_last_id {
                match page.items.iter().position(|i| i.id == *x) {
                    Some(pos) => fresh_from = pos + 1,
                    None => shifted = true,
                }
            }
        }
        // §5.3: newest first, across pages too; equal times are allowed.
        let mut violated_here = false;
        for time in times.iter().skip(fresh_from).flatten() {
            if prev_time.is_some_and(|prev| truncate_ms(*time) > truncate_ms(prev)) {
                violated_here = true;
            }
            prev_time = Some(*time);
        }
        let comparison = commit_page(store, settings, account, context, &page, sweep).await?;
        context_ids.extend(page.items.iter().map(|i| sync_conversation_id(provider, &i.id)));
        if violated_here && !violated {
            violated = true;
            store
                .record_sync_listing_untrusted(provider, account.key, context)
                .await
                .map_err(|e| SweepStop::store("record an order violation", &e))?;
        }
        if page_index == 0 {
            first_newest = times.iter().flatten().max().copied();
        }
        if let Some(stop) = page.throttle_stop {
            note_throttle(sweep, stop);
            return Ok(ListingEnd::Throttled);
        }
        prev_last_id = page.items.last().map(|i| i.id.clone());
        let clean = !violated && !shifted;
        if let Some(stop_below) = stop_below {
            let oldest = if times.iter().all(Option::is_some) {
                times.iter().flatten().min().copied()
            } else {
                None
            };
            if clean
                && comparison.all_known_unchanged()
                && oldest.is_some_and(|oldest| truncate_ms(oldest) < truncate_ms(stop_below))
            {
                record_watermark(
                    store,
                    settings,
                    account,
                    context,
                    archived,
                    first_newest,
                    listing_started,
                )
                .await?;
                sweep.early_stop = true;
                return Ok(ListingEnd::EarlyStop);
            }
        }
        if page.end {
            if shifted {
                return Ok(ListingEnd::Incomplete);
            }
            if !violated {
                record_watermark(
                    store,
                    settings,
                    account,
                    context,
                    archived,
                    first_newest,
                    listing_started,
                )
                .await?;
            }
            return Ok(ListingEnd::Complete {
                order_held: !violated,
            });
        }
        let Some(next) = page.next_page_cursor.clone() else {
            // The host's offset or page cap: not complete (§5.4).
            return Ok(ListingEnd::Incomplete);
        };
        cursor = Some(next);
        page_index += 1;
    }
}

/// Two times equal after truncation to milliseconds are equal (§4.5).
fn truncate_ms(at: DateTime<Utc>) -> String {
    format_chat_timestamp(at)
}

/// Move a listing's watermark after it ended cleanly (§5.2): the smaller of
/// its first page's newest update time and the local time it started.
async fn record_watermark(
    store: &EncryptedChatHistoryStore,
    settings: &SweepSettings<'_>,
    account: &Account<'_>,
    context: &str,
    archived: bool,
    first_newest: Option<DateTime<Utc>>,
    listing_started: DateTime<Utc>,
) -> Result<(), SweepStop> {
    let watermark = first_newest.map_or(listing_started, |newest| newest.min(listing_started));
    store
        .record_sync_watermark(
            settings.provider,
            account.key,
            context,
            archived,
            &format_chat_timestamp(watermark),
        )
        .await
        .map_err(|e| SweepStop::store("record the watermark", &e))
}

/// Commit one read's answer (spec §5.5): the thread with its sync row in one
/// transaction, or the empty read, or the failure.
#[allow(clippy::too_many_arguments)]
async fn store_read(
    store: &EncryptedChatHistoryStore,
    settings: &SweepSettings<'_>,
    key: &str,
    email: &str,
    item: &ah_local_db::chat_history::SyncQueueItem,
    answer: &FetchConversationsResponse,
    read_at: DateTime<Utc>,
    sweep: &mut SyncSweep,
) -> Result<(), SweepStop> {
    let provider = settings.provider;
    let pre_read = item.remote_updated_at.clone();
    let throttle_seen = answer.throttle_stop.is_some();
    for thread in &answer.threads {
        let conversation_id = sync_conversation_id(provider, &thread.id);
        let turns = build_chat_turns(&thread.turns, &thread.markdown);
        if turns.is_empty() {
            store
                .record_sync_empty(
                    provider,
                    key,
                    &conversation_id,
                    pre_read.as_deref(),
                    read_at,
                )
                .await
                .map_err(|e| SweepStop::store("record an empty read", &e))?;
            sweep.empty_count += 1;
            continue;
        }
        let session_id = item
            .session_id
            .clone()
            .unwrap_or_else(|| format!("{provider}:{}:{}", settings.profile_name, thread.id));
        let existing = match &item.session_id {
            Some(id) => store.get_session(id).await.ok().flatten(),
            None => None,
        };
        let times = resolve_session_times(thread, existing.as_ref(), read_at);
        let mut extra_metadata = BTreeMap::new();
        extra_metadata.insert("session_kind".to_string(), "chat".to_string());
        extra_metadata.insert(
            "profile_name".to_string(),
            settings.profile_name.to_string(),
        );
        extra_metadata.insert(
            TIMESTAMP_SOURCE_KEY.to_string(),
            times.source_str().to_string(),
        );
        extra_metadata.insert("account_email".to_string(), email.to_string());
        // Some reads carry no title (Grok, Gemini); the listing's sealed
        // envelope has the one the provider shows.
        let read_title = thread.title.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let title = match read_title {
            Some(title) => title.to_string(),
            None => store
                .sync_envelope_title(provider, key, &conversation_id)
                .await
                .ok()
                .flatten()
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| "(untitled)".to_string()),
        };
        let page_only = answer
            .failures
            .iter()
            .find(|f| {
                f.id == thread.id && f.kind.as_deref() == Some(SyncFailureKind::PageOnly.as_str())
            })
            .map(|f| SyncReadFailure {
                status: f.status,
                kind: SyncFailureKind::PageOnly,
            });
        let request = UpsertChatSessionRequest {
            session_id: session_id.clone(),
            provider: provider.to_string(),
            profile_name: settings.profile_name.to_string(),
            provider_conversation_id: Some(thread.id.clone()),
            origin: ChatOrigin::Human {
                surface: ChatSurface::Backfill,
            },
            cipher: ChatAeadCipher::Aes256Gcm,
            source: thread.source.clone(),
            created_at: times.created_at.clone(),
            updated_at: times.updated_at.clone(),
            payload: ChatConversationPayload {
                title,
                provider_url: thread.url.clone(),
                model: thread.model.clone().filter(|m| !m.trim().is_empty()),
                turns,
                extra_metadata,
            },
        };
        let stored = store
            .store_sync_read(
                &request,
                &SyncReadWrite {
                    provider: provider.to_string(),
                    account_key: key.to_string(),
                    conversation_id,
                    pre_read_remote_updated_at: pre_read.clone(),
                    read_at,
                    page_only,
                },
            )
            .await
            .map_err(|e| {
                SweepStop::with_reason(
                    SweepReason::StoreError,
                    format!("Failed to store session {session_id}: {e:#}"),
                )
            })?;
        match stored {
            SyncReadStored::Written { .. } => {
                sweep.synced += 1;
                if request.source.is_none() {
                    sweep.scraped += 1;
                }
            }
            SyncReadStored::KeptCaptured { .. } => sweep.kept_captured += 1,
            SyncReadStored::Unchanged { .. } => sweep.skipped_existing += 1,
        }
        sweep.failures.remove(&thread.id);
    }
    for empty in &answer.empty {
        store
            .record_sync_empty(
                provider,
                key,
                &sync_conversation_id(provider, &empty.id),
                pre_read.as_deref(),
                read_at,
            )
            .await
            .map_err(|e| SweepStop::store("record an empty read", &e))?;
        sweep.empty_count += 1;
    }
    for failure in &answer.failures {
        let kind = failure
            .kind
            .as_deref()
            .and_then(SyncFailureKind::parse)
            .unwrap_or_else(|| SyncFailureKind::from_status(failure.status));
        if kind == SyncFailureKind::PageOnly {
            continue;
        }
        sweep.saw_429 |= failure.status == 429;
        let reported = BackfillFailure {
            id: failure.id.clone(),
            status: failure.status,
            error: failure.error.clone(),
            account_context: failure.account_context.clone(),
        };
        // A read refused by rate limiting leaves the row as it was (§5.5):
        // the throttle window is the account's.
        if !reported.is_throttled(sweep.saw_429 || throttle_seen) {
            store
                .record_sync_failure(
                    provider,
                    key,
                    &sync_conversation_id(provider, &failure.id),
                    &SyncReadFailure {
                        status: failure.status,
                        kind,
                    },
                    read_at,
                )
                .await
                .map_err(|e| SweepStop::store("record a failed read", &e))?;
        }
        sweep.failures.insert(failure.id.clone(), reported);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rpc(code: i32, message: &str, data: Option<serde_json::Value>) -> anyhow::Error {
        anyhow::Error::new(cloud_coding::AutomationRpcError {
            code,
            message: message.to_string(),
            data,
        })
        .context("invented call context")
    }

    fn transport(kind: HostFailureKind, message: &str, secs: Option<u64>) -> anyhow::Error {
        anyhow::Error::new(cloud_coding::HostTransportError {
            kind,
            message: message.to_string(),
            timeout_secs: secs,
        })
    }

    /// HBR7 (`specs/Encrypted-Chat-History-Database.md` §6.5 "Reasons"): the
    /// reason comes from the code or the error's type; a message that names
    /// another reason changes nothing.
    #[test]
    #[serial_test::parallel(env)]
    fn reasons_follow_codes_and_types_not_messages() {
        use HostRequest::{Listing, Read};
        let mimic = "Not authenticated: timed out; browser unavailable; AuthenticationFailed";
        let cases = [
            (
                rpc(-32003, "invented signed-out page", None),
                Listing,
                SweepReason::SignedOut,
                None,
            ),
            (
                rpc(
                    -32006,
                    mimic,
                    Some(serde_json::json!({"stage": "attach", "timeoutMs": 29_001})),
                ),
                Read,
                SweepReason::BrowserUnreachable,
                Some(30),
            ),
            (
                rpc(-32603, mimic, None),
                Listing,
                SweepReason::ListingFailed,
                None,
            ),
            (rpc(-32603, mimic, None), Read, SweepReason::HostError, None),
            (
                rpc(-32001, mimic, None),
                Listing,
                SweepReason::HostError,
                None,
            ),
            (
                transport(HostFailureKind::NotReady, mimic, Some(120)),
                Listing,
                SweepReason::BrowserUnreachable,
                Some(120),
            ),
            (
                transport(HostFailureKind::Start, mimic, None),
                Read,
                SweepReason::BrowserUnreachable,
                None,
            ),
            (
                transport(HostFailureKind::Exited, mimic, None),
                Read,
                SweepReason::BrowserUnreachable,
                None,
            ),
            (
                transport(HostFailureKind::CallTimeout, "Not authenticated", Some(240)),
                Listing,
                SweepReason::TimedOut,
                Some(240),
            ),
            (
                anyhow::anyhow!("{mimic}"),
                Listing,
                SweepReason::HostError,
                None,
            ),
        ];
        for (err, request, reason, limit) in cases {
            assert_eq!(
                reason_of_host_failure(&err, request),
                (reason, limit),
                "{err:#}"
            );
            let stop = SweepStop::from_rpc(&err, request);
            assert_eq!(stop.outcome, SweepOutcome::of_reason(Some(reason)));
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn watermark_margin_is_ten_minutes() {
        assert_eq!(WATERMARK_MARGIN.num_seconds(), 600);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn open_windows() {
        let now = Utc::now();
        let state = |until: Option<String>| BackfillSweepState {
            throttled_until: until,
            ..BackfillSweepState::default()
        };
        assert!(open_window(&state(None), now).is_none());
        let later = (now + chrono::Duration::minutes(5)).to_rfc3339();
        assert_eq!(open_window(&state(Some(later.clone())), now), Some(later));
        let earlier = (now - chrono::Duration::minutes(5)).to_rfc3339();
        assert!(open_window(&state(Some(earlier)), now).is_none());
    }
}
