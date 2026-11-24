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
    AccountSighting, BackfillSweepState, ChatAeadCipher, ChatConversationPayload, ChatOrigin,
    ChatSessionAccount, ChatSurface, CompleteListing, EnvelopeInput, EnvelopePage, PageComparison,
    SweepReason, SyncAccountState, SyncFailureKind, SyncQueueOptions, SyncReadFailure,
    SyncReadStored, SyncReadWrite, UpsertChatSessionRequest, account_key_for_id,
    canonical_remote_time, format_chat_timestamp, is_valid_provider_account_id,
    parse_chat_timestamp, sync_conversation_id,
};
use ah_local_db::history::{ChatSessionStore, ChatSyncState};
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
    /// The account of the profile's newest sweep that obtained an id
    /// (`last_account_key`, spec §7.1), whose throttle window is checked
    /// before the sweep starts (§4.2 "Throttle state").
    pub(crate) last_account_key: Option<&'a str>,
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
            cloud_coding::RPC_ACCOUNT_ID_UNAVAILABLE => (SweepReason::AccountIdUnavailable, None),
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
    /// Nothing of the account may be recorded but the profile's outcome
    /// (spec §4.1.1 and §7.1: no valid account id, or the account changed
    /// during the sweep).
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
            write_nothing: reason == SweepReason::AccountIdUnavailable,
            ..Self::with_reason(reason, format!("{err:#}"))
        }
    }

    /// A stop about the account's identity (spec §4.1.1): nothing of the
    /// result that caused it is recorded.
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
    /// The account's label (spec §4.1.3): the email the session reported,
    /// else the one the store records for the account.
    pub(crate) account_email: Option<String>,
    /// The account key, `id:<provider account id>`, once the host reported a
    /// valid id (spec §4.1.1); the profile's recorded `last_account_key`.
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
    /// The account's `chat_accounts` row and label were recorded with this
    /// sweep's first committed page (spec §4.1.3).
    account_recorded: bool,
}

/// Run one sweep. Never fails: what went wrong is in [`SyncSweep::stop`].
pub(crate) async fn run_sweep(
    store: &dyn ChatSessionStore,
    settings: &SweepSettings<'_>,
) -> SyncSweep {
    let mut sweep = SyncSweep::default();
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

/// The sync state of `store` (accounts, listings, sync rows, throttles): the
/// part of the chat-session seam that touches no session record.
fn sync_of(store: &dyn ChatSessionStore) -> Result<ChatSyncState<'_>, SweepStop> {
    store.sync_state().map_err(|e| SweepStop::store("open the sync state", &e))
}

/// The open throttle window of `(provider, account_key)`, if any, with the
/// deferred count it recorded. A window that cannot be read is never taken
/// to be closed.
async fn account_window(
    store: &dyn ChatSessionStore,
    provider: &str,
    account_key: &str,
) -> Result<Option<(String, u64)>, SweepStop> {
    let state = sync_of(store)?
        .get_account_throttle(provider, account_key)
        .await
        .map_err(|e| SweepStop::store("read the account's throttle window", &e))?;
    Ok(open_window(&state, Utc::now()).map(|until| (until, state.deferred_count)))
}

/// The account id a result carries, checked (spec §4.1.1, §4.1.2): the host
/// validated it, and the CLI checks the same per-provider shape again before
/// anything is keyed by it (`is_valid_provider_account_id`), so no other
/// value can become an account key. A result without a valid id is the
/// sweep's end: `account-id-unavailable`, and nothing of it is recorded.
fn result_account_id(provider: &str, reported: Option<&str>) -> Result<String, SweepStop> {
    match reported.map(str::trim).filter(|id| !id.is_empty()) {
        Some(id) if is_valid_provider_account_id(provider, id) => Ok(id.to_string()),
        Some(_) => Err(SweepStop::identity(
            SweepReason::AccountIdUnavailable,
            format!(
                "the {provider} session reported an account id of another shape, so nothing was \
                 recorded (Chat-History-Sync-State.md §4.1.2)"
            ),
        )),
        None => Err(SweepStop::identity(
            SweepReason::AccountIdUnavailable,
            format!(
                "the {provider} session reported no account id, so nothing was recorded \
                 (Chat-History-Sync-State.md §4.1.1)"
            ),
        )),
    }
}

