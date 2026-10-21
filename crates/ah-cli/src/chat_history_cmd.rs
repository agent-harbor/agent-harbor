// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah chat-history` — backfill, list, search, inspect, and check status of the
//! local zstd-compressed, AEAD-encrypted chat history database (`daemon.sqlite`).

use std::collections::BTreeMap;
use std::path::Path;

use agent_browser_profiles::{resolve_base_dir, resolve_profile_dir, validate_profile_name};
use ah_local_db::chat_history::{
    BackfillSyncPlanner, ChatAeadCipher, ChatConversationPayload, ChatOrigin, ChatOriginFilter,
    ChatRole, ChatSearchQuery, ChatSurface, ChatTurn, DecryptedChatSession,
    EncryptedChatHistoryStore, ProviderThreadSummary, SessionKindFilter, UpsertChatSessionRequest,
    format_chat_timestamp, normalize_chat_timestamp, parse_chat_timestamp,
};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use clap::{Args, Subcommand};
use serde::Serialize;

use crate::chat_history_staleness::{SessionStaleness, StalenessProbe};
use crate::cloud_coding::{self, ChatService};
use crate::display_session::DisplaySession;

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

    # Search encrypted conversations using the two-tier HMAC blind index + BM25 ranker
    ah chat-history search "Rust async trait"

    # Show a specific decrypted conversation transcript
    ah chat-history show gemini:alice@example.com:f081e451e9e11234

    # Inspect database statistics and per-(provider, profile) sync cursors
    ah chat-history status

    # Seal this device's chat history for another device of the same vault
    ah chat-history export --to-device workstation --output history.ahh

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
    /// Search encrypted chat and coding sessions via the HMAC blind index and BM25 ranker.
    Search(ChatHistorySearchArgs),
    /// Decrypt and display the full transcript of a stored session.
    Show(ChatHistoryShowArgs),
    /// Show encrypted chat history store statistics and backfill cursor status.
    Status(ChatHistoryStatusArgs),
    /// Write chat sessions to an `AHH1` bundle sealed to this vault's identity
    /// key, for import on another device of the same vault.
    Export(crate::chat_history_bundle_cmd::ChatHistoryExportArgs),
    /// Verify an `AHH1` bundle of this vault and import its sessions.
    Import(crate::chat_history_bundle_cmd::ChatHistoryImportArgs),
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

    /// Re-extract and overwrite conversations even if already stored in the database.
    #[arg(long)]
    pub force: bool,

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
    /// Output as JSON.
    #[arg(long)]
    pub json: bool,
}

/// Conversations requested per `backfillThreads` call; each chunk is stored
/// before the next is requested.
const BACKFILL_CHUNK_SIZE: usize = 50;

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

/// The chat history key source the CLI uses: the production loader for the
/// configured storage. There is no fallback key.
pub fn history_key_source() -> std::sync::Arc<dyn ah_local_db::ChatHistoryKeySource> {
    std::sync::Arc::new(ah_local_db::ChatHistoryMasterKeyLoader::new(
        configured_history_key_storage(),
    ))
}

/// Conversations to request in the next chunk of a sweep capped at `limit`
/// that has extracted `extracted` so far; `None` once the cap is reached.
fn next_chunk_size(limit: u64, extracted: usize) -> Option<usize> {
    let remaining = usize::try_from(limit).unwrap_or(usize::MAX).saturating_sub(extracted);
    (remaining > 0).then(|| remaining.min(BACKFILL_CHUNK_SIZE))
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

    /// Whether a single-profile, single-provider run exits non-zero with it.
    fn fails_single_sweep(self) -> bool {
        match self {
            Self::NotAuthenticated | Self::Error => true,
            Self::Ok | Self::Throttled | Self::Partial | Self::NoCookies => false,
        }
    }
}

/// The failure that ended a sweep early.
struct SweepFailure {
    outcome: SweepOutcome,
    message: String,
    /// The JSON-RPC code the automation host answered with, if it did.
    code: Option<i32>,
}

impl SweepFailure {
    /// Classify a failed `backfillThreads` call: the JSON-RPC code decides
    /// whether the profile is signed out (see
    /// [`cloud_coding::is_authentication_error`]).
    fn from_error(err: &anyhow::Error) -> Self {
        let outcome = if cloud_coding::is_authentication_error(err) {
            SweepOutcome::NotAuthenticated
        } else {
            SweepOutcome::Error
        };
        Self {
            outcome,
            message: format!("{err:#}"),
            code: cloud_coding::automation_rpc_error(err).map(|e| e.code),
        }
    }
}

