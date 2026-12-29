// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah chat-history` — backfill, list, search, inspect, and check status of the
//! local zstd-compressed, AEAD-encrypted chat history database (`daemon.sqlite`).

use std::collections::BTreeMap;
use std::path::Path;

use agent_browser_profiles::{resolve_base_dir, resolve_profile_dir, validate_profile_name};
use ah_local_db::chat_history::{
    BackfillOutcomeRecord, ChatOriginFilter, ChatRole, ChatSearchQuery, ChatTurn,
    DecryptedChatSession, EncryptedChatHistoryStore, SessionKindFilter, SweepReason,
    format_chat_timestamp, normalize_chat_timestamp, parse_chat_timestamp,
};
use ah_local_db::history::ChatSessionStore;
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use clap::{Args, Subcommand};
use serde::Serialize;

use crate::chat_history_staleness::{SessionStaleness, StalenessProbe};
use crate::cloud_coding::{self, ChatService};

/// Top-level `ah chat-history` CLI arguments.
#[derive(Args, Clone, Debug)]
#[command(
    about = "Backfill, list, search, and inspect the encrypted local chat history database",
    after_help = r#"EXAMPLES:
    # Backfill chat history across all providers and authenticated browser profiles
    ah chat-history backfill --service all --browser-profile all

    # Backfill a specific provider and email-named profile
    ah chat-history backfill --service gemini --browser-profile alice@example.com

    # List stored human conversations in the encrypted store
    ah chat-history list

    # Search encrypted conversations (FTS5 inside the encrypted database, BM25 ranking)
    ah chat-history search "Rust async trait"

    # Show a specific decrypted conversation transcript
    ah chat-history show gemini:alice@example.com:f081e451e9e11234

    # Whether history is syncing and what needs attention (--details: internals)
    ah chat-history status

    # Seal this device's chat history for another device of the same vault
    ah chat-history export --to-device workstation --output history.ahh

    # Send this device's chats to its hub's index (only what the hub lacks)
    ah chat-history sync --server my-hub

    # Verify a bundle on the receiving device, then import it
    ah chat-history import history.ahh --dry-run
    ah chat-history import history.ahh
"#
)]
pub struct ChatHistoryArgs {
    #[command(subcommand)]
    pub command: ChatHistoryCommands,
}

/// Subcommands under `ah chat-history`.
#[derive(Subcommand, Clone, Debug)]
pub enum ChatHistoryCommands {
    /// Download and index existing conversations from authenticated browser profiles
    /// into the local encrypted chat history store.
    Backfill(ChatHistoryBackfillArgs),
    /// List encrypted chat or coding sessions stored in the local database.
    List(ChatHistoryListArgs),
    /// Search encrypted chat and coding sessions: FTS5 inside the encrypted database, ranked by BM25.
    Search(ChatHistorySearchArgs),
    /// Decrypt and display the full transcript of a stored session.
    Show(ChatHistoryShowArgs),
    /// Whether history is syncing and what needs attention; store internals
    /// with --details.
    Status(ChatHistoryStatusArgs),
    /// Write chat sessions to an `AHH1` bundle sealed to this vault's identity
    /// key, for import on another device of the same vault.
    Export(crate::chat_history_bundle_cmd::ChatHistoryExportArgs),
    /// Verify an `AHH1` bundle of this vault and import its sessions.
    Import(crate::chat_history_bundle_cmd::ChatHistoryImportArgs),
    /// Send this device's chats to its hub's index, as sealed `AHH1`
    /// bundles; only chats the hub has not acknowledged since their last
    /// local write.
    Sync(crate::chat_history_hub_sync::ChatHistorySyncArgs),
    /// Set, remove or inspect the history passphrase the daemon accepts as a
    /// step-up.
    Passphrase(crate::data_access_cmd::PassphraseArgs),
}

/// Arguments for `ah chat-history backfill` (and `ah threads backfill`).
#[derive(Args, Clone, Debug)]
pub struct ChatHistoryBackfillArgs {
    /// Chat service to backfill (`chatgpt`, `claude`, `gemini`, `grok`, or `all`).
    #[arg(long, default_value = "all", value_name = "SERVICE")]
    pub service: String,

    /// Browser profile to backfill (profile name, account email, or `all`).
    #[arg(long, default_value = "all", value_name = "NAME")]
    pub browser_profile: String,

    /// Maximum number of conversations to extract per `(service, profile)` sweep.
    #[arg(long, default_value_t = 200, value_name = "N")]
    pub limit: u64,

    /// Re-read every listed conversation, as if each had changed (a
    /// page-scraped copy still never replaces a captured one).
    #[arg(long)]
    pub force: bool,

    /// List every account context to the end, without the early stop at the
    /// watermark (otherwise done every `[ask]
    /// backfill-full-listing-interval-days`, default 7).
    #[arg(long)]
    pub full_listing: bool,

    /// Read again the conversations parked as unreadable after repeated
    /// failures.
    #[arg(long)]
    pub retry_unreadable: bool,

    /// Least time in milliseconds between the starts of two requests to the
    /// provider (default: `[ask] backfill-request-spacing-ms`, else 2000; `0`
    /// turns the spacing off).
    #[arg(long, value_name = "MS")]
    pub request_spacing_ms: Option<u64>,

    /// Sweep a `(service, profile)` even while its last throttle window
    /// (`Retry-After`) is still open.
    #[arg(long)]
    pub ignore_throttle: bool,

    /// Per-(service, profile) browser automation timeout in seconds.
    #[arg(long, default_value_t = 240, value_name = "SECONDS")]
    pub timeout: u64,

    /// Output structured JSON summary.
    #[arg(long)]
    pub json: bool,

    /// Vault relay (server name or URL) to read a profile's latest pushed copy
    /// from when checking whether a signed-out session is stale (default: the
    /// server `ah credentials push` uses).
    #[arg(long, value_name = "NAME|URL")]
    pub vault_server: Option<String>,
}

/// Arguments for `ah chat-history list`.
#[derive(Args, Clone, Debug)]
pub struct ChatHistoryListArgs {
    /// Filter by provider (`chatgpt`, `claude`, `gemini`, `grok`, `coding`, or `all`).
    #[arg(long, value_name = "SERVICE")]
    pub service: Option<String>,

    /// Filter by browser profile name or account email.
    #[arg(long, value_name = "NAME")]
    pub browser_profile: Option<String>,

    /// Filter by origin (`human`, `agent-ask`, or `all`).
    #[arg(long, default_value = "human", value_name = "ORIGIN")]
    pub origin: String,

    /// Filter by session kind (`chat`, `coding`, or `all`).
    #[arg(long, default_value = "chat", value_name = "KIND")]
    pub kind: String,

    /// Maximum number of sessions to return.
    #[arg(long, default_value_t = 50, value_name = "N")]
    pub limit: usize,

    /// Output as JSON.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `ah chat-history search`.
#[derive(Args, Clone, Debug)]
pub struct ChatHistorySearchArgs {
    /// Search query (keywords, phrase, or substring).
    #[arg(value_name = "QUERY")]
    pub query: String,

    /// Filter by provider (`chatgpt`, `claude`, `gemini`, `grok`, `coding`, or `all`).
    #[arg(long, value_name = "SERVICE")]
    pub service: Option<String>,

    /// Filter by browser profile name or account email.
    #[arg(long, value_name = "NAME")]
    pub browser_profile: Option<String>,

    /// Filter by origin (`human`, `agent-ask`, or `all`).
    #[arg(long, default_value = "human", value_name = "ORIGIN")]
    pub origin: String,

    /// Filter by session kind (`chat`, `coding`, or `all`).
    #[arg(long, default_value = "all", value_name = "KIND")]
    pub kind: String,

    /// Maximum number of ranked search hits to return.
    #[arg(long, default_value_t = 20, value_name = "N")]
    pub limit: usize,

    /// Output as JSON.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `ah chat-history show`.
#[derive(Args, Clone, Debug)]
pub struct ChatHistoryShowArgs {
    /// Full `session_id` (e.g. `gemini:default:c_123`) or provider conversation ID.
    #[arg(value_name = "SESSION_ID")]
    pub session_id: String,

    /// Output as JSON.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `ah chat-history status`.
#[derive(Args, Clone, Debug)]
pub struct ChatHistoryStatusArgs {
    /// Also print the store internals (sizes, the search snapshot, sweeps
    /// with their errors, sync rows, the pre-HBR6 cursors).
    #[arg(long)]
    pub details: bool,

    /// Output as JSON (`--details` does not change it).
    #[arg(long)]
    pub json: bool,
}

/// `[history] key-storage` from the user's configuration
/// (`specs/Encrypted-Chat-History-Database.md` § "Key storage").
///
/// When the configuration cannot be loaded or the value is invalid the default
/// (`"os-store"`) applies, with a warning: it is the more restrictive choice,
/// and it never puts a key in a file the user did not ask for.
pub fn configured_history_key_storage() -> ah_local_db::ChatHistoryKeyStorage {
    let resolved = match crate::config::load_config(None, None, None) {
        Ok(config) => config.resolved_json,
        Err(err) => {
            tracing::warn!(error = %format!("{err:#}"), "could not load configuration; [history] key-storage defaults to \"os-store\"");
            return ah_local_db::ChatHistoryKeyStorage::OsStore;
        }
    };
    history_key_storage_from_resolved(&resolved)
}

/// `[history] key-storage` from a resolved configuration document.
pub fn history_key_storage_from_resolved(
    resolved: &serde_json::Value,
) -> ah_local_db::ChatHistoryKeyStorage {
    match ah_config_types::history::HistoryConfig::from_resolved(resolved) {
        Ok(section) => section.key_storage(),
        Err(err) => {
            tracing::warn!(error = %err, "[history] key-storage defaults to \"os-store\"");
            ah_local_db::ChatHistoryKeyStorage::OsStore
        }
    }
}

/// `[history] index-features` from the user's configuration
/// (`specs/Encrypted-Chat-History-Database.md`, "Index features are
/// configurable"): `None` when the section names none, the configuration
/// cannot be loaded or the value is invalid (with a warning), so the store
/// keeps the features it was built with rather than rebuilding on a typo.
pub fn configured_history_index_features()
-> Option<ah_domain_types::history_index_features::HistoryIndexFeatures> {
    let resolved = match crate::config::load_config(None, None, None) {
        Ok(config) => config.resolved_json,
        Err(err) => {
            tracing::warn!(error = %format!("{err:#}"), "could not load configuration; the history store keeps its index features");
            return None;
        }
    };
    match ah_config_types::history::HistoryConfig::from_resolved(&resolved) {
        Ok(section) => section.index_features(),
        Err(err) => {
            tracing::warn!(error = %err, "the history store keeps its index features");
            None
        }
    }
}

/// The loader of the daemon key for `database` (SDS3,
/// `specs/Encrypted-Chat-History-Database.md` § "Who loads the daemon key"):
/// the daemon key's storage policy with the host's `[history] key-storage`.
///
/// The storage is read from the host's own layers (system, user,
/// environment; [`crate::config::load_host_config`]), never a workspace's:
/// the daemon key is one per host, so the directory a process runs in must
/// not move it, and reading the host layers opens no database (a workspace's
/// configuration can read `daemon.sqlite`, whose key this is). The daemon
/// loads its key with this at start; every other `ah` process loads it
/// through [`daemon_database_key_loader_for_opener`].
pub fn host_daemon_database_key_loader(
    database: &std::path::Path,
) -> ah_local_db::ChatHistoryMasterKeyLoader {
    let storage = match crate::config::load_host_config() {
        Ok(config) => history_key_storage_from_resolved(&config.resolved_json),
        Err(err) => {
            tracing::warn!(error = %format!("{err:#}"), "could not load the host configuration; [history] key-storage defaults to \"os-store\"");
            ah_local_db::ChatHistoryKeyStorage::OsStore
        }
    };
    ah_local_db::history::migration::daemon_database_key_loader(storage, database)
}

/// The daemon-key loader an `ah` process that is not the daemon opens
/// `daemon.sqlite` with ([`ah_local_db::daemon_db_key::install_daemon_database_key_loader`]):
/// [`host_daemon_database_key_loader`], allowed to show a keystore dialog only
/// when a person runs the command in a terminal.
pub fn daemon_database_key_loader_for_opener(
    database: &std::path::Path,
) -> ah_local_db::ChatHistoryMasterKeyLoader {
    host_daemon_database_key_loader(database)
        .with_interaction(ah_local_db::KeystoreInteraction::of_command_line_process())
}

/// The chat history key source the CLI uses: the production loader for the
/// configured storage. There is no fallback key.
///
/// The OS store may show a dialog (the macOS Keychain asking whether this
/// build may use the key) only when a person runs the command in a terminal;
/// otherwise it refuses at once, and either way the wait is bounded
/// (`specs/Encrypted-Chat-History-Database.md` § "Keystore prompts and
/// updates").
pub fn history_key_source() -> std::sync::Arc<dyn ah_local_db::ChatHistoryKeySource> {
    std::sync::Arc::new(
        ah_local_db::ChatHistoryMasterKeyLoader::new(configured_history_key_storage())
            .with_interaction(ah_local_db::KeystoreInteraction::of_command_line_process()),
    )
}

/// How one `(provider, profile)` sweep ended
/// (`specs/Encrypted-Chat-History-Database.md` §6.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SweepOutcome {
    /// Every listed conversation that was not skipped was read; zero is valid
    /// for a signed-in account with no conversations.
    Ok,
    /// The profile is not signed in to the provider.
    NotAuthenticated,
    /// Rate limiting refused some reads, or stopped the sweep (§6.6).
    Throttled,
    /// Some listed conversations could not be read for another reason, or
    /// were stored page-scraped (without a source capture).
    Partial,
    /// The sweep failed for another reason.
    Error,
    /// Not attempted: the profile holds no cookies for the provider.
    NoCookies,
}

impl SweepOutcome {
    /// The outcome as the report spells it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::NotAuthenticated => "not-authenticated",
            Self::Throttled => "throttled",
            Self::Partial => "partial",
            Self::Error => "error",
            Self::NoCookies => "no-cookies",
        }
    }