/// Check that a later result names the account the sweep started with
/// (spec §4.1.1 "The account must not change during a sweep"). One that names
/// another is not recorded, and the sweep ends `account-changed`; what earlier
/// results committed stays.
fn same_account(provider: &str, sweep_id: &str, reported: Option<&str>) -> Result<(), SweepStop> {
    let id = result_account_id(provider, reported)?;
    if id == sweep_id {
        return Ok(());
    }
    Err(SweepStop::identity(
        SweepReason::AccountChanged,
        format!(
            "the signed-in {provider} account changed during the backfill (the host now reports \
             another account id), so its result was not recorded; the next backfill of the \
             profile records the new account"
        ),
    ))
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

// Progress lines go to stderr, as the rest of the backfill's do.
#[allow(clippy::disallowed_methods)]
async fn sweep_with_host(
    store: &dyn ChatSessionStore,
    settings: &SweepSettings<'_>,
    host: &mut BackfillHostSession,
    sweep: &mut SyncSweep,
) -> Result<(), SweepStop> {
    let provider = settings.provider;

    // The window of the profile's last account (§4.2 "Throttle state"):
    // every profile of the account shares it. A profile signed in to another
    // account since may wait for the old account's window.
    if let (Some(key), false) = (settings.last_account_key, settings.ignore_throttle) {
        if let Some((until, deferred)) = account_window(store, provider, key).await? {
            sweep.account_key = Some(key.to_string());
            sweep.account_window = Some(until);
            sweep.recorded_deferred = deferred;
            return Ok(());
        }
    }

    // --- Envelope sync: the first page names the account and its contexts.
    let started = Utc::now();
    let first = match list_page(
        host,
        settings,
        &EnvelopePageRequest::default(),
        pacing(settings, sweep),
    )
    .await
    {
        Ok(page) => page,
        // The request for the id was throttled (§4.1.1): a throttle stop
        // like any other. The sweep has no account, so only the profile's
        // window is recorded.
        Err(err) => match cloud_coding::throttled_account_id_request(&err) {
            Some(stop) => {
                note_throttle(sweep, stop);
                return Ok(());
            }
            None => return Err(SweepStop::from_rpc(&err, HostRequest::Listing)),
        },
    };
    // §4.1.1: no id, no sweep. Nothing of the result is recorded before the
    // sweep has its id.
    let account_id = result_account_id(provider, first.provider_account_id.as_deref())?;
    let key = account_key_for_id(&account_id);
    sweep.account_key = Some(key.clone());
    sweep.listing_source = Some(first.listing_source.clone().unwrap_or_else(|| "api".into()));
    let reported = first
        .account_email
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .map(str::to_lowercase);
    sweep.account_email = match &reported {
        Some(email) => Some(email.clone()),
        // The label the store records for the account, if any (§4.1.3).
        None => sync_of(store)?
            .get_chat_account(provider, &key)
            .await
            .map_err(|e| SweepStop::store("read the account", &e))?
            .and_then(|a| a.email),
    };
    // The account's window, once the host has named the account (§4.2).
    if settings.last_account_key != Some(key.as_str()) && !settings.ignore_throttle {
        if let Some((until, deferred)) = account_window(store, provider, &key).await? {
            sweep.account_window = Some(until);
            sweep.recorded_deferred = deferred;
            return Ok(());
        }
    }
    // The profile's label for the provider (§4.1.1): only a reported email.
    if let Some(reported) = &reported {
        persist_profile_metadata_email(settings.profile_path, provider, reported);
    }

    let contexts: Vec<String> = first
        .contexts
        .clone()
        .filter(|c| !c.is_empty())
        .unwrap_or_else(|| vec![DEFAULT_CONTEXT.to_string()]);
    let page_listing = sweep.listing_source.as_deref() == Some("page");
    let account = Account {
        key: &key,
        id: &account_id,
        reported_email: reported.as_deref(),
        contexts: &contexts,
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
    let queue = sync_of(store)?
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
    // The label sealed into a read's payload: the email the session was
    // captured under (§4.1.3).
    let label = sweep.account_email.clone();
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
                // A replacement host whose request for the id was throttled
                // (§4.1.1): a throttle stop; the rest is deferred.
                if let Some(stop) = cloud_coding::throttled_account_id_request(&err) {
                    note_throttle(sweep, stop);
                    break;
                }
                return Err(SweepStop::from_rpc(&err, HostRequest::Read));
            }
        };
        // Every result carries the session's id; a replacement host signed
        // in to another account is not recorded (§4.1.1).
        if let Err(stop) =
            same_account(provider, &account_id, answer.provider_account_id.as_deref())
        {
            sweep.deferred_count = queue.len() - settled;
            return Err(stop);
        }
        let read_at = Utc::now();
        let outcome = store_read(
            store,
            settings,
            &key,
            label.as_deref(),
            item,
            &answer,
            read_at,
            sweep,
        )
        .await;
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
    /// `id:<provider account id>`.
    key: &'a str,
    /// The provider account id the key was made of.
    id: &'a str,
    /// The email the session reported, for the account's label (§4.1.3).
    reported_email: Option<&'a str>,
    contexts: &'a [String],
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
    store: &dyn ChatSessionStore,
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
            // The sweep's first page records the account and its label
            // (§4.1.3), in the page's own transaction.
            sighting: (!sweep.account_recorded).then_some(AccountSighting {
                provider_account_id: account.id,
                email: account.reported_email,
            }),
            items: &items,
            listed_at: Utc::now(),
        })
        .await
        .map_err(|e| SweepStop::store("store a listing page", &e))?;
    sweep.account_recorded = true;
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
    store: &dyn ChatSessionStore,
    settings: &SweepSettings<'_>,
    account: &Account<'_>,
    page: EnvelopePageResponse,
    started: DateTime<Utc>,
    page_listing: bool,
    sweep: &mut SyncSweep,
) -> Result<bool, SweepStop> {
    for context in account.contexts {
        sync_of(store)?
            .record_sync_listing_started(settings.provider, account.key, context, started)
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
        sync_of(store)?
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
    store: &dyn ChatSessionStore,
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
        let state = sync_of(store)?
            .get_sync_account_state(settings.provider, account.key, context)
            .await
            .map_err(|e| SweepStop::store("read the listing state", &e))?
            .unwrap_or_else(|| SyncAccountState {
                listing_trusted: true,
                ..SyncAccountState::default()
            });
        sync_of(store)?
            .record_sync_listing_started(settings.provider, account.key, context, context_started)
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
            sync_of(store)?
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
    store: &dyn ChatSessionStore,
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
                    // Every result carries the session's account id; a page
                    // of another account is not recorded (§4.1.1).
                    Ok(page) => {
                        same_account(provider, account.id, page.provider_account_id.as_deref())?;
                        page
                    }
                    Err(err) => {
                        // A replacement host whose request for the id was
                        // throttled is a throttle stop (§4.1.1).
                        if let Some(stop) = cloud_coding::throttled_account_id_request(&err) {
                            note_throttle(sweep, stop);
                            return Ok(ListingEnd::Throttled);
                        }
                        // A signed-out page, or a replacement host that
                        // cannot name the account, ends the sweep; any other
                        // failure of a later page ends only the listing.
                        let stop = SweepStop::from_rpc(&err, HostRequest::Listing);
                        if matches!(
                            stop.reason,
                            SweepReason::SignedOut | SweepReason::AccountIdUnavailable
                        ) {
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
            sync_of(store)?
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
    store: &dyn ChatSessionStore,
    settings: &SweepSettings<'_>,
    account: &Account<'_>,
    context: &str,
    archived: bool,
    first_newest: Option<DateTime<Utc>>,
    listing_started: DateTime<Utc>,
) -> Result<(), SweepStop> {
    let watermark = first_newest.map_or(listing_started, |newest| newest.min(listing_started));
    sync_of(store)?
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
    store: &dyn ChatSessionStore,
    settings: &SweepSettings<'_>,
    key: &str,
    label: Option<&str>,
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
            sync_of(store)?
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
        // A conversation with no linked session gets a new one, whose id
        // carries the account (spec §6.4): `<provider>:<account_key>:<id>`.
        // Ids already stored keep their form; nothing parses them.
        let session_id = item
            .session_id
            .clone()
            .unwrap_or_else(|| format!("{provider}:{key}:{}", thread.id));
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
        if let Some(label) = label {
            extra_metadata.insert("account_email".to_string(), label.to_string());
        }
        // Some reads carry no title (Grok, Gemini); the listing's sealed
        // envelope has the one the provider shows.
        let read_title = thread.title.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let title = match read_title {
            Some(title) => title.to_string(),
            None => sync_of(store)?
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
            account: Some(ChatSessionAccount {
                account_key: key.to_string(),
                label: label.map(str::to_string),
            }),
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
        sync_of(store)?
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
            sync_of(store)?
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
                rpc(
                    -32007,
                    mimic,
                    Some(serde_json::json!({"check": "grok-user-id-cookie-mismatch"})),
                ),
                Read,
                SweepReason::AccountIdUnavailable,
                None,
            ),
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

    /// Spec §4.1.1 "A throttled id request": only `-32007` with
    /// `account-id-request-throttled` and a parsable `throttleStop` is a
    /// throttle stop; every other `-32007` is `account-id-unavailable`.
    #[test]
    #[serial_test::parallel(env)]
    fn a_throttled_account_id_request_is_a_throttle_stop() {
        let stop = serde_json::json!({ "status": 429, "retryAfterSecs": 3600 });
        let throttled = rpc(
            -32007,
            "AccountIdUnavailable",
            Some(serde_json::json!({
                "check": "account-id-request-throttled",
                "provider": "grok",
                "throttleStop": stop,
            })),
        );
        assert_eq!(
            cloud_coding::throttled_account_id_request(&throttled),
            Some(BackfillThrottleStop {
                status: 429,
                retry_after_secs: Some(3600),
            })
        );
        for other in [
            // Another check of the same code.
            rpc(
                -32007,
                "AccountIdUnavailable",
                Some(serde_json::json!({ "check": "grok-user-id-missing", "throttleStop": stop })),
            ),
            // The check without its stop.
            rpc(
                -32007,
                "AccountIdUnavailable",
                Some(serde_json::json!({ "check": "account-id-request-throttled" })),
            ),
            // The data of another code.
            rpc(
                -32603,
                "InternalError",
                Some(serde_json::json!({
                    "check": "account-id-request-throttled",
                    "throttleStop": stop,
                })),
            ),
            rpc(-32007, "AccountIdUnavailable", None),
        ] {
            assert_eq!(
                cloud_coding::throttled_account_id_request(&other),
                None,
                "{other:#}"
            );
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