/// Running totals of one `(provider, profile)` sweep across its chunks.
#[derive(Default)]
struct SweepTotals {
    discovered: usize,
    extracted: usize,
    synced: usize,
    /// Page-scraped conversations not stored over a source-captured row.
    kept_captured: usize,
    account_email: Option<String>,
    /// Listed conversations not read, by id. A conversation a later chunk
    /// reads is removed again.
    failures: BTreeMap<String, cloud_coding::BackfillFailure>,
    /// The failure that ended the sweep, if any.
    failure: Option<SweepFailure>,
    /// Page-scraped conversations stored (no source capture).
    scraped: usize,
    /// `page` once any chunk listed from the page, else the hosts' answer.
    listing_source: Option<String>,
    /// Listed conversations the last chunk left unread because it stopped early.
    deferred: Vec<String>,
    /// The throttle stop that ended the sweep, and when it was received.
    throttle_stop: Option<(cloud_coding::BackfillThrottleStop, DateTime<Utc>)>,
    /// A chunk saw an HTTP 429, so later chunks treat a 403 as a stop.
    saw_429: bool,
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

/// The throttle window of `state` that is still open at `now`, if any.
fn open_throttle_window(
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
        // failed write is what the line must show.
        if let (SweepOutcome::Error, Some(error)) = (self.outcome, &self.error) {
            line.push_str(" - ");
            line.push_str(error.lines().next().unwrap_or("failed"));
        } else if let Some(retry_not_before) = &self.retry_not_before {
            line.push_str(" - throttled; retry after ");
            line.push_str(retry_not_before);
        } else if let Some(staleness) = &self.staleness {
            line.push_str(" - ");
            line.push_str(&staleness.summary());
        } else if let Some(error) = &self.error {
            line.push_str(" - ");
            line.push_str(error.lines().next().unwrap_or("failed"));
        }
        line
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
            ChatHistoryCommands::List(mut args) => {
                if global_json {
                    args.json = true;
                }
                direct_read("list")?;
                execute_list(args, mask).await
            }
            ChatHistoryCommands::Search(mut args) => {
                if global_json {
                    args.json = true;
                }
                direct_read("search")?;
                execute_search(args, mask).await
            }
            ChatHistoryCommands::Show(mut args) => {
                if global_json {
                    args.json = true;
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
                direct_read("export")?;
                crate::chat_history_bundle_cmd::execute_export(args, config).await
            }
            ChatHistoryCommands::Import(mut args) => {
                if global_json {
                    args.json = true;
                }
                crate::chat_history_bundle_cmd::execute_import(args, config).await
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

/// Read the configured account email for `(profile_path, provider)` from
/// `<profile_path>/metadata.json`, if present.
fn read_profile_metadata_email(profile_path: &Path, provider: &str) -> Option<String> {
    let meta_path = profile_path.join("metadata.json");
    let raw = std::fs::read_to_string(meta_path).ok()?;
    let val: serde_json::Value = serde_json::from_str(&raw).ok()?;
    if let Some(prov_email) = val
        .get("providerEmails")
        .and_then(|m| m.get(provider))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(prov_email.to_string());
    }
    if let Some(email) = val
        .get("email")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(email.to_string());
    }
    None
}

/// Write back a discovered `account_email` for `provider` into `<profile_path>/metadata.json`
/// so future runs and profile inspections retain the account mapping.
fn persist_profile_metadata_email(profile_path: &Path, provider: &str, email: &str) {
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

    if !obj.contains_key("email") {
        obj.insert(
            "email".to_string(),
            serde_json::Value::String(email.to_string()),
        );
    }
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
const TIMESTAMP_SOURCE_KEY: &str = "timestamp_source";

/// Where a backfilled session's `created_at`/`updated_at` came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TimestampSource {
    /// Reported by the provider (conversation or per-turn times).
    Provider,
    /// Synthesized from the provider sidebar's recency order; the relative
    /// order is right but the absolute times are not.
    SidebarRank,
    /// The provider reported nothing; the times already stored were kept.
    Existing,
    /// Nothing known at all; the time of the backfill run.
    BackfillTime,
}

impl TimestampSource {
    fn as_str(self) -> &'static str {
        match self {
            Self::Provider => "provider",
            Self::SidebarRank => "sidebar_rank",
            Self::Existing => "existing",
            Self::BackfillTime => "backfill_time",
        }
    }
}

/// Resolved, canonical session times for one backfilled conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SessionTimes {
    created_at: String,
    updated_at: String,
    source: TimestampSource,
}