    /// The outcome a reason implies (`specs/Encrypted-Chat-History-Database.md`
    /// §6.5 "Reasons"); no reason is `ok`.
    pub(crate) fn of_reason(reason: Option<SweepReason>) -> Self {
        match reason {
            None => Self::Ok,
            Some(SweepReason::SignedOut) => Self::NotAuthenticated,
            Some(SweepReason::NoCookies) => Self::NoCookies,
            Some(SweepReason::Throttled) => Self::Throttled,
            Some(SweepReason::Incomplete) => Self::Partial,
            Some(
                SweepReason::BrowserUnreachable
                | SweepReason::TimedOut
                | SweepReason::ListingFailed
                | SweepReason::AccountIdUnavailable
                | SweepReason::AccountChanged
                | SweepReason::StoreError
                | SweepReason::HostError,
            ) => Self::Error,
        }
    }

    /// The reason of an outcome that no stop explains: `throttled` and
    /// `partial` have one reason each, `ok` none. An `error` or
    /// `not-authenticated` outcome always comes with its stop's reason; read
    /// here it is `host-error` / `signed-out`.
    fn implied_reason(self) -> Option<SweepReason> {
        match self {
            Self::Ok => None,
            Self::NotAuthenticated => Some(SweepReason::SignedOut),
            Self::Throttled => Some(SweepReason::Throttled),
            Self::Partial => Some(SweepReason::Incomplete),
            Self::Error => Some(SweepReason::HostError),
            Self::NoCookies => Some(SweepReason::NoCookies),
        }
    }

    /// Whether a single-profile, single-provider run exits non-zero with it.
    fn fails_single_sweep(self) -> bool {
        match self {
            Self::NotAuthenticated | Self::Error => true,
            Self::Ok | Self::Throttled | Self::Partial | Self::NoCookies => false,
        }
    }
}

/// What besides failures decides a sweep's outcome (§6.6).
#[derive(Debug, Default, Clone, Copy)]
struct OutcomeSignals {
    /// The host stopped reading the account as throttled.
    throttle_stopped: bool,
    /// Page-scraped conversations stored.
    scraped: usize,
    /// The listing came from the page, not the endpoint.
    page_listing: bool,
    /// Listed conversations left unread without a throttle stop.
    deferred: usize,
}

/// The outcome of a sweep that ended with `failure` (if any) and left
/// `failures` unread, with the failed and throttled counts. The precedence
/// is `error` / `not-authenticated` (whichever ended the sweep), then
/// `throttled`, `partial`, `ok` (§6.6 "Page-scraped fallback is `partial`").
fn final_sweep_outcome<'a>(
    failure: Option<SweepOutcome>,
    failures: impl IntoIterator<Item = &'a cloud_coding::BackfillFailure>,
    signals: OutcomeSignals,
) -> (SweepOutcome, usize, usize) {
    let failures: Vec<&cloud_coding::BackfillFailure> = failures.into_iter().collect();
    // A throttle stop means rate limiting was in play, so its 403 counts too.
    let saw_429 = signals.throttle_stopped || failures.iter().any(|f| f.status == 429);
    let throttled = failures.iter().filter(|f| f.is_throttled(saw_429)).count();
    let degraded =
        !failures.is_empty() || signals.scraped > 0 || signals.page_listing || signals.deferred > 0;
    let outcome = match failure {
        Some(outcome) => outcome,
        None if signals.throttle_stopped || throttled > 0 => SweepOutcome::Throttled,
        None if degraded => SweepOutcome::Partial,
        None => SweepOutcome::Ok,
    };
    (outcome, failures.len(), throttled)
}

/// The `error` of a sweep that ended `outcome` (with `error`, if it had one)
/// but whose sweep state the store failed to record, with `cause`. Such a
/// sweep is reported `error` (§6.6 "A sweep state not recorded fails
/// closed"), so the reason starts with the outcome it would have had and what
/// was not recorded. An earlier error follows rather than leads, so the text
/// report's one-line summary still names the failed write.
fn unrecorded_state_error(outcome: SweepOutcome, error: Option<&str>, cause: &str) -> String {
    let lost = match outcome {
        SweepOutcome::Throttled => "the throttle window could not be recorded",
        _ => "the backfill sweep state could not be recorded",
    };
    let mut reason = format!("{}, but {lost}: {cause}", outcome.as_str());
    if let Some(error) = error {
        reason.push_str("; the sweep's own error: ");
        reason.push_str(error);
    }
    reason
}

/// Throttle window after a stop without `Retry-After` (§6.6 "Pacing").
const THROTTLE_WINDOW_WITHOUT_RETRY_AFTER_SECS: u64 = 900;

/// The earliest time to sweep the account again after `stop`, received at `at`.
fn retry_not_before(stop: &cloud_coding::BackfillThrottleStop, at: DateTime<Utc>) -> DateTime<Utc> {
    // `Retry-After` comes from the provider: an absurd value is clamped to
    // a window that is still a valid RFC 3339 time, instead of overflowing.
    let secs = stop
        .retry_after_secs
        .unwrap_or(THROTTLE_WINDOW_WITHOUT_RETRY_AFTER_SECS)
        .min(MAX_THROTTLE_WINDOW_SECS);
    i64::try_from(secs)
        .ok()
        .and_then(chrono::Duration::try_seconds)
        .and_then(|window| at.checked_add_signed(window))
        .unwrap_or(at)
}

/// Longest throttle window recorded (366 days), whatever `Retry-After` says.
const MAX_THROTTLE_WINDOW_SECS: u64 = 366 * 24 * 60 * 60;

/// RFC 3339 with whole seconds, as the report and the store spell times.
fn rfc3339_secs(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// A configured number of days as a duration (at most 100 years).
fn days(value: u64, key: &str) -> Result<chrono::Duration> {
    i64::try_from(value)
        .ok()
        .filter(|d| *d <= 36_500)
        .and_then(chrono::Duration::try_days)
        .ok_or_else(|| anyhow::anyhow!("[ask] {key} is {value}; it must be at most 36500 (days)"))
}

/// Print what the open-time duplicate merge did (spec §6.3 "reported as
/// counts"), per provider, on stderr. Never prints ids.
#[allow(clippy::disallowed_methods)]
pub(crate) fn report_open_maintenance(store: &dyn ChatSessionStore) {
    for (provider, counts) in &store.open_report().merged_duplicates {
        eprintln!(
            "[chat-history] Merged duplicate sessions: provider={provider} groups={} rows_removed={}",
            counts.groups_merged, counts.rows_removed
        );
    }
}

/// The throttle window of `state` that is still open at `now`, if any.
///
/// Public so the account limits browser collector's tests can show that a
/// window the collector extended stops the next sweep (milestone AL13: the
/// two jobs share `chat_backfill_cursors.throttled_until`).
pub fn open_throttle_window(
    state: &ah_local_db::chat_history::BackfillSweepState,
    now: DateTime<Utc>,
) -> Option<String> {
    let until = state.throttled_until.as_deref()?;
    let parsed = DateTime::parse_from_rfc3339(until).ok()?.with_timezone(&Utc);
    (parsed > now).then(|| until.to_string())
}

/// One `(provider, profile)` sweep in the backfill report.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileSweepReport {
    pub provider: String,
    pub profile_name: String,
    pub account_email: Option<String>,
    pub outcome: SweepOutcome,
    /// `outcome` again, for readers of the earlier report.
    pub status: SweepOutcome,
    pub discovered_count: usize,
    pub synced_count: usize,
    pub skipped_existing_count: usize,
    /// Listed conversations the sweep could not read.
    pub failed_count: usize,
    /// How many of `failed_count` rate limiting refused.
    pub throttled_count: usize,
    /// Listed conversations left for the next run (§6.6).
    pub deferred_count: usize,
    /// Page-scraped conversations stored (no source capture).
    pub scraped_count: usize,
    /// Page-scraped copies not stored over a source-captured row.
    pub kept_captured_count: usize,
    /// `api`, or `page` when the conversations were listed from the page.
    pub listing_source: Option<String>,
    /// For `throttled`: the earliest time to sweep the account again (RFC 3339).
    /// Also kept on an `error` whose throttle window could not be recorded.
    pub retry_not_before: Option<String>,
    pub error: Option<String>,
    /// The JSON-RPC code of `error`, when the automation host answered with one.
    pub error_code: Option<i32>,
    /// For a `not-authenticated` sweep: whether the profile holds a stale copy
    /// of the session, and how to refresh it. Also kept when such a sweep is
    /// reported `error` because its state could not be recorded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub staleness: Option<SessionStaleness>,
    /// Distinct conversations this sweep's listing returned
    /// (`specs/Chat-History-Sync-State.md` §7).
    pub listed_count: usize,
    /// Every account context ended with a complete listing (§5.4).
    pub listing_complete: bool,
    /// A listing stopped early at its watermark (§5.2).
    pub early_stop: bool,
    /// Conversations listed for the first time.
    pub new_count: usize,
    /// Conversations the listing found changed since their body was read.
    pub stale_count: usize,
    /// Reads that found a conversation with no turns.
    pub empty_count: usize,
    /// Why the outcome is not `ok` (`specs/Encrypted-Chat-History-Database.md`
    /// §6.5 "Reasons"); `null` for `ok`.
    pub reason: Option<SweepReason>,
    /// The limit of a `browser-unreachable` or `timed-out` sweep, when known.
    pub timeout_secs: Option<u64>,
    /// The sweep's account, `id:<provider account id>`
    /// (`specs/Chat-History-Sync-State.md` §4.1), `null` when the sweep
    /// obtained none; `accountEmail` is its label.
    pub account_key: Option<String>,
}

impl ProfileSweepReport {
    /// The report of a sweep that never started: `no-cookies`, or a
    /// `throttled` sweep whose throttle window is still open.
    fn not_started(
        provider: &str,
        profile_name: &str,
        account_email: Option<String>,
        outcome: SweepOutcome,
    ) -> Self {
        Self {
            provider: provider.to_string(),
            profile_name: profile_name.to_string(),
            account_email,
            outcome,
            status: outcome,
            discovered_count: 0,
            synced_count: 0,
            skipped_existing_count: 0,
            failed_count: 0,
            throttled_count: 0,
            deferred_count: 0,
            scraped_count: 0,
            kept_captured_count: 0,
            listing_source: None,
            retry_not_before: None,
            error: None,
            error_code: None,
            staleness: None,
            listed_count: 0,
            listing_complete: false,
            early_stop: false,
            new_count: 0,
            stale_count: 0,
            empty_count: 0,
            reason: outcome.implied_reason(),
            timeout_secs: None,
            account_key: None,
        }
    }

    /// One line of the text report.
    fn text_line(&self) -> String {
        let mut line = format!(
            "  {}/{}: {} (discovered={} synced={} failed={} deferred={} scraped={})",
            self.provider,
            self.profile_name,
            self.outcome.as_str(),
            self.discovered_count,
            self.synced_count,
            self.failed_count,
            self.deferred_count,
            self.scraped_count
        );
        // An `error` line names its reason first: a throttled sweep whose
        // window could not be recorded keeps its `retryNotBefore`, but the
        // failed write (`store-error`) is what the line must show. The reason
        // stands in place of the error's text (§6.5 "Reasons"), which stays in
        // `error` of the JSON report.
        if let SweepOutcome::Error = self.outcome {
            line.push_str(" - ");
            line.push_str(&self.reason_label());
        } else if let Some(retry_not_before) = &self.retry_not_before {
            line.push_str(" - throttled; retry after ");
            line.push_str(retry_not_before);
        } else if let Some(staleness) = &self.staleness {
            line.push_str(" - ");
            line.push_str(&staleness.summary());
        } else if self.error.is_some() {
            line.push_str(" - ");
            line.push_str(&self.reason_label());
        }
        line
    }

    /// The reason as the text line names it, with its limit when known.
    fn reason_label(&self) -> String {
        let reason = self.reason.or_else(|| self.outcome.implied_reason());
        let mut label = reason.map_or("failed", SweepReason::as_str).to_string();
        if let Some(secs) = self.timeout_secs {
            label.push_str(&format!(" ({secs}s limit)"));
        }
        label
    }
}

/// Record how a sweep that ran ended, for `ah chat-history status`
/// (`specs/Chat-History-Sync-State.md` §7.1): its reason, limit, the first
/// line of its error, and the account key it obtained (§4.1.1, the report's
/// `accountKey`). These columns report and do not gate, so a failed write is a warning on stderr and the
/// sweep's outcome stays as it is.
#[allow(clippy::disallowed_methods)]
async fn record_sweep_report(store: &dyn ChatSessionStore, report: &ProfileSweepReport) {
    let record = BackfillOutcomeRecord {
        outcome_at: Utc::now(),
        reason: report.reason,
        timeout_secs: report.timeout_secs,
        error: report.error.clone(),
        account_key: report.account_key.clone(),
    };
    let recorded = match store.sync_state() {
        Ok(sync) => {
            sync.record_backfill_sweep_report(&report.provider, &report.profile_name, &record)
                .await
        }
        Err(err) => Err(err),
    };
    if let Err(err) = recorded {
        eprintln!(
            "[chat-history] Warning: provider={} profile={}: the sweep's outcome could not be recorded for `ah chat-history status`: {err:#}",
            report.provider, report.profile_name
        );
    }
}

/// Fail a single-profile, single-provider run whose sweep ended
/// `not-authenticated` or `error`, after the report has been printed.
fn ensure_single_sweep_succeeded(reports: &[ProfileSweepReport]) -> Result<()> {
    let [report] = reports else {
        return Ok(());
    };
    if !report.outcome.fails_single_sweep() {
        return Ok(());
    }
    let mut message = format!(
        "backfill of {}/{} ended {}",
        report.provider,
        report.profile_name,
        report.outcome.as_str()
    );
    if let Some(error) = &report.error {
        message.push_str(": ");
        message.push_str(error);
    }
    if let Some(staleness) = &report.staleness {
        message.push('\n');
        message.push_str(&staleness.summary());
    }
    anyhow::bail!(message)
}

impl ChatHistoryArgs {
    /// Run the subcommand. `config` is the resolved configuration; the
    /// backfill's stale-session check reads the vault relay settings from it.
    pub async fn run(self, global_json: bool, config: &crate::config::ConfigResult) -> Result<()> {
        // SDS6: these commands read the store directly, outside the daemon's
        // budgets and audit, so they honour `human-access` by refusing and
        // `masking` by masking what they print
        // (`specs/Sensitive-Data-Sources.md` § "as implemented (SDS6)").
        let policy = crate::data_access_cmd::data_access_policy_from(config);
        let mask = policy.combined(crate::data_access_cmd::HISTORY_SOURCES).masking;
        let direct_read = |command: &str| {
            crate::data_access_cmd::refuse_direct_read_under_step_up(&policy, command)
        };
        match self.command {
            ChatHistoryCommands::Backfill(mut args) => {
                if global_json {
                    args.json = true;
                }
                execute_backfill(args, config).await
            }
            // SDS8: inside a session these are the `llm-chat-history` view of
            // `ah history`, read through the daemon with the session's token
            // (`crate::history_cmd::chat_history_view`); outside one they
            // read the store directly, as before.
            ChatHistoryCommands::List(mut args) => {
                if global_json {
                    args.json = true;
                }
                let view = crate::history_cmd::ChatHistoryView::List {
                    kind: args.kind.clone(),
                    service: args.service.clone(),
                    browser_profile: args.browser_profile.clone(),
                    limit: args.limit,
                };
                if crate::history_cmd::chat_history_view(view, args.json).await? {
                    return Ok(());
                }
                direct_read("list")?;
                execute_list(args, mask).await
            }
            ChatHistoryCommands::Search(mut args) => {
                if global_json {
                    args.json = true;
                }
                let view = crate::history_cmd::ChatHistoryView::Search {
                    query: args.query.clone(),
                    kind: args.kind.clone(),
                    service: args.service.clone(),
                    browser_profile: args.browser_profile.clone(),
                    limit: args.limit,
                };
                if crate::history_cmd::chat_history_view(view, args.json).await? {
                    return Ok(());
                }
                direct_read("search")?;
                execute_search(args, mask).await
            }
            ChatHistoryCommands::Show(mut args) => {
                if global_json {
                    args.json = true;
                }
                let view = crate::history_cmd::ChatHistoryView::Show {
                    session_id: args.session_id.clone(),
                };
                if crate::history_cmd::chat_history_view(view, args.json).await? {
                    return Ok(());
                }
                direct_read("show")?;
                execute_show(args, mask).await
            }
            ChatHistoryCommands::Status(mut args) => {
                if global_json {
                    args.json = true;
                }
                execute_status(args).await
            }
            ChatHistoryCommands::Export(mut args) => {
                if global_json {
                    args.json = true;
                }
                // SDS8: a session reads the history only through the daemon,
                // within its grant; a bulk export is not such a read.
                if crate::history_cmd::client::session_credentials_from_env()?.is_some() {
                    anyhow::bail!(
                        "`ah chat-history export` reads the whole store and is not available \
                         inside an agent session; use `ah history search` and `ah history show`"
                    );
                }
                direct_read("export")?;
                crate::chat_history_bundle_cmd::execute_export(args, config).await
            }
            ChatHistoryCommands::Import(mut args) => {
                if global_json {
                    args.json = true;
                }
                crate::chat_history_bundle_cmd::execute_import(args, config).await
            }
            ChatHistoryCommands::Sync(mut args) => {
                if global_json {
                    args.json = true;
                }
                // Like export, the sync reads the whole store, and an agent
                // session must not write into the owner's history on the hub
                // (`specs/Hub-Synced-Session-Search.md` § "The ingestion
                // route", "The credential").
                if crate::history_cmd::client::session_credentials_from_env()?.is_some() {
                    anyhow::bail!(
                        "`ah chat-history sync` reads the whole store and is not available \
                         inside an agent session"
                    );
                }
                direct_read("sync")?;
                crate::chat_history_hub_sync::execute_sync(args, config).await
            }
            ChatHistoryCommands::Passphrase(args) => args.run(global_json).await,
        }
    }
}

fn parse_origin_filter(raw: &str) -> Result<ChatOriginFilter> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "human" | "human-only" | "human_only" => Ok(ChatOriginFilter::HumanOnly),
        "agent-ask" | "agent_ask" | "agent" | "agent-only" => Ok(ChatOriginFilter::AgentAskOnly),
        "all" | "both" => Ok(ChatOriginFilter::All),
        other => anyhow::bail!(
            "Invalid --origin '{}': expected 'human', 'agent-ask', or 'all'",
            other
        ),
    }
}

pub(crate) fn resolve_services(raw: &str) -> Result<Vec<ChatService>> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed == "all" || trimmed == "*" {
        return Ok(vec![
            ChatService::ChatGpt,
            ChatService::Claude,
            ChatService::Gemini,
            ChatService::Grok,
        ]);
    }
    let mut services = Vec::new();
    for part in trimmed.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let svc = match part {
            "chatgpt" | "openai" => ChatService::ChatGpt,
            "claude" | "anthropic" => ChatService::Claude,
            "gemini" | "google" => ChatService::Gemini,
            "grok" | "xai" => ChatService::Grok,
            other => anyhow::bail!(
                "Unknown chat service '{}': expected chatgpt, claude, gemini, grok, or all",
                other
            ),
        };
        if !services.contains(&svc) {
            services.push(svc);
        }
    }
    if services.is_empty() {
        anyhow::bail!("No chat services specified");
    }
    Ok(services)
}

/// A directory under the browser profiles base dir that `--browser-profile
/// all` did not sweep, and why. Reported like the profiles `ah credentials
/// push` skips, so a sweep never drops a directory without saying so.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkippedProfileDir {
    /// The directory name as found (lossily decoded when it is not UTF-8).
    pub profile_name: String,
    pub reason: String,
}

/// The profiles a `--browser-profile` selection resolved to.
#[derive(Debug, Default)]
struct ResolvedProfiles {
    /// `(name, directory)` of each profile to sweep, `default` first.
    profiles: Vec<(String, std::path::PathBuf)>,
    /// Directories `all` found but cannot sweep. Always empty for an explicit
    /// list of names, which fails on the first invalid one instead.
    skipped: Vec<SkippedProfileDir>,
}

/// List the profile directories under `base_dir` for `--browser-profile all`.
///
/// Every subdirectory ends up in exactly one bucket: swept, when its name
/// passes [`validate_profile_name`] (the grammar profile creation enforces),
/// or skipped with the reason. A missing `base_dir` means no profiles.
fn scan_profiles_dir(base_dir: &Path) -> Result<ResolvedProfiles> {
    let mut resolved = ResolvedProfiles::default();
    if !base_dir.exists() {
        return Ok(resolved);
    }
    let entries = std::fs::read_dir(base_dir)
        .with_context(|| format!("read browser profiles dir {}", base_dir.display()))?;
    for entry in entries {
        let entry =
            entry.with_context(|| format!("read browser profiles dir {}", base_dir.display()))?;
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            resolved.skipped.push(SkippedProfileDir {
                profile_name: file_name.to_string_lossy().into_owned(),
                reason: "the directory name is not valid UTF-8".to_string(),
            });
            continue;
        };
        match validate_profile_name(name) {
            Ok(()) => resolved.profiles.push((name.to_string(), path)),
            Err(e) => resolved.skipped.push(SkippedProfileDir {
                profile_name: name.to_string(),
                reason: e.to_string(),
            }),
        }
    }
    resolved.profiles.sort_by(|a, b| {
        if a.0 == "default" {
            std::cmp::Ordering::Less
        } else if b.0 == "default" {
            std::cmp::Ordering::Greater
        } else {
            a.0.cmp(&b.0)
        }
    });
    resolved.skipped.sort_by(|a, b| a.profile_name.cmp(&b.profile_name));
    Ok(resolved)
}

fn resolve_profiles(raw: &str) -> Result<ResolvedProfiles> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("all") || trimmed == "*" {
        let base_dir = resolve_base_dir()
            .map_err(|e| anyhow::anyhow!("Failed to resolve browser profiles base dir: {e}"))?;
        return scan_profiles_dir(&base_dir);
    }

    let mut out = ResolvedProfiles::default();
    for part in trimmed.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let dir = resolve_profile_dir(Some(part))
            .map_err(|e| anyhow::anyhow!("Failed to resolve browser profile '{}': {e}", part))?;
        out.profiles.push((part.to_string(), dir));
    }
    Ok(out)
}