/// Decide a backfilled conversation's `created_at`/`updated_at`.
///
/// The provider's own times win: the conversation-level times from the
/// listing/detail API, widened by any per-turn times (the earliest turn bounds
/// creation, the latest bounds last activity). Approximate sidebar-rank times
/// are used only for a conversation that has no row yet, because a stored row
/// may already hold real times from an earlier sync. With no time at all the
/// stored row's times are kept, and only a brand-new row falls back to the
/// time of the backfill run.
fn resolve_session_times(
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

    let approximate = extracted
        .timestamp_source
        .as_deref()
        .is_some_and(|s| s.eq_ignore_ascii_case(TimestampSource::SidebarRank.as_str()));

    let existing_times = existing.and_then(|s| {
        Some((
            parse_chat_timestamp(&s.created_at)?,
            parse_chat_timestamp(&s.updated_at)?,
        ))
    });

    let (created, updated, source) = match (earliest.or(latest), latest.or(earliest)) {
        (Some(created), Some(updated)) if !approximate || existing_times.is_none() => {
            let source = if approximate {
                TimestampSource::SidebarRank
            } else {
                TimestampSource::Provider
            };
            (created, updated, source)
        }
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
fn build_chat_turns(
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
    let request_spacing_ms = config
        .config
        .ask()
        .cloned()
        .unwrap_or_default()
        .backfill_request_spacing_ms_or_default(args.request_spacing_ms)
        .map_err(anyhow::Error::msg)?;

    let store = EncryptedChatHistoryStore::open_default_daemon(history_key_source())
        .await
        .context("Failed to open encrypted chat history store")?;

    // Preload existing sessions so we can skip already-downloaded conversation
    // IDs unless `--force` is set, and so a re-sync that learns no provider
    // time for a conversation keeps the times already stored for it.
    let existing_sessions = store
        .list_sessions(SessionKindFilter::Chat, ChatOriginFilter::All, None, 10_000)
        .await
        .unwrap_or_default();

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
                reports.push(ProfileSweepReport::not_started(
                    &provider,
                    profile_name,
                    metadata_email,
                    SweepOutcome::NoCookies,
                ));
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
            // never overwritten with a guess (see where it is recorded).
            let previous_state = match store.get_backfill_sweep_state(&provider, profile_name).await
            {
                Ok(state) => Some(state),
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
                        reports.push(report);
                        continue;
                    }
                    // Printed in `--json` mode too: stderr is not the report
                    // channel, and the user must learn the state is unreadable.
                    eprintln!(
                        "[chat-history] Warning: provider={provider} profile={profile_name}: {reason}; sweeping anyway (--ignore-throttle)"
                    );
                    None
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

            // A resumed sweep skips what is already captured: every stored
            // conversation of this provider with a source capture. A
            // page-scraped row is read again, so its capture replaces it.
            let skip_ids: Vec<String> = if args.force {
                Vec::new()
            } else {
                match store.captured_conversation_ids(&provider).await {
                    Ok(ids) => ids,
                    Err(err) => {
                        // Never fall back to an empty skip set: that would
                        // read the whole account again.
                        let mut report = ProfileSweepReport::not_started(
                            &provider,
                            profile_name,
                            metadata_email,
                            SweepOutcome::Error,
                        );
                        report.error = Some(format!(
                            "Failed to read the captured conversations: {err:#}"
                        ));
                        reports.push(report);
                        continue;
                    }
                }
            };

            if !args.json {
                eprintln!(
                    "[chat-history] Backfilling provider={} profile={}{} (skip_existing={})...",
                    provider,
                    profile_name,
                    metadata_email.as_deref().map(|e| format!(" ({e})")).unwrap_or_default(),
                    skip_ids.len()
                );
            }

            // Ask for the conversations in chunks, storing each before the
            // next is requested: a provider that rate-limits (ChatGPT) can
            // take hours over a large account, and one long RPC would lose
            // everything to its timeout.
            let mut skip = skip_ids.clone();
            let mut sweep = SweepTotals {
                account_email: metadata_email.clone(),
                ..SweepTotals::default()
            };
            'chunks: loop {
                let Some(chunk_limit) = next_chunk_size(args.limit, sweep.extracted) else {
                    break;
                };
                let profile_path_cloned = profile_path.clone();
                let skip_ids_cloned = skip.clone();
                let limit = Some(chunk_limit as u64);
                let timeout = args.timeout;
                let pacing = cloud_coding::BackfillPacing {
                    request_spacing_ms,
                    throttled_earlier: sweep.saw_429,
                };

                let rpc_outcome = tokio::task::spawn_blocking(move || -> Result<_> {
                    let display_session = DisplaySession::ensure()?;
                    cloud_coding::backfill_threads(
                        service,
                        &profile_path_cloned,
                        limit,
                        &skip_ids_cloned,
                        pacing,
                        timeout,
                        &display_session,
                    )
                })
                .await
                .context("backfill_threads blocking task join error")?;

                match rpc_outcome {
                    Ok(resp) => {
                        let effective_email = resp
                            .account_email
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(String::from)
                            .or_else(|| metadata_email.clone());

                        if let Some(ref email) = effective_email {
                            persist_profile_metadata_email(profile_path, &provider, email);
                        }

                        let discovered_count = resp.discovered_threads.len();
                        sweep.discovered = sweep.discovered.max(discovered_count);
                        sweep.account_email = effective_email.clone();

                        let mut synced_in_batch = 0usize;
                        let backfill_time = Utc::now();

                        for extracted in &resp.threads {
                            let turns = build_chat_turns(&extracted.turns, &extracted.markdown);
                            if turns.is_empty() {
                                continue;
                            }
                            let title = extracted
                                .title
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .unwrap_or("(untitled)")
                                .to_string();

                            let existing = existing_sessions.iter().find(|s| {
                                s.provider == provider
                                    && s.profile_name == *profile_name
                                    && s.provider_conversation_id.as_deref()
                                        == Some(extracted.id.as_str())
                            });
                            let times = resolve_session_times(extracted, existing, backfill_time);

                            let mut extra_metadata = BTreeMap::new();
                            extra_metadata.insert("session_kind".to_string(), "chat".to_string());
                            extra_metadata.insert("profile_name".to_string(), profile_name.clone());
                            extra_metadata.insert(
                                TIMESTAMP_SOURCE_KEY.to_string(),
                                times.source.as_str().to_string(),
                            );
                            if let Some(ref email) = effective_email {
                                extra_metadata.insert("account_email".to_string(), email.clone());
                            }

                            let session_id =
                                format!("{}:{}:{}", provider, profile_name, extracted.id);
                            // A page-scraped conversation (no source capture:
                            // its provider endpoint failed, e.g. while
                            // rate-limited) never replaces one read through the
                            // endpoint, which carries citations and the raw
                            // payload. A failed check fails closed: nothing is
                            // stored over the row, and the sweep ends as
                            // `error`, as a failed store write does.
                            if extracted.source.is_none() {
                                match store.has_session_source(&session_id).await {
                                    Ok(false) => {}
                                    Ok(true) => {
                                        sweep.kept_captured += 1;
                                        continue;
                                    }
                                    Err(err) => {
                                        sweep.synced += synced_in_batch;
                                        sweep.failure = Some(SweepFailure {
                                            outcome: SweepOutcome::Error,
                                            message: format!(
                                                "Failed to check whether session {session_id} has a source capture, so its page-scraped copy was not stored: {err:#}"
                                            ),
                                            code: None,
                                        });
                                        break 'chunks;
                                    }
                                }
                            }
                            let req = UpsertChatSessionRequest {
                                session_id,
                                provider: provider.clone(),
                                profile_name: profile_name.clone(),
                                provider_conversation_id: Some(extracted.id.clone()),
                                origin: ChatOrigin::Human {
                                    surface: ChatSurface::Backfill,
                                },
                                cipher: ChatAeadCipher::Aes256Gcm,
                                source: extracted.source.clone(),
                                created_at: times.created_at,
                                updated_at: times.updated_at,
                                payload: ChatConversationPayload {
                                    title,
                                    provider_url: extracted.url.clone(),
                                    model: extracted.model.clone().filter(|m| !m.trim().is_empty()),
                                    turns,
                                    extra_metadata,
                                },
                            };

                            let scraped = req.source.is_none();
                            if let Err(err) = store.upsert_session(&req).await {
                                // A store failure ends the sweep as `error`; the
                                // report is still printed.
                                sweep.synced += synced_in_batch;
                                sweep.failure = Some(SweepFailure {
                                    outcome: SweepOutcome::Error,
                                    message: format!(
                                        "Failed to upsert session {}:{}:{}: {err:#}",
                                        provider, profile_name, extracted.id
                                    ),
                                    code: None,
                                });
                                break 'chunks;
                            }
                            synced_in_batch += 1;
                            if scraped {
                                sweep.scraped += 1;
                            }
                        }

                        // Update durable backfill cursor in `chat_backfill_cursors`.
                        let provider_summaries: Vec<ProviderThreadSummary> = resp
                            .discovered_threads
                            .iter()
                            .map(|t| ProviderThreadSummary {
                                id: t.id.clone(),
                                title: t.title.clone().unwrap_or_default(),
                                url: t.url.clone().unwrap_or_default(),
                                updated_at_hint: t.updated_at.clone(),
                            })
                            .collect();
                        let prev_cursor =
                            store.get_backfill_cursor(&provider, profile_name).await.ok().flatten();
                        let plan = BackfillSyncPlanner::plan_sweep(
                            &provider_summaries,
                            prev_cursor.as_ref(),
                            args.limit as usize,
                        );
                        let _ = store
                            .record_backfill_sweep_success(
                                &provider,
                                profile_name,
                                &plan,
                                synced_in_batch as u64,
                                300,
                                Utc::now(),
                            )
                            .await;

                        sweep.synced += synced_in_batch;
                        sweep.extracted += resp.threads.len();
                        // Later chunks skip what this one returned, whether or
                        // not it yielded turns, and what it failed to read, so
                        // no conversation is read twice in one sweep.
                        for thread in &resp.threads {
                            sweep.failures.remove(&thread.id);
                        }
                        for failure in &resp.failures {
                            if !resp.threads.iter().any(|t| t.id == failure.id) {
                                sweep.failures.insert(failure.id.clone(), failure.clone());
                            }
                        }
                        skip.extend(resp.threads.iter().map(|t| t.id.clone()));
                        skip.extend(resp.failures.iter().map(|f| f.id.clone()));
                        sweep.saw_429 |= resp.failures.iter().any(|f| f.status == 429)
                            || resp.throttle_stop.is_some_and(|s| s.status == 429);
                        if let Some(source) = &resp.listing_source {
                            if sweep.listing_source.as_deref() != Some("page") {
                                sweep.listing_source = Some(source.clone());
                            }
                        }
                        sweep.deferred = resp.deferred.clone();

                        if !args.json {
                            eprintln!(
                                "[chat-history]   -> chunk ok: discovered={} synced={} (sweep total {})",
                                discovered_count, synced_in_batch, sweep.synced
                            );
                        }
                        // A throttle stop ends the sweep: no further chunk is
                        // requested, and the next run continues after the window.
                        if let Some(stop) = resp.throttle_stop {
                            sweep.throttle_stop = Some((stop, Utc::now()));
                            break;
                        }
                        // A chunk that returns nothing new means every remaining
                        // conversation is stored, skipped or failing to fetch.
                        if resp.threads.is_empty() {
                            break;
                        }
                    }
                    Err(err) => {
                        let failure = SweepFailure::from_error(&err);
                        let _ = store
                            .record_backfill_failure(
                                &provider,
                                profile_name,
                                &failure.message,
                                Utc::now(),
                            )
                            .await;

                        if !args.json {
                            eprintln!(
                                "[chat-history]   -> {}: {}",
                                failure.outcome.as_str(),
                                err.to_string().lines().next().unwrap_or("failed")
                            );
                        }
                        // Chunks already stored stay stored. The sweep is
                        // reported (and a single-sweep run fails) after the
                        // report is printed, never before.
                        sweep.failure = Some(failure);
                        break;
                    }
                }
            }

            // Update durable backfill cursor accounting and the sweep report.
            total_synced += sweep.synced;
            total_discovered += sweep.discovered;
            let deferred_count = sweep.deferred.len();
            let (outcome, failed_count, throttled_count) = final_sweep_outcome(
                sweep.failure.as_ref().map(|f| f.outcome),
                sweep.failures.values(),
                OutcomeSignals {
                    throttle_stopped: sweep.throttle_stop.is_some(),
                    scraped: sweep.scraped,
                    page_listing: sweep.listing_source.as_deref() == Some("page"),
                    deferred: deferred_count,
                },
            );
            let retry_not_before =
                sweep.throttle_stop.as_ref().map(|(stop, at)| retry_not_before(stop, *at));
            let skipped_count = sweep
                .discovered
                .saturating_sub(sweep.extracted)
                .saturating_sub(failed_count)
                .saturating_sub(deferred_count);
            if !args.json && sweep.failure.is_none() {
                eprintln!(
                    "[chat-history]   -> {}: discovered={} newly_synced={} skipped_existing={} failed={} deferred={} scraped={}{}{}",
                    outcome.as_str(),
                    sweep.discovered,
                    sweep.synced,
                    skipped_count,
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
            // The sweep ran, so its state replaces the previous one: a throttle
            // stop opens a window, `ok` and `partial` close it, and a sweep that
            // failed for another reason leaves the window as it was. When the
            // previous state could not be read (`--ignore-throttle` only),
            // that window is unknown, so such a sweep records nothing rather
            // than erase it; the other outcomes do not depend on it.
            let throttled_until = match outcome {
                SweepOutcome::Error | SweepOutcome::NotAuthenticated => {
                    previous_state.as_ref().map(|state| state.throttled_until.clone())
                }
                _ => Some(retry_not_before.map(rfc3339_secs)),
            };
            let mut unrecorded_state: Option<String> = None;
            if let Some(throttled_until) = throttled_until {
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
                    store.record_backfill_sweep_outcome(&provider, profile_name, &sweep_state).await
                {
                    unrecorded_state = Some(format!("{err:#}"));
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
            let (mut error, error_code) = match sweep.failure {
                Some(failure) => (Some(failure.message), failure.code),
                None => (None, None),
            };
            // The sweep is still reported as it ended (its counts, the
            // `retryNotBefore` the host gave, a signed-out profile's
            // staleness); only its outcome becomes `error`, with a reason
            // that keeps the outcome it would have had visible.
            let outcome = match unrecorded_state {
                Some(cause) => {
                    let reason = unrecorded_state_error(outcome, error.as_deref(), &cause);
                    if !args.json {
                        eprintln!("[chat-history]   -> error: {reason}");
                    }
                    error = Some(reason);
                    SweepOutcome::Error
                }
                None => outcome,
            };
            reports.push(ProfileSweepReport {
                provider,
                profile_name: profile_name.clone(),
                account_email: sweep.account_email,
                outcome,
                status: outcome,
                discovered_count: sweep.discovered,
                synced_count: sweep.synced,
                skipped_existing_count: skipped_count,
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
            });
        }
    }

    // Refresh the warm encrypted BM25 FTS snapshot if any sessions were synced.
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

    let store = EncryptedChatHistoryStore::open_default_daemon(history_key_source())
        .await
        .context("Failed to open encrypted chat history store")?;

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

    let store = EncryptedChatHistoryStore::open_default_daemon(history_key_source())
        .await
        .context("Failed to open encrypted chat history store")?;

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
    let store = EncryptedChatHistoryStore::open_default_daemon(history_key_source())
        .await
        .context("Failed to open encrypted chat history store")?;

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

#[allow(clippy::disallowed_methods)]
async fn execute_status(args: ChatHistoryStatusArgs) -> Result<()> {
    let store = EncryptedChatHistoryStore::open_default_daemon(history_key_source())
        .await
        .context("Failed to open encrypted chat history store")?;

    let all_sessions = store
        .list_sessions(SessionKindFilter::All, ChatOriginFilter::All, None, 10_000)
        .await?;
    let cursors = store.list_backfill_cursors().await?;
    let fts_snapshot = store.load_fts_snapshot("latest").await.ok().flatten();
    let storage = store.storage_totals().await?;

    let mut total_uncompressed = 0usize;
    let mut total_compressed = 0usize;
    let mut by_provider: BTreeMap<String, usize> = BTreeMap::new();
    let mut by_account: BTreeMap<String, usize> = BTreeMap::new();
    let mut by_profile: BTreeMap<String, usize> = BTreeMap::new();

    for s in &all_sessions {
        total_uncompressed += s.uncompressed_bytes;
        total_compressed += s.compressed_bytes;
        *by_provider.entry(s.provider.clone()).or_insert(0) += 1;
        *by_profile.entry(s.profile_name.clone()).or_insert(0) += 1;
        let acct_key = s
            .account_email()
            .map(String::from)
            .unwrap_or_else(|| format!("profile:{}", s.profile_name));
        *by_account.entry(acct_key).or_insert(0) += 1;
    }

    if args.json {
        let out = serde_json::json!({
            "totalSessions": all_sessions.len(),
            "totalUncompressedBytes": total_uncompressed,
            "totalCompressedEncryptedBytes": total_compressed,
            "byProvider": by_provider,
            "byProfile": by_profile,
            "byAccount": by_account,
            "ftsSnapshotDocuments": fts_snapshot.as_ref().map(|f| f.documents.len()).unwrap_or(0),
            "ftsSnapshotCoveredUpTo": fts_snapshot.as_ref().map(|f| f.covered_up_to_updated_at.clone()),
            "backfillCursors": cursors,
            "storageByProvider": storage,
        });
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }

    println!("Encrypted Chat History Status");
    println!("  Total sessions:             {}", all_sessions.len());
    println!("  Uncompressed payload bytes: {}", total_uncompressed);
    println!("  Compressed+AEAD bytes:      {}", total_compressed);
    println!(
        "  FTS snapshot documents:     {}",
        fts_snapshot.as_ref().map(|f| f.documents.len()).unwrap_or(0)
    );
    println!("\nBy Provider:");
    for (prov, count) in &by_provider {
        println!("  {prov:<12} {count}");
    }
    println!("\nStorage by provider (bytes, uncompressed / stored):");
    for t in &storage {
        println!(
            "  {:<12} payload {:>12} / {:>11}   raw source ({} of {}) {:>12} / {:>11}",
            t.provider,
            t.payload_uncompressed_bytes,
            t.payload_compressed_bytes,
            t.sessions_with_source,
            t.sessions,
            t.source_uncompressed_bytes,
            t.source_compressed_bytes,
        );
    }
    println!("\nBy Account / Profile:");
    for (acct, count) in &by_account {
        println!("  {acct:<42} {count}");
    }
    if !cursors.is_empty() {
        println!("\nBackfill Cursors:");
        for c in &cursors {
            println!(
                "  {:<8} {:<38} synced={:<4} complete={:<5} failures={} {}",
                c.provider,
                c.profile_name,
                c.total_synced_conversations,
                c.backfill_complete,
                c.consecutive_failures,
                c.last_error
                    .as_deref()
                    .map(|e| format!("err={}", e.lines().next().unwrap_or("")))
                    .unwrap_or_default()
            );
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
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
        assert!(
            report.text_line().ends_with(
                " - throttled, but the throttle window could not be recorded: invented cause"
            ),
            "{}",
            report.text_line()
        );
    }

    /// A stop's window is its `Retry-After`, or 900 s without one, and only a
    /// window still in the future keeps a sweep from starting.
    #[test]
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
        timestamp_source: Option<&str>,
    ) -> BackfillExtractedThread {
        BackfillExtractedThread {
            id: "conv-1".to_string(),
            title: Some("A conversation".to_string()),
            created_at: created_at.map(str::to_string),
            updated_at: updated_at.map(str::to_string),
            timestamp_source: timestamp_source.map(str::to_string),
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
        }
    }

    fn now() -> DateTime<Utc> {
        parse_chat_timestamp("2026-10-16T12:00:00Z").unwrap()
    }

    #[test]
    fn provider_conversation_times_are_used_and_canonicalized() {
        let t = thread(
            Some("2025-06-01T10:00:00.123456Z"),
            Some("2025-06-02T08:30:00+02:00"),
            &[],
            None,
        );
        let times = resolve_session_times(&t, None, now());
        assert_eq!(times.created_at, "2025-06-01T10:00:00.123Z");
        assert_eq!(times.updated_at, "2025-06-02T06:30:00.000Z");
        assert_eq!(times.source, TimestampSource::Provider);
    }

    #[test]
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
            None,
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
            None,
        );
        let times = resolve_session_times(&t, None, now());
        assert_eq!(times.created_at, "2025-03-01T00:00:00.000Z");
        assert_eq!(times.updated_at, "2025-03-05T00:00:00.000Z");
    }

    #[test]
    fn only_one_provider_time_fills_both_fields() {
        let t = thread(None, Some("2025-05-05T05:05:05Z"), &[], None);
        let times = resolve_session_times(&t, None, now());
        assert_eq!(times.created_at, "2025-05-05T05:05:05.000Z");
        assert_eq!(times.updated_at, "2025-05-05T05:05:05.000Z");

        let t = thread(Some("2025-05-05T05:05:05Z"), None, &[], None);
        let times = resolve_session_times(&t, None, now());
        assert_eq!(times.updated_at, "2025-05-05T05:05:05.000Z");
    }

    #[test]
    fn inverted_provider_times_are_clamped() {
        let t = thread(
            Some("2025-05-06T00:00:00Z"),
            Some("2025-05-05T00:00:00Z"),
            &[],
            None,
        );
        let times = resolve_session_times(&t, None, now());
        assert_eq!(times.created_at, "2025-05-05T00:00:00.000Z");
        assert_eq!(times.updated_at, "2025-05-05T00:00:00.000Z");
    }

    #[test]
    fn missing_times_keep_the_stored_row_and_new_rows_use_backfill_time() {
        let t = thread(None, None, &[None], None);
        let stored = existing("2024-01-01T00:00:00Z", "2024-02-01T00:00:00Z");
        let times = resolve_session_times(&t, Some(&stored), now());
        assert_eq!(times.created_at, "2024-01-01T00:00:00.000Z");
        assert_eq!(times.updated_at, "2024-02-01T00:00:00.000Z");
        assert_eq!(times.source, TimestampSource::Existing);

        let times = resolve_session_times(&t, None, now());
        assert_eq!(times.updated_at, "2026-10-16T12:00:00.000Z");
        assert_eq!(times.source, TimestampSource::BackfillTime);

        // Unparseable provider strings count as missing.
        let t = thread(Some("n/a"), Some(""), &[], None);
        let times = resolve_session_times(&t, Some(&stored), now());
        assert_eq!(times.source, TimestampSource::Existing);
    }

    #[test]
    fn approximate_sidebar_times_never_overwrite_a_stored_row() {
        let t = thread(
            None,
            Some("2026-10-16T11:59:00Z"),
            &[],
            Some("sidebar_rank"),
        );
        let stored = existing("2024-01-01T00:00:00Z", "2024-02-01T00:00:00Z");
        let times = resolve_session_times(&t, Some(&stored), now());
        assert_eq!(times.updated_at, "2024-02-01T00:00:00.000Z");
        assert_eq!(times.source, TimestampSource::Existing);

        let times = resolve_session_times(&t, None, now());
        assert_eq!(times.updated_at, "2026-10-16T11:59:00.000Z");
        assert_eq!(times.source, TimestampSource::SidebarRank);
    }

    #[test]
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

    /// Sweeps are requested in chunks of at most `BACKFILL_CHUNK_SIZE`, and
    /// stop exactly at the `--limit` cap.
    #[test]
    fn chunks_respect_the_sweep_limit() {
        assert_eq!(next_chunk_size(1000, 0), Some(BACKFILL_CHUNK_SIZE));
        assert_eq!(next_chunk_size(1000, 990), Some(10));
        assert_eq!(next_chunk_size(1000, 1000), None);
        assert_eq!(next_chunk_size(1000, 1200), None);
        assert_eq!(next_chunk_size(7, 0), Some(7));
        assert_eq!(next_chunk_size(0, 0), None);
    }

    /// `--browser-profile all` sweeps every valid directory and names every
    /// other one with its reason; plain files are not profiles at all.
    #[test]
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
    fn scan_profiles_dir_without_base_dir_is_empty() {
        let base = tempfile::tempdir().expect("tempdir");
        let resolved = scan_profiles_dir(&base.path().join("absent")).expect("scan");
        assert!(resolved.profiles.is_empty() && resolved.skipped.is_empty());
    }
}