/// Fail a backfill that left profile directories unswept, naming each one and
/// its reason, as `ah credentials push` does for the profiles it cannot push.
/// The report has already been printed and every valid profile was swept; the
/// non-zero exit tells scripts that the history of those directories is not
/// in the store.
fn ensure_no_skipped_profile_dirs(skipped: &[SkippedProfileDir]) -> Result<()> {
    if skipped.is_empty() {
        return Ok(());
    }
    let lines: Vec<String> =
        skipped.iter().map(|s| format!("{}: {}", s.profile_name, s.reason)).collect();
    anyhow::bail!(
        "{} browser profile director{} were not backfilled:\n  {}",
        skipped.len(),
        if skipped.len() == 1 { "y" } else { "ies" },
        lines.join("\n  ")
    )
}

/// The account email `<profile_path>/metadata.json` records for `provider`
/// (`providerEmails.<provider>`), if any: the profile's label only, for the
/// backfill's progress lines and the reports of sweeps that never asked the
/// provider (`specs/Chat-History-Sync-State.md` §4.1.1). It is never an
/// account key, and no account is resolved from it.
///
/// The provider-independent top-level `email` is never read: it is the first
/// email any provider's sweep resolved for the profile, so reading it would
/// attribute one provider's account to another
/// (`specs/Chat-History-Sync-State.md` §4.1.1).
pub(crate) fn read_profile_metadata_email(profile_path: &Path, provider: &str) -> Option<String> {
    let meta_path = profile_path.join("metadata.json");
    let raw = std::fs::read_to_string(meta_path).ok()?;
    let val: serde_json::Value = serde_json::from_str(&raw).ok()?;
    val.get("providerEmails")
        .and_then(|m| m.get(provider))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Record the email `provider` reported for the profile as
/// `providerEmails.<provider>` in `<profile_path>/metadata.json`.
///
/// Only an email the provider reported (the session, or the login label for
/// Gemini and Grok) is recorded, never one a sweep fell back to, and the
/// top-level `email` is no longer written (§4.1.1).
pub(crate) fn persist_profile_metadata_email(profile_path: &Path, provider: &str, email: &str) {
    let email = email.trim();
    if email.is_empty() {
        return;
    }
    let meta_path = profile_path.join("metadata.json");
    let mut obj = std::fs::read_to_string(&meta_path)
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();

    let prov_map = obj
        .entry("providerEmails".to_string())
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    if let Some(map) = prov_map.as_object_mut() {
        map.insert(
            provider.to_string(),
            serde_json::Value::String(email.to_string()),
        );
    }
    if let Ok(serialized) = serde_json::to_string_pretty(&serde_json::Value::Object(obj)) {
        let _ = std::fs::write(&meta_path, format!("{serialized}\n"));
    }
}

/// The backfill providers whose sign-in cookies live under `host` (a cookie's
/// domain, with or without the leading dot), as `profile_has_provider_cookies`
/// and `ah browser-profiles` scope them.
pub(crate) fn providers_of_cookie_host(host: &str) -> Vec<&'static str> {
    let host = host.trim_start_matches('.').to_ascii_lowercase();
    let under = |domain: &str| host == domain || host.ends_with(&format!(".{domain}"));
    let mut providers = Vec::new();
    for (provider, domains) in [
        ("chatgpt", &["chatgpt.com", "openai.com"][..]),
        ("claude", &["claude.ai"][..]),
        ("gemini", &["google.com"][..]),
        ("grok", &["grok.com", "x.com", "twitter.com"][..]),
    ] {
        if domains.iter().any(|d| under(d)) {
            providers.push(provider);
        }
    }
    providers
}

/// Forget the account emails recorded for `providers` in
/// `<profile_dir>/metadata.json`, after a command replaced those providers'
/// session (`ah desktop login-session`, `ah browser-profiles import-cookies`
/// and `copy-cookies`; `specs/Chat-History-Sync-State.md` §4.1.1 "Replacing a
/// session clears its email"). Removes `providerEmails.<provider>` for each,
/// and the top-level `email` too, since an older binary would read it; the
/// next sweep records what the provider reports. Other fields are kept as
/// they are.
///
/// Returns the providers whose recorded email was removed. A missing or
/// unparsable `metadata.json` holds no email to clear and is left alone; a
/// failed write is returned as an error for the caller to warn about.
pub(crate) fn clear_recorded_provider_emails(
    profile_dir: &Path,
    providers: &[&str],
) -> Result<Vec<String>> {
    let meta_path = profile_dir.join("metadata.json");
    let Some(mut obj) = std::fs::read_to_string(&meta_path)
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| v.as_object().cloned())
    else {
        return Ok(Vec::new());
    };
    if providers.is_empty() {
        return Ok(Vec::new());
    }
    let mut cleared = Vec::new();
    if let Some(map) = obj.get_mut("providerEmails").and_then(|m| m.as_object_mut()) {
        for provider in providers {
            if map.remove(*provider).is_some() {
                cleared.push((*provider).to_string());
            }
        }
    }
    let removed_top_level = obj.remove("email").is_some();
    if cleared.is_empty() && !removed_top_level {
        return Ok(cleared);
    }
    let serialized = serde_json::to_string_pretty(&serde_json::Value::Object(obj))?;
    std::fs::write(&meta_path, format!("{serialized}\n"))
        .with_context(|| format!("write {}", meta_path.display()))?;
    Ok(cleared)
}

/// Fast check whether a Chromium/Electron profile directory contains cookies for
/// `provider`. Used when `--browser-profile all` sweeps dozens of profiles so
/// unauthenticated profiles without provider cookies do not need to spawn a
/// headless Electron instance.
fn profile_has_provider_cookies(profile_path: &Path, provider: &str) -> bool {
    let candidate_files = [
        profile_path.join("browsers").join("chromium").join("Default").join("Cookies"),
        profile_path
            .join("browsers")
            .join("chromium")
            .join("Default")
            .join("Cookies-wal"),
        profile_path.join("Default").join("Cookies"),
        profile_path.join("Default").join("Cookies-wal"),
        profile_path.join("Cookies"),
        profile_path.join("Cookies-wal"),
    ];

    let needles: &[&[u8]] = match provider {
        "chatgpt" => &[b"chatgpt.com", b"openai.com"],
        "claude" => &[b"claude.ai"],
        "gemini" => &[b"google.com"],
        "grok" => &[b"grok.com", b"x.com"],
        _ => return true,
    };

    for file in &candidate_files {
        let Ok(bytes) = std::fs::read(file) else {
            continue;
        };
        if bytes.is_empty() {
            continue;
        }
        for needle in needles {
            if bytes.windows(needle.len()).any(|w| w == *needle) {
                return true;
            }
        }
    }
    false
}

/// Metadata key recording where a backfilled session's timestamps came from.
pub(crate) const TIMESTAMP_SOURCE_KEY: &str = "timestamp_source";

/// Where a backfilled session's `created_at`/`updated_at` came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TimestampSource {
    /// Reported by the provider (conversation or per-turn times).
    Provider,
    /// The provider reported nothing; the times already stored were kept.
    Existing,
    /// Nothing known at all; the time of the backfill run.
    BackfillTime,
}

impl TimestampSource {
    fn as_str(self) -> &'static str {
        match self {
            Self::Provider => "provider",
            Self::Existing => "existing",
            Self::BackfillTime => "backfill_time",
        }
    }
}

/// Resolved, canonical session times for one backfilled conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SessionTimes {
    pub(crate) created_at: String,
    pub(crate) updated_at: String,
    source: TimestampSource,
}

impl SessionTimes {
    /// Where the times came from, as `timestamp_source` records it.
    pub(crate) fn source_str(&self) -> &'static str {
        self.source.as_str()
    }
}

/// Decide a backfilled conversation's `created_at`/`updated_at`.
///
/// The provider's own times win: the conversation-level times from the
/// listing/detail API, widened by any per-turn times (the earliest turn bounds
/// creation, the latest bounds last activity). With no time at all the stored
/// row's times are kept, and only a brand-new row falls back to the time of
/// the backfill run.
pub(crate) fn resolve_session_times(
    extracted: &cloud_coding::BackfillExtractedThread,
    existing: Option<&DecryptedChatSession>,
    backfill_time: DateTime<Utc>,
) -> SessionTimes {
    let parse = |raw: Option<&str>| raw.and_then(parse_chat_timestamp);
    let turn_times: Vec<DateTime<Utc>> =
        extracted.turns.iter().filter_map(|t| parse(t.time())).collect();

    let thread_created = parse(extracted.created_at.as_deref());
    let thread_updated = parse(extracted.updated_at.as_deref());
    let earliest = thread_created.into_iter().chain(turn_times.iter().copied()).min();
    let latest = thread_updated.into_iter().chain(turn_times.iter().copied()).max();

    let existing_times = existing.and_then(|s| {
        Some((
            parse_chat_timestamp(&s.created_at)?,
            parse_chat_timestamp(&s.updated_at)?,
        ))
    });

    let (created, updated, source) = match (earliest.or(latest), latest.or(earliest)) {
        (Some(created), Some(updated)) => (created, updated, TimestampSource::Provider),
        _ => match existing_times {
            Some((created, updated)) => (created, updated, TimestampSource::Existing),
            None => (backfill_time, backfill_time, TimestampSource::BackfillTime),
        },
    };

    // A conversation cannot start after its last activity; clamp rather than
    // store an inverted pair if a provider reports inconsistent times.
    let created = created.min(updated);
    SessionTimes {
        created_at: format_chat_timestamp(created),
        updated_at: format_chat_timestamp(updated),
        source,
    }
}

/// Convert extracted turns (or fallback Markdown) into [`ChatTurn`] items.
pub(crate) fn build_chat_turns(
    extracted_turns: &[cloud_coding::BackfillExtractedTurn],
    markdown_fallback: &str,
) -> Vec<ChatTurn> {
    if !extracted_turns.is_empty() {
        return extracted_turns
            .iter()
            .enumerate()
            .map(|(idx, t)| {
                let role = match t.role.to_ascii_lowercase().as_str() {
                    "user" | "human" => ChatRole::User,
                    "system" => ChatRole::System,
                    "tool" => ChatRole::Tool,
                    _ => ChatRole::Assistant,
                };
                ChatTurn {
                    turn_index: idx as u32,
                    role,
                    content: t.content.clone(),
                    created_at: t.time().map(normalize_chat_timestamp),
                    model: t.model.clone().filter(|m| !m.trim().is_empty()),
                    citations: t.citations.clone(),
                }
            })
            .collect();
    }

    // Parse `## User` / `## Assistant` sections from `markdown_fallback` if present.
    let mut turns = Vec::new();
    let mut current_role: Option<ChatRole> = None;
    let mut current_lines: Vec<&str> = Vec::new();

    for line in markdown_fallback.lines() {
        let trimmed = line.trim();
        if trimmed == "## User" || trimmed == "### User" {
            if let Some(role) = current_role.take() {
                let content = current_lines.join("\n").trim().to_string();
                if !content.is_empty() {
                    turns.push(ChatTurn {
                        turn_index: turns.len() as u32,
                        role,
                        content,
                        created_at: None,
                        model: None,
                        citations: Vec::new(),
                    });
                }
            }
            current_lines.clear();
            current_role = Some(ChatRole::User);
        } else if trimmed == "## Assistant" || trimmed == "### Assistant" {
            if let Some(role) = current_role.take() {
                let content = current_lines.join("\n").trim().to_string();
                if !content.is_empty() {
                    turns.push(ChatTurn {
                        turn_index: turns.len() as u32,
                        role,
                        content,
                        created_at: None,
                        model: None,
                        citations: Vec::new(),
                    });
                }
            }
            current_lines.clear();
            current_role = Some(ChatRole::Assistant);
        } else if current_role.is_some() {
            if trimmed == "---" {
                continue;
            }
            current_lines.push(line);
        }
    }

    if let Some(role) = current_role.take() {
        let content = current_lines.join("\n").trim().to_string();
        if !content.is_empty() {
            turns.push(ChatTurn {
                turn_index: turns.len() as u32,
                role,
                content,
                created_at: None,
                model: None,
                citations: Vec::new(),
            });
        }
    }

    if turns.is_empty() && !markdown_fallback.trim().is_empty() {
        turns.push(ChatTurn {
            turn_index: 0,
            role: ChatRole::Assistant,
            content: markdown_fallback.trim().to_string(),
            created_at: None,
            model: None,
            citations: Vec::new(),
        });
    }

    turns
}

/// Execute `ah chat-history backfill` (also invoked by `ah threads backfill`).
///
/// Every `(provider, profile)` sweep ends with a [`SweepOutcome`], and the
/// report is printed before any failure is returned
/// (`specs/Encrypted-Chat-History-Database.md` §6.5).
#[allow(clippy::disallowed_methods)]
pub async fn execute_backfill(
    args: ChatHistoryBackfillArgs,
    config: &crate::config::ConfigResult,
) -> Result<()> {
    let services = resolve_services(&args.service)?;
    let ResolvedProfiles {
        profiles,
        skipped: skipped_profile_dirs,
    } = resolve_profiles(&args.browser_profile)?;
    if !args.json {
        for skipped in &skipped_profile_dirs {
            eprintln!(
                "[chat-history] Skipping browser profile directory '{}': {}",
                skipped.profile_name, skipped.reason
            );
        }
    }
    let is_multi_sweep = services.len() > 1 || profiles.len() > 1;
    let ask = config.config.ask().cloned().unwrap_or_default();
    let request_spacing_ms = ask
        .backfill_request_spacing_ms_or_default(args.request_spacing_ms)
        .map_err(anyhow::Error::msg)?;
    // `[ask] backfill-full-listing-interval-days` and
    // `[ask] backfill-unversioned-refresh-days` (spec §5.2, §5.6.1).
    let full_listing_interval = days(
        ask.backfill_full_listing_interval_days_or_default(),
        "backfill-full-listing-interval-days",
    )?;
    let unversioned_refresh = days(
        ask.backfill_unversioned_refresh_days_or_default(),
        "backfill-unversioned-refresh-days",
    )?;

    let store = open_session_store().await?;
    report_open_maintenance(store.as_ref());
    // The sync state the backfill reads and writes beside the sessions
    // (accounts, listings, sync rows, throttles, sweep outcomes).
    let sync = store.sync_state()?;

    let mut reports: Vec<ProfileSweepReport> = Vec::new();
    let mut total_synced = 0usize;
    let mut total_discovered = 0usize;
    // Opens the vault at most once, and only if a sweep ends signed out.
    let mut staleness_probe = StalenessProbe::new(config, args.vault_server.clone());

    for (profile_name, profile_path) in &profiles {
        for &service in &services {
            let provider = service.to_provider_string();
            let metadata_email = read_profile_metadata_email(profile_path, &provider);

            // Fast pre-check when sweeping multiple profiles/services: if the profile
            // directory has no cookies for this provider at all, skip spawning Electron.
            if is_multi_sweep && !profile_has_provider_cookies(profile_path, &provider) {
                let report = ProfileSweepReport::not_started(
                    &provider,
                    profile_name,
                    metadata_email,
                    SweepOutcome::NoCookies,
                );
                // A `no-cookies` sweep records its outcome too (§7.1).
                record_sweep_report(store.as_ref(), &report).await;
                reports.push(report);
                continue;
            }

            // A sweep whose last throttle window is still open is not
            // started: no browser, and the stored state stays as it is
            // (§6.6 "Throttle window").
            //
            // The state is `None` when it could not be read. That never
            // falls back to "nothing recorded", which would skip an open
            // window: without `--ignore-throttle` the sweep is `error` and
            // not started; with it the sweep runs, and the unread state is
            // never overwritten with a guess (see where it is recorded). The
            // profile's `last_account_key` is read with it: its account's
            // window is checked too (spec §4.2 "Throttle state").
            let previous = match sync.get_backfill_sweep_state(&provider, profile_name).await {
                Ok(state) => sync
                    .backfill_last_account_key(&provider, profile_name)
                    .await
                    .map(|key| (state, key)),
                Err(err) => Err(err),
            };
            let (previous_state, last_account_key) = match previous {
                Ok((state, key)) => (Some(state), key),
                Err(err) => {
                    let reason = format!("Failed to read the backfill sweep state: {err:#}");
                    if !args.ignore_throttle {
                        let mut report = ProfileSweepReport::not_started(
                            &provider,
                            profile_name,
                            metadata_email,
                            SweepOutcome::Error,
                        );
                        report.error = Some(format!(
                            "{reason} (its throttle window cannot be checked; --ignore-throttle sweeps anyway)"
                        ));
                        report.reason = Some(SweepReason::StoreError);
                        record_sweep_report(store.as_ref(), &report).await;
                        reports.push(report);
                        continue;
                    }
                    // Printed in `--json` mode too: stderr is not the report
                    // channel, and the user must learn the state is unreadable.
                    eprintln!(
                        "[chat-history] Warning: provider={provider} profile={profile_name}: {reason}; sweeping anyway (--ignore-throttle)"
                    );
                    (None, None)
                }
            };
            let open_window = match &previous_state {
                Some(state) if !args.ignore_throttle => open_throttle_window(state, Utc::now()),
                _ => None,
            };
            if let Some(until) = open_window {
                if !args.json {
                    eprintln!(
                        "[chat-history] Not sweeping provider={provider} profile={profile_name}: throttled until {until} (--ignore-throttle sweeps anyway)"
                    );
                }
                let mut report = ProfileSweepReport::not_started(
                    &provider,
                    profile_name,
                    metadata_email,
                    SweepOutcome::Throttled,
                );
                let deferred = previous_state.as_ref().map_or(0, |state| state.deferred_count);
                report.deferred_count = usize::try_from(deferred).unwrap_or(usize::MAX);
                report.retry_not_before = Some(until);
                reports.push(report);
                continue;
            }

            if !args.json {
                eprintln!(
                    "[chat-history] Backfilling provider={} profile={}{}...",
                    provider,
                    profile_name,
                    metadata_email.as_deref().map(|e| format!(" ({e})")).unwrap_or_default(),
                );
            }

            // One sweep over the per-conversation sync state: list (one page
            // per request, each committed), then read what the store queues
            // (one conversation per request, each committed), all through one
            // automation host (`specs/Chat-History-Sync-State.md` §5).
            let settings = crate::chat_history_sync::SweepSettings {
                provider: &provider,
                profile_name,
                profile_path,
                last_account_key: last_account_key.as_deref(),
                request_spacing_ms,
                timeout: std::time::Duration::from_secs(args.timeout),
                limit: usize::try_from(args.limit).unwrap_or(usize::MAX),
                force: args.force,
                retry_unreadable: args.retry_unreadable,
                full_listing: args.full_listing,
                ignore_throttle: args.ignore_throttle,
                full_listing_interval,
                unversioned_refresh,
                progress: !args.json,
            };
            let sweep = crate::chat_history_sync::run_sweep(store.as_ref(), &settings).await;

            // The account's throttle window was open (§4.2 "Throttle state"):
            // every profile of the account waits for it, and the recorded
            // state stays as it is.
            if let Some(until) = sweep.account_window.clone() {
                if !args.json {
                    eprintln!(
                        "[chat-history] Not sweeping provider={provider} profile={profile_name}: its account is throttled until {until} (--ignore-throttle sweeps anyway)"
                    );
                }
                let mut report = ProfileSweepReport::not_started(
                    &provider,
                    profile_name,
                    sweep.account_email.clone(),
                    SweepOutcome::Throttled,
                );
                report.deferred_count =
                    usize::try_from(sweep.recorded_deferred).unwrap_or(usize::MAX);
                report.retry_not_before = Some(until);
                report.account_key = sweep.account_key.clone();
                reports.push(report);
                continue;
            }

            total_synced += sweep.synced;
            total_discovered += sweep.listed.len();
            let deferred_count = sweep.deferred_count;
            let (outcome, failed_count, throttled_count) = final_sweep_outcome(
                sweep.stop.as_ref().map(|s| s.outcome),
                sweep.failures.values(),
                OutcomeSignals {
                    throttle_stopped: sweep.throttle_stop.is_some(),
                    scraped: sweep.scraped,
                    page_listing: sweep.listing_source.as_deref() == Some("page"),
                    // Reads left by a stop that was not a throttle stop, and
                    // a listing that broke off (its rest is unlisted).
                    deferred: sweep.stop_deferred + usize::from(sweep.listing_error.is_some()),
                },
            );
            let retry_not_before =
                sweep.throttle_stop.as_ref().map(|(stop, at)| retry_not_before(stop, *at));
            if !args.json && sweep.stop.is_none() {
                eprintln!(
                    "[chat-history]   -> {}: listed={} new={} stale={} newly_synced={} empty={} skipped_existing={} failed={} deferred={} scraped={}{}{}",
                    outcome.as_str(),
                    sweep.listed.len(),
                    sweep.new_count,
                    sweep.stale_count,
                    sweep.synced,
                    sweep.empty_count,
                    sweep.skipped_existing,
                    failed_count,
                    deferred_count,
                    sweep.scraped,
                    if sweep.kept_captured > 0 {
                        format!(
                            " kept_captured={} (page-scraped copies not stored over API captures)",
                            sweep.kept_captured
                        )
                    } else {
                        String::new()
                    },
                    retry_not_before
                        .map(|at| format!(" (retry after {})", rfc3339_secs(at)))
                        .unwrap_or_default()
                );
            }
            if let (false, Some(stop)) = (args.json, &sweep.stop) {
                eprintln!(
                    "[chat-history]   -> {}: {}",
                    stop.outcome.as_str(),
                    stop.message.lines().next().unwrap_or("failed")
                );
            }
            // The sweep ran, so its state replaces the previous one: a throttle
            // stop opens a window, `ok` and `partial` close it, and a sweep that
            // failed for another reason leaves the window as it was. When the
            // previous state could not be read (`--ignore-throttle` only),
            // that window is unknown, so such a sweep records nothing rather
            // than erase it; the other outcomes do not depend on it. The
            // window is written for the account (shared by its profiles) and
            // for the profile, whose own window the next sweep checks before
            // it starts (spec §4.2). A sweep without a valid account id, or
            // whose account changed, records nothing but its outcome (§4.1.1).
            let write_nothing = sweep.stop.as_ref().is_some_and(|s| s.write_nothing);
            let throttled_until = match outcome {
                SweepOutcome::Error | SweepOutcome::NotAuthenticated => {
                    previous_state.as_ref().map(|state| state.throttled_until.clone())
                }
                _ => Some(retry_not_before.map(rfc3339_secs)),
            };
            let mut unrecorded_state: Option<String> = None;
            if let (false, Some(throttled_until)) = (write_nothing, throttled_until) {
                let sweep_state = ah_local_db::chat_history::BackfillSweepState {
                    throttled_until,
                    last_outcome: Some(outcome.as_str().to_string()),
                    deferred_count: deferred_count as u64,
                };
                // A state the store failed to record fails closed (§6.6 "A
                // sweep state not recorded fails closed"): a throttle window
                // that is not stored lets the next run read the account
                // again at once, so the sweep is reported `error` below.
                if let Err(err) =
                    sync.record_backfill_sweep_outcome(&provider, profile_name, &sweep_state).await
                {
                    unrecorded_state = Some(format!("{err:#}"));
                }
                let account_outcome = !matches!(
                    outcome,
                    SweepOutcome::Error | SweepOutcome::NotAuthenticated
                );
                if let (true, Some(key)) = (account_outcome, &sweep.account_key) {
                    if let Err(err) =
                        sync.record_account_throttle(&provider, key, &sweep_state, Utc::now()).await
                    {
                        unrecorded_state.get_or_insert(format!("{err:#}"));
                    }
                }
            }
            let staleness = if outcome == SweepOutcome::NotAuthenticated {
                let staleness = staleness_probe.assess(profile_name, profile_path, &provider).await;
                if !args.json {
                    eprintln!("[chat-history]   -> {}", staleness.summary());
                }
                Some(staleness)
            } else {
                None
            };
            let (mut error, error_code) = match &sweep.stop {
                Some(stop) => (Some(stop.message.clone()), stop.code),
                None => (sweep.listing_error.clone(), None),
            };
            // The reason: the stop's, else the one the outcome implies
            // (§6.5 "Reasons").
            let (mut reason, mut timeout_secs) = match &sweep.stop {
                Some(stop) => (Some(stop.reason), stop.timeout_secs),
                None => (outcome.implied_reason(), None),
            };
            // The sweep is still reported as it ended (its counts, the
            // `retryNotBefore` the host gave, a signed-out profile's
            // staleness); only its outcome becomes `error`, with a reason
            // that keeps the outcome it would have had visible.
            let outcome = match unrecorded_state {
                Some(cause) => {
                    let message = unrecorded_state_error(outcome, error.as_deref(), &cause);
                    if !args.json {
                        eprintln!("[chat-history]   -> error: {message}");
                    }
                    error = Some(message);
                    reason = Some(SweepReason::StoreError);
                    timeout_secs = None;
                    SweepOutcome::Error
                }
                None => outcome,
            };
            let report = ProfileSweepReport {
                provider,
                profile_name: profile_name.clone(),
                account_email: sweep.account_email,
                outcome,
                status: outcome,
                discovered_count: sweep.listed.len(),
                synced_count: sweep.synced,
                skipped_existing_count: sweep.skipped_existing,
                failed_count,
                throttled_count,
                deferred_count,
                scraped_count: sweep.scraped,
                kept_captured_count: sweep.kept_captured,
                listing_source: sweep.listing_source,
                retry_not_before: retry_not_before.map(rfc3339_secs),
                error,
                error_code,
                staleness,
                listed_count: sweep.listed.len(),
                listing_complete: sweep.listing_complete,
                early_stop: sweep.early_stop,
                new_count: sweep.new_count,
                stale_count: sweep.stale_count,
                empty_count: sweep.empty_count,
                reason,
                timeout_secs,
                account_key: sweep.account_key,
            };
            // After the window rules above, by its own statement, also for a
            // sweep without an account id or whose account changed (§7.1).
            record_sweep_report(store.as_ref(), &report).await;
            reports.push(report);
        }
    }

    // The sessions search covers (no store keeps a snapshot since SDS30; the
    // JSON key keeps its name).
    let fts_docs = store.save_fts_snapshot("latest").await.unwrap_or(0);

    if args.json {
        let out = serde_json::json!({
            "totalDiscovered": total_discovered,
            "totalSynced": total_synced,
            "ftsSnapshotDocuments": fts_docs,
            "sweeps": reports,
            "skippedProfiles": skipped_profile_dirs,
        });
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        println!(
            "Backfill complete: discovered={} newly_synced={} total_indexed_in_fts_snapshot={}",
            total_discovered, total_synced, fts_docs
        );
        for report in &reports {
            println!("{}", report.text_line());
        }
    }

    ensure_no_skipped_profile_dirs(&skipped_profile_dirs)?;
    if is_multi_sweep {
        Ok(())
    } else {
        ensure_single_sweep_succeeded(&reports)
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionListItemJson {
    session_id: String,
    session_kind: String,
    provider: String,
    profile_name: String,
    account_email: Option<String>,
    provider_conversation_id: Option<String>,
    origin_kind: String,
    surface: String,
    turn_count: u32,
    uncompressed_bytes: usize,
    compressed_bytes: usize,
    created_at: String,
    updated_at: String,
    title: String,
    preview_snippet: String,
    provider_url: Option<String>,
}

impl SessionListItemJson {
    fn from_decrypted(s: &DecryptedChatSession) -> Self {
        Self {
            session_id: s.session_id.clone(),
            session_kind: s.session_kind().as_str().to_string(),
            provider: s.provider.clone(),
            profile_name: s.profile_name.clone(),
            account_email: s.account_email().map(String::from),
            provider_conversation_id: s.provider_conversation_id.clone(),
            origin_kind: s.origin.origin_kind_str().to_string(),
            surface: s.origin.surface_str().to_string(),
            turn_count: s.turn_count,
            uncompressed_bytes: s.uncompressed_bytes,
            compressed_bytes: s.compressed_bytes,
            created_at: s.created_at.clone(),
            updated_at: s.updated_at.clone(),
            title: s.summary.title.clone(),
            preview_snippet: s.summary.preview_snippet.clone(),
            provider_url: s.payload.provider_url.clone(),
        }
    }
}

/// `text` as the direct-read commands print it: secrets masked when the
/// history's `masking` is on (SDS6; the daemon masks its responses the same
/// way).
fn shown(text: &str, mask: bool) -> std::borrow::Cow<'_, str> {
    if mask {
        std::borrow::Cow::Owned(ah_rest_server::data_access::masking::mask_text(text).0)
    } else {
        std::borrow::Cow::Borrowed(text)
    }
}

/// `value` as pretty JSON, every string masked when `mask` is set.
fn masked_json(value: &impl Serialize, mask: bool) -> Result<String> {
    let mut document = serde_json::to_value(value)?;
    if mask {
        let mut masked = 0usize;
        ah_rest_server::data_access::masking::mask_json_strings(&mut document, &mut masked);
    }
    Ok(serde_json::to_string_pretty(&document)?)
}

#[allow(clippy::disallowed_methods)]
async fn execute_list(args: ChatHistoryListArgs, mask: bool) -> Result<()> {
    let origin_filter = parse_origin_filter(&args.origin)?;
    let kind_filter = SessionKindFilter::parse(&args.kind);
    let provider_filter = args
        .service
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"));

    let store = open_session_store().await?;

    let sessions = store
        .list_sessions_filtered(
            kind_filter,
            origin_filter,
            provider_filter,
            args.browser_profile.as_deref(),
            args.limit,
        )
        .await
        .context("Failed to list encrypted chat sessions")?;

    if args.json {
        let items: Vec<SessionListItemJson> =
            sessions.iter().map(SessionListItemJson::from_decrypted).collect();
        println!("{}", masked_json(&items, mask)?);
        return Ok(());
    }

    if sessions.is_empty() {
        println!("No matching chat history sessions found.");
        return Ok(());
    }

    for s in &sessions {
        let email = s.account_email().unwrap_or("-");
        println!(
            "{}\t{}\t{}\t{}\tturns={}\t{}\t{}",
            s.session_id,
            s.provider,
            s.profile_name,
            email,
            s.turn_count,
            s.updated_at,
            shown(&s.summary.title, mask)
        );
    }

    Ok(())
}

/// The chat-session store `ah chat-history list`, `search` and `show` read
/// through: the seam both the SDS8 `daemon.sqlite` and the SDS3
/// `history.sqlite` implement (`ah_local_db::history::ChatSessionStore`;
/// `specs/Encrypted-Chat-History-Database.md` § "Page-level encryption of the
/// history database (SDS2, SDS3)", "The chat-session records"). Until the
/// cutover it is `daemon.sqlite`'s store, opened as before.
pub(crate) async fn open_session_store() -> Result<Box<dyn ChatSessionStore>> {
    open_session_store_raw()
        .await
        .context("Failed to open encrypted chat history store")
}

/// [`open_session_store`] with the store's own error, for callers that
/// report it in their own words.
pub(crate) async fn open_session_store_raw()
-> ah_local_db::chat_history::ChatHistoryResult<Box<dyn ChatSessionStore>> {
    Ok(open_history_backend_raw().await?.into_sessions())
}

/// The store [`open_session_store_raw`] returns the seam of, whole:
/// `ah chat-history sync` also reads the records' write times
/// (`HistoryBackend::hub_sync_candidates`).
pub(crate) async fn open_history_backend_raw()
-> ah_local_db::chat_history::ChatHistoryResult<ah_local_db::history::HistoryBackend> {
    // Opening `history.sqlite` makes this process the history-key holder
    // (SDS2 isolation), so from here on a foreign database is parsed only in
    // a helper process, as in the daemon (SDS3, "Foreign opens leave the
    // daemon").
    crate::daemon::runtime::install_foreign_database_helpers();
    let store = EncryptedChatHistoryStore::open_default_daemon(history_key_source()).await?;
    ah_local_db::history::open_history_backend(store).await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SearchHitJson {
    session_id: String,
    provider: String,
    profile_name: String,
    account_email: Option<String>,
    provider_conversation_id: Option<String>,
    origin_kind: String,
    bm25_score: f64,
    matched_turn_index: Option<u32>,
    updated_at: String,
    title: String,
    snippet: String,
}

#[allow(clippy::disallowed_methods)]
async fn execute_search(args: ChatHistorySearchArgs, mask: bool) -> Result<()> {
    let origin_filter = parse_origin_filter(&args.origin)?;
    let kind_filter = SessionKindFilter::parse(&args.kind);
    let provider = args
        .service
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
        .map(String::from);

    let store = open_session_store().await?;

    let query = ChatSearchQuery {
        query: args.query.clone(),
        origin_filter,
        provider,
        profile_name: args.browser_profile.clone(),
        limit: args.limit,
    };

    let hits = store
        .search_unified(&query, kind_filter)
        .await
        .context("Encrypted chat history search failed")?;

    if args.json {
        let mut out = Vec::with_capacity(hits.len());
        for h in &hits {
            let email = store
                .get_session(&h.session_id)
                .await
                .ok()
                .flatten()
                .and_then(|s| s.account_email().map(String::from));
            out.push(SearchHitJson {
                session_id: h.session_id.clone(),
                provider: h.provider.clone(),
                profile_name: h.profile_name.clone(),
                account_email: email,
                provider_conversation_id: h.provider_conversation_id.clone(),
                origin_kind: h.origin.origin_kind_str().to_string(),
                bm25_score: h.bm25_score,
                matched_turn_index: h.matched_turn_index,
                updated_at: h.updated_at.clone(),
                title: h.title.clone(),
                snippet: h.snippet.clone(),
            });
        }
        println!("{}", masked_json(&out, mask)?);
        return Ok(());
    }

    if hits.is_empty() {
        println!(
            "No matching conversations found for query {:?}.",
            args.query
        );
        return Ok(());
    }

    for h in &hits {
        println!(
            "[{:.2}] {}\t({}/{})\t{}\n  {}",
            h.bm25_score,
            h.session_id,
            h.provider,
            h.profile_name,
            shown(&h.title, mask),
            shown(&h.snippet, mask).replace('\n', " ")
        );
    }

    Ok(())
}

#[allow(clippy::disallowed_methods)]
async fn execute_show(args: ChatHistoryShowArgs, mask: bool) -> Result<()> {
    let store = open_session_store().await?;

    let mut session = store.get_session(&args.session_id).await?;
    if session.is_none() {
        // Also allow looking up by bare `provider_conversation_id` suffix.
        let all = store
            .list_sessions(SessionKindFilter::All, ChatOriginFilter::All, None, 5_000)
            .await?;
        session = all.into_iter().find(|s| {
            s.provider_conversation_id.as_deref() == Some(args.session_id.as_str())
                || s.session_id.ends_with(&format!(":{}", args.session_id))
        });
    }

    let Some(s) = session else {
        anyhow::bail!(
            "Chat session '{}' not found in encrypted store",
            args.session_id
        );
    };

    if args.json {
        let out = serde_json::json!({
            "sessionId": s.session_id,
            "sessionKind": s.session_kind().as_str(),
            "provider": s.provider,
            "profileName": s.profile_name,
            "accountEmail": s.account_email(),
            "providerConversationId": s.provider_conversation_id,
            "origin": s.origin,
            "cipher": s.cipher.as_str(),
            "turnCount": s.turn_count,
            "uncompressedBytes": s.uncompressed_bytes,
            "compressedBytes": s.compressed_bytes,
            "createdAt": s.created_at,
            "updatedAt": s.updated_at,
            "summary": s.summary,
            "payload": s.payload,
        });
        println!("{}", masked_json(&out, mask)?);
        return Ok(());
    }

    println!("# {}", shown(&s.payload.title, mask));
    println!(
        "Session ID: {} | Provider: {} | Profile: {} | Account: {} | Turns: {} | Size: {}B -> {}B (zstd+AEAD)",
        s.session_id,
        s.provider,
        s.profile_name,
        s.account_email().unwrap_or("-"),
        s.turn_count,
        s.uncompressed_bytes,
        s.compressed_bytes
    );
    if let Some(ref url) = s.payload.provider_url {
        println!("URL: {}", shown(url, mask));
    }
    println!();

    for turn in &s.payload.turns {
        let role_header = match turn.role {
            ChatRole::User => "## User",
            ChatRole::Assistant => "## Assistant",
            ChatRole::System => "## System",
            ChatRole::Tool => "## Tool",
        };
        println!("{role_header}\n\n{}\n", shown(&turn.content, mask));
    }

    Ok(())
}

/// Read each recorded profile's `metadata.json` on this device (read-only,
/// best effort: a profile whose file is missing or unreadable has no labels).
fn read_status_metadata(
    profiles: &[ah_local_db::chat_history::BackfillProfileStatus],
) -> BTreeMap<String, crate::chat_history_status::ProfileMeta> {
    let mut out = BTreeMap::new();
    for name in profiles.iter().map(|p| p.profile_name.as_str()) {
        if out.contains_key(name) || validate_profile_name(name).is_err() {
            continue;
        }
        let Ok(dir) = resolve_profile_dir(Some(name)) else {
            continue;
        };
        let meta = std::fs::read_to_string(dir.join("metadata.json"))
            .ok()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
            .map(|value| crate::chat_history_status::ProfileMeta::from_json(&value))
            .unwrap_or_default();
        out.insert(name.to_string(), meta);
    }
    out
}

/// Execute `ah chat-history status` (`specs/CLI/chat-history.md` § "ah
/// chat-history status"): the default view, `--details`, and the JSON, whose
/// HBR6 fields are computed as before and to which `summary`, `profiles`,
/// `attention` and `conflictingAccounts` are added.
#[allow(clippy::disallowed_methods)]
async fn execute_status(args: ChatHistoryStatusArgs) -> Result<()> {
    use crate::chat_history_status as status;

    let store = open_session_store().await?;
    let sync = store.sync_state()?;
    let fts_snapshot = store.search_index_summary("latest").await.ok().flatten();
    let storage = store.storage_totals().await?;
    // Per (provider, account, context): what the store knows of every listed
    // conversation (`specs/Chat-History-Sync-State.md` §7).
    let sync_blocks = sync.sync_status().await?;
    let open_report = store.open_report().clone();
    if !args.json {
        report_open_maintenance(store.as_ref());
    }

    let profiles = sync.list_backfill_profile_statuses().await?;
    let data = status::StatusData {
        now: Utc::now(),
        chat_counts: store.chat_session_counts().await?,
        coding_sessions: store.coding_session_count().await?,
        metadata: read_status_metadata(&profiles),
        profiles,
        accounts: sync.list_chat_accounts().await?,
        account_sync: sync.account_sync_summaries().await?,
        throttles: sync.list_account_throttles().await?,
        conflicts: store.conflicting_account_conversations().await?,
        this_device: gethostname::gethostname().to_string_lossy().trim().to_string(),
        login_session_available: cfg!(target_os = "linux"),
    };
    let report = status::build_report(&data);

    if args.json {
        // The HBR6 fields, unchanged: computed as before from the decrypted
        // sessions, so existing readers see the same values.
        let all_sessions = store
            .list_sessions(SessionKindFilter::All, ChatOriginFilter::All, None, 10_000)
            .await?;
        let mut total_uncompressed = 0usize;
        let mut total_compressed = 0usize;
        let mut by_provider: BTreeMap<String, usize> = BTreeMap::new();
        // Per (provider, account key), with the label (CLI page § "JSON",
        // HBR8); sessions without an account key (coding sessions, other
        // providers) are counted under a null key.
        let mut by_account: BTreeMap<(String, Option<String>), (Option<String>, usize)> =
            BTreeMap::new();
        let mut by_profile: BTreeMap<String, usize> = BTreeMap::new();
        for s in &all_sessions {
            total_uncompressed += s.uncompressed_bytes;
            total_compressed += s.compressed_bytes;
            *by_provider.entry(s.provider.clone()).or_insert(0) += 1;
            *by_profile.entry(s.profile_name.clone()).or_insert(0) += 1;
            let entry = by_account
                .entry((s.provider.clone(), s.account_key.clone()))
                .or_insert_with(|| {
                    (
                        s.account_key.as_ref().and(s.account_email().map(String::from)),
                        0,
                    )
                });
            entry.1 += 1;
        }
        let out = serde_json::json!({
            "totalSessions": all_sessions.len(),
            "totalUncompressedBytes": total_uncompressed,
            "totalCompressedEncryptedBytes": total_compressed,
            "byProvider": by_provider,
            "byProfile": by_profile,
            "byAccount": by_account
                .into_iter()
                .map(|((provider, account_key), (account_email, sessions))| {
                    serde_json::json!({
                        "provider": provider,
                        "accountKey": account_key,
                        "accountEmail": account_email,
                        "sessions": sessions,
                    })
                })
                .collect::<Vec<_>>(),
            "ftsSnapshotDocuments": fts_snapshot.as_ref().map(|f| f.documents).unwrap_or(0),
            "ftsSnapshotCoveredUpTo": fts_snapshot.as_ref().map(|f| f.covered_up_to.clone()),
            "storageByProvider": storage,
            "syncState": sync_blocks,
            "mergedDuplicates": open_report.merged_duplicates,
            "conflictingAccountGroups": open_report.conflicting_account_groups,
            "summary": report.summary,
            "profiles": report.profiles,
            "attention": report.attention,
            "conflictingAccounts": report.conflicting_accounts,
        });
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }

    print!("{}", status::render_text(&report, &data));
    if args.details {
        println!();
        print!(
            "{}",
            status::render_details(
                &report,
                &data,
                &status::DetailData {
                    storage: &storage,
                    fts_documents: fts_snapshot.as_ref().map(|f| f.documents),
                    fts_covered_up_to: fts_snapshot.as_ref().map(|f| f.covered_up_to.as_str()),
                    sync_blocks: &sync_blocks,
                    merged_duplicates: &open_report.merged_duplicates,
                },
            )
        );
    } else {
        println!();
        println!("Details: ah chat-history status --details");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_local_db::chat_history::{
        ChatAeadCipher, ChatConversationPayload, ChatOrigin, ChatSurface,
    };
    use cloud_coding::{BackfillExtractedThread, BackfillExtractedTurn, BackfillFailure};

    fn failure(id: &str, status: u16) -> BackfillFailure {
        BackfillFailure {
            id: id.to_string(),
            status,
            error: None,
            account_context: None,
        }
    }

    /// A sweep with nothing left unread is `ok` (also with zero conversations),
    /// unread conversations make it `partial`, rate-limited ones `throttled`
    /// (a 403 counts once a 429 was seen), and an ending failure wins.
    #[test]
    #[serial_test::parallel(env)]
    fn final_sweep_outcome_from_failures() {
        assert_eq!(
            final_sweep_outcome(None, &[], OutcomeSignals::default()),
            (SweepOutcome::Ok, 0, 0)
        );
        assert_eq!(
            final_sweep_outcome(
                None,
                &[failure("a", 500), failure("b", 403)],
                OutcomeSignals::default()
            ),
            (SweepOutcome::Partial, 2, 0)
        );
        assert_eq!(
            final_sweep_outcome(
                None,
                &[failure("a", 429), failure("b", 403), failure("c", 0)],
                OutcomeSignals::default()
            ),
            (SweepOutcome::Throttled, 3, 2)
        );
        assert_eq!(
            final_sweep_outcome(
                Some(SweepOutcome::NotAuthenticated),
                &[],
                OutcomeSignals {
                    throttle_stopped: true,
                    scraped: 1,
                    ..OutcomeSignals::default()
                }
            ),
            (SweepOutcome::NotAuthenticated, 0, 0)
        );
        assert_eq!(
            serde_json::to_value(SweepOutcome::NotAuthenticated).expect("serialize"),
            serde_json::json!("not-authenticated")
        );
        assert_eq!(SweepOutcome::NotAuthenticated.as_str(), "not-authenticated");
    }

    /// HBR3 (§6.6): a stored page-scraped conversation, a listing from the
    /// page, or conversations left unread make a sweep with no failure
    /// `partial`; a throttle stop makes it `throttled` even with no failure
    /// (and its 403 counts as throttled), and `throttled` beats `partial`.
    #[test]
    #[serial_test::parallel(env)]
    fn final_sweep_outcome_reports_degraded_and_stopped_sweeps() {
        let only = |signals| final_sweep_outcome(None, &[], signals);
        let scraped = OutcomeSignals {
            scraped: 2,
            ..OutcomeSignals::default()
        };
        assert_eq!(only(scraped), (SweepOutcome::Partial, 0, 0));
        let page = OutcomeSignals {
            page_listing: true,
            ..OutcomeSignals::default()
        };
        assert_eq!(only(page), (SweepOutcome::Partial, 0, 0));
        let deferred = OutcomeSignals {
            deferred: 3,
            ..OutcomeSignals::default()
        };
        assert_eq!(only(deferred), (SweepOutcome::Partial, 0, 0));
        let stopped = OutcomeSignals {
            throttle_stopped: true,
            scraped: 1,
            deferred: 3,
            ..OutcomeSignals::default()
        };
        assert_eq!(only(stopped), (SweepOutcome::Throttled, 0, 0));
        assert_eq!(
            final_sweep_outcome(None, &[failure("a", 403)], stopped),
            (SweepOutcome::Throttled, 1, 1)
        );
        assert_eq!(
            final_sweep_outcome(Some(SweepOutcome::Error), &[failure("a", 429)], stopped),
            (SweepOutcome::Error, 1, 1)
        );
    }

    /// A sweep whose state could not be recorded names the outcome it would
    /// have had and the failed write first, then any error of its own, and
    /// its text line shows that reason rather than the throttle window.
    #[test]
    #[serial_test::parallel(env)]
    fn unrecorded_state_error_keeps_the_original_outcome_visible() {
        assert_eq!(
            unrecorded_state_error(SweepOutcome::Throttled, None, "invented cause"),
            "throttled, but the throttle window could not be recorded: invented cause"
        );
        assert_eq!(
            unrecorded_state_error(SweepOutcome::Partial, None, "invented cause"),
            "partial, but the backfill sweep state could not be recorded: invented cause"
        );
        assert_eq!(
            unrecorded_state_error(
                SweepOutcome::NotAuthenticated,
                Some("invented signed-out page"),
                "invented cause"
            ),
            "not-authenticated, but the backfill sweep state could not be recorded: \
             invented cause; the sweep's own error: invented signed-out page"
        );

        let mut report = ProfileSweepReport::not_started(
            "chatgpt",
            "invented-profile",
            None,
            SweepOutcome::Error,
        );
        report.retry_not_before = Some("2026-10-20T08:00:02Z".to_string());
        report.error = Some(unrecorded_state_error(
            SweepOutcome::Throttled,
            None,
            "invented cause",
        ));
        report.reason = Some(SweepReason::StoreError);
        // The text line names the reason in place of the error's text (§6.5
        // "Reasons"), which the JSON report keeps in `error`.
        assert!(
            report.text_line().ends_with(" - store-error"),
            "{}",
            report.text_line()
        );
        report.reason = Some(SweepReason::TimedOut);
        report.timeout_secs = Some(30);
        assert!(
            report.text_line().ends_with(" - timed-out (30s limit)"),
            "{}",
            report.text_line()
        );
    }

    /// A stop's window is its `Retry-After`, or 900 s without one, and only a
    /// window still in the future keeps a sweep from starting.
    #[test]
    #[serial_test::parallel(env)]
    fn throttle_windows() {
        let at = DateTime::parse_from_rfc3339("2026-10-20T08:00:00Z")
            .expect("valid time")
            .with_timezone(&Utc);
        let stop = |retry_after_secs| cloud_coding::BackfillThrottleStop {
            status: 429,
            retry_after_secs,
        };
        assert_eq!(
            rfc3339_secs(retry_not_before(&stop(Some(2)), at)),
            "2026-10-20T08:00:02Z"
        );
        assert_eq!(
            rfc3339_secs(retry_not_before(&stop(None), at)),
            "2026-10-20T08:15:00Z"
        );
        // An absurd `Retry-After` is clamped to 366 days, not overflowed.
        assert_eq!(
            rfc3339_secs(retry_not_before(&stop(Some(u64::MAX)), at)),
            "2027-10-21T08:00:00Z"
        );
        let state = |until: &str| ah_local_db::chat_history::BackfillSweepState {
            throttled_until: Some(until.to_string()),
            ..ah_local_db::chat_history::BackfillSweepState::default()
        };
        assert_eq!(
            open_throttle_window(&state("2026-10-20T08:00:01Z"), at),
            Some("2026-10-20T08:00:01Z".to_string())
        );
        assert_eq!(
            open_throttle_window(&state("2026-10-20T08:00:00Z"), at),
            None
        );
        assert_eq!(open_throttle_window(&state("not a time"), at), None);
        assert_eq!(
            open_throttle_window(
                &ah_local_db::chat_history::BackfillSweepState::default(),
                at
            ),
            None
        );
    }

    fn thread(
        created_at: Option<&str>,
        updated_at: Option<&str>,
        turn_times: &[Option<&str>],
    ) -> BackfillExtractedThread {
        BackfillExtractedThread {
            id: "conv-1".to_string(),
            title: Some("A conversation".to_string()),
            created_at: created_at.map(str::to_string),
            updated_at: updated_at.map(str::to_string),
            url: None,
            turns: turn_times
                .iter()
                .enumerate()
                .map(|(i, t)| BackfillExtractedTurn {
                    role: if i % 2 == 0 { "user" } else { "assistant" }.to_string(),
                    content: format!("turn {i}"),
                    created_at: None,
                    // The Electron handler sends per-turn times as `timestamp`.
                    timestamp: t.map(str::to_string),
                    model: None,
                    citations: Vec::new(),
                })
                .collect(),
            markdown: String::new(),
            model: None,
            source: None,
        }
    }

    fn existing(created_at: &str, updated_at: &str) -> DecryptedChatSession {
        use ah_local_db::chat_history::ChatSessionSummary;
        DecryptedChatSession {
            session_id: "gemini:work:conv-1".to_string(),
            provider: "gemini".to_string(),
            profile_name: "work".to_string(),
            provider_conversation_id: Some("conv-1".to_string()),
            origin: ChatOrigin::Human {
                surface: ChatSurface::Backfill,
            },
            cipher: ChatAeadCipher::Aes256Gcm,
            turn_count: 0,
            uncompressed_bytes: 0,
            compressed_bytes: 0,
            created_at: created_at.to_string(),
            updated_at: updated_at.to_string(),
            summary: ChatSessionSummary {
                title: String::new(),
                preview_snippet: String::new(),
                model: None,
                tags: Vec::new(),
            },
            payload: ChatConversationPayload {
                title: String::new(),
                provider_url: None,
                model: None,
                turns: Vec::new(),
                extra_metadata: BTreeMap::new(),
            },
            account_key: None,
            account_label: None,
        }
    }

    fn now() -> DateTime<Utc> {
        parse_chat_timestamp("2026-10-16T12:00:00Z").unwrap()
    }

    #[test]
    #[serial_test::parallel(env)]
    fn provider_conversation_times_are_used_and_canonicalized() {
        let t = thread(
            Some("2025-06-01T10:00:00.123456Z"),
            Some("2025-06-02T08:30:00+02:00"),
            &[],
        );
        let times = resolve_session_times(&t, None, now());
        assert_eq!(times.created_at, "2025-06-01T10:00:00.123Z");
        assert_eq!(times.updated_at, "2025-06-02T06:30:00.000Z");
        assert_eq!(times.source, TimestampSource::Provider);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn turn_times_widen_the_conversation_range() {
        // Only per-turn times (as sent under the `timestamp` key).
        let t = thread(
            None,
            None,
            &[
                Some("2025-03-01T09:00:00Z"),
                None,
                Some("2025-03-04T09:00:00Z"),
            ],
        );
        let times = resolve_session_times(&t, None, now());
        assert_eq!(times.created_at, "2025-03-01T09:00:00.000Z");
        assert_eq!(times.updated_at, "2025-03-04T09:00:00.000Z");
        assert_eq!(times.source, TimestampSource::Provider);

        // A listing time older than the newest turn is widened by the turn.
        let t = thread(
            Some("2025-03-02T00:00:00Z"),
            Some("2025-03-03T00:00:00Z"),
            &[Some("2025-03-01T00:00:00Z"), Some("2025-03-05T00:00:00Z")],
        );
        let times = resolve_session_times(&t, None, now());
        assert_eq!(times.created_at, "2025-03-01T00:00:00.000Z");
        assert_eq!(times.updated_at, "2025-03-05T00:00:00.000Z");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn only_one_provider_time_fills_both_fields() {
        let t = thread(None, Some("2025-05-05T05:05:05Z"), &[]);
        let times = resolve_session_times(&t, None, now());
        assert_eq!(times.created_at, "2025-05-05T05:05:05.000Z");
        assert_eq!(times.updated_at, "2025-05-05T05:05:05.000Z");

        let t = thread(Some("2025-05-05T05:05:05Z"), None, &[]);
        let times = resolve_session_times(&t, None, now());
        assert_eq!(times.updated_at, "2025-05-05T05:05:05.000Z");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn inverted_provider_times_are_clamped() {
        let t = thread(
            Some("2025-05-06T00:00:00Z"),
            Some("2025-05-05T00:00:00Z"),
            &[],
        );
        let times = resolve_session_times(&t, None, now());
        assert_eq!(times.created_at, "2025-05-05T00:00:00.000Z");
        assert_eq!(times.updated_at, "2025-05-05T00:00:00.000Z");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn missing_times_keep_the_stored_row_and_new_rows_use_backfill_time() {
        let t = thread(None, None, &[None]);
        let stored = existing("2024-01-01T00:00:00Z", "2024-02-01T00:00:00Z");
        let times = resolve_session_times(&t, Some(&stored), now());
        assert_eq!(times.created_at, "2024-01-01T00:00:00.000Z");
        assert_eq!(times.updated_at, "2024-02-01T00:00:00.000Z");
        assert_eq!(times.source, TimestampSource::Existing);

        let times = resolve_session_times(&t, None, now());
        assert_eq!(times.updated_at, "2026-10-16T12:00:00.000Z");
        assert_eq!(times.source, TimestampSource::BackfillTime);

        // Unparseable provider strings count as missing.
        let t = thread(Some("n/a"), Some(""), &[]);
        let times = resolve_session_times(&t, Some(&stored), now());
        assert_eq!(times.source, TimestampSource::Existing);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn turn_timestamp_key_deserializes_and_reaches_chat_turns() {
        let raw = r#"{
            "id": "abc",
            "createdAt": "2025-01-01T00:00:00.000Z",
            "updatedAt": "2025-01-02T00:00:00.000Z",
            "turns": [
                {"index": 0, "role": "user", "content": "hi", "timestamp": "2025-01-01T00:00:00.000Z"},
                {"index": 1, "role": "assistant", "content": "hello", "timestamp": "2025-01-01T00:00:05+00:00"}
            ],
            "markdown": ""
        }"#;
        let t: BackfillExtractedThread = serde_json::from_str(raw).unwrap();
        assert_eq!(t.created_at.as_deref(), Some("2025-01-01T00:00:00.000Z"));
        let turns = build_chat_turns(&t.turns, &t.markdown);
        assert_eq!(
            turns[1].created_at.as_deref(),
            Some("2025-01-01T00:00:05.000Z")
        );
    }

    /// The Electron side sends per-turn citations and models and the raw
    /// provider payload; all of them must reach what is stored.
    #[test]
    #[serial_test::parallel(env)]
    fn citations_models_and_source_capture_deserialize() {
        let raw = r#"{
            "id": "conv-9",
            "model": "gemini-3.1-pro",
            "turns": [
                {"index": 0, "role": "user", "content": "Which key?"},
                {"index": 1, "role": "assistant", "model": "gemini-3.1-pro",
                 "content": "The prefix key.[\\[1\\]](https://example.org/a)",
                 "citations": [
                    {"index": 1, "url": "https://example.org/a", "title": "A", "citedText": "The prefix key."},
                    {"index": 2, "title": "notes.md, passage 3", "kind": "file"}
                 ]}
            ],
            "markdown": "",
            "source": {"provider": "gemini", "schema": "gemini.batchexecute.hNvQHb/v1",
                       "capturedAt": "2026-10-16T12:00:00Z", "body": "{\"rpc\":\"hNvQHb\",\"pages\":[]}"}
        }"#;
        let t: BackfillExtractedThread = serde_json::from_str(raw).unwrap();
        assert_eq!(t.model.as_deref(), Some("gemini-3.1-pro"));
        let source = t.source.as_ref().unwrap();
        assert_eq!(source.schema, "gemini.batchexecute.hNvQHb/v1");
        assert_eq!(source.body, r#"{"rpc":"hNvQHb","pages":[]}"#);

        let turns = build_chat_turns(&t.turns, &t.markdown);
        assert!(turns[0].citations.is_empty());
        assert_eq!(turns[0].model, None);
        assert_eq!(turns[1].model.as_deref(), Some("gemini-3.1-pro"));
        assert_eq!(turns[1].citations.len(), 2);
        assert_eq!(
            turns[1].citations[0].cited_text.as_deref(),
            Some("The prefix key.")
        );
        assert_eq!(turns[1].citations[1].kind.as_deref(), Some("file"));
        assert_eq!(turns[1].citations[1].url, None);
    }

    /// `--browser-profile all` sweeps every valid directory and names every
    /// other one with its reason; plain files are not profiles at all.
    #[test]
    #[serial_test::parallel(env)]
    fn scan_profiles_dir_reports_every_invalid_directory() {
        let base = tempfile::tempdir().expect("tempdir");
        for dir in ["work", "default", "alice@example.test", "Bad Name", "-dash"] {
            std::fs::create_dir(base.path().join(dir)).expect("mkdir");
        }
        std::fs::write(base.path().join("notes.txt"), "not a profile").expect("write file");
        // Linux, not `unix`: APFS and HFS+ refuse a filename that is not
        // valid UTF-8 and answer EILSEQ ("Illegal byte sequence", errno 92 on
        // Darwin), so this case cannot be CONSTRUCTED on macOS -- the test
        // failed in `mkdir`, before reaching anything it is about. ext4 and
        // the other Linux filesystems take arbitrary bytes in a name.
        //
        // What this costs is stated rather than left to be found: the
        // "not valid UTF-8" arm of `scan_profiles_dir` is therefore unproven
        // on macOS. It is reachable there -- `read_dir` can still yield a
        // non-UTF-8 name from a filesystem that permits one, such as a mounted
        // ext4 image -- but no test here can create one to prove it.
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::ffi::OsStrExt;
            let raw = std::ffi::OsStr::from_bytes(b"latin1-\xe9");
            std::fs::create_dir(base.path().join(raw)).expect("mkdir non-utf8");
        }

        let resolved = scan_profiles_dir(base.path()).expect("scan");
        let swept: Vec<&str> = resolved.profiles.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(swept, ["default", "alice@example.test", "work"]);

        let mut expected = vec!["-dash", "Bad Name"];
        if cfg!(target_os = "linux") {
            expected.push("latin1-\u{fffd}");
        }
        let skipped: Vec<&str> = resolved.skipped.iter().map(|s| s.profile_name.as_str()).collect();
        assert_eq!(skipped, expected);
        for skipped in &resolved.skipped {
            if skipped.profile_name.starts_with("latin1-") {
                assert_eq!(skipped.reason, "the directory name is not valid UTF-8");
            } else {
                assert!(
                    skipped.reason.contains("invalid profile name"),
                    "{skipped:?}"
                );
            }
        }

        let err = ensure_no_skipped_profile_dirs(&resolved.skipped).expect_err("must fail");
        let headline = format!(
            "{} browser profile directories were not backfilled",
            expected.len()
        );
        assert!(err.to_string().contains(&headline), "{err}");
        assert!(ensure_no_skipped_profile_dirs(&[]).is_ok());
    }

    /// A missing profiles dir is no profiles, not an error.
    #[test]
    #[serial_test::parallel(env)]
    fn scan_profiles_dir_without_base_dir_is_empty() {
        let base = tempfile::tempdir().expect("tempdir");
        let resolved = scan_profiles_dir(&base.path().join("absent")).expect("scan");
        assert!(resolved.profiles.is_empty() && resolved.skipped.is_empty());
    }
}
