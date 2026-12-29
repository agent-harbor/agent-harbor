// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah chat-history sync`: send this device's chats to its hub's index (HSS6;
//! `specs/Hub-Synced-Session-Search.md` § "`ah chat-history sync`",
//! `specs/CLI/chat-history.md` § "ah chat-history sync").
//!
//! Not the backfill sweep (`crate::chat_history_sync`, HBR6), which reads the
//! chat services into this device's store; this command sends what that
//! store holds to the hub. The steps:
//!
//! 1. the hub and the credential, as `ah session import --upload` resolves
//!    them (`crate::chat_history_hub_credentials`): `--server`, else
//!    `[import] server`, else the default enrollment's server; with none, the
//!    command fails `no-hub` and sends nothing;
//! 2. the chats: those export selects and the browser-automation chats
//!    (`agent_ask` with a provider conversation id), narrowed by `--service`
//!    and `--browser-profile` as export narrows them
//!    (`HistoryBackend::hub_sync_candidates`), less those the hub has
//!    acknowledged as of their current local write (`chat_hub_acks`,
//!    [`ah_local_db::chat_history::needs_send`]) unless `--all`;
//! 3. the batches: the chats are sealed into `AHH1` bundles of at most
//!    [`BATCH_LIMIT_BYTES`] each (an entry larger than that goes alone),
//!    sealed to the vault and signed by it as export seals them, and each is
//!    one `POST /api/v1/chat-history/import`; a chat that cannot travel (its
//!    entry fails the bundle's checks, is over the entry limit, or does not
//!    decode) is skipped and reported, never acknowledged
//!    ([`local_skip_reason`]);
//! 4. after each batch returns, its acknowledgements are recorded from the
//!    hub's answer (an `account-conflict` skip is not one); a failed batch
//!    stops the run, the batches before it stay acknowledged, and the next run
//!    sends the rest. `--dry-run` posts with `dry_run=true` and records none.

#![allow(clippy::disallowed_methods)] // The command prints its report.

use std::collections::HashMap;
use std::future::Future;

use ah_local_db::chat_history::{
    BundleBuilder, BundleEntry, BundleError, BundleHeader, ChatHistoryError, ChatOrigin, HubAck,
    HubSyncCandidate, ImportAction, MAX_BUNDLE_FRAMING_BYTES, SkipReason, ack_decision,
    bundle_entry_from, needs_send, sealed_entry_len,
};
use ah_rest_client::RestClientError;
use ah_vault::Vault;
use chrono::Utc;
use clap::Args;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::chat_history_bundle_cmd::{
    Failure, open_vault, report_failure, selection_filter, vault_trust,
};
use crate::chat_history_hub_credentials::{
    ChatImportCredential, ChatImportTarget, ChatImportTargetError, enrollment_daemon_socket,
    resolve_chat_import_target,
};
use crate::credentials::vault_unlock;
use crate::session_import_upload::credentials::NoTokenIssued;

/// The most bytes one batch's bundle holds (32 MiB): the hub's route takes
/// a bundle of at most 80 MiB, and an entry is at most 64 MiB uncompressed,
/// the store's limit. An entry larger than this goes in a bundle alone.
pub const BATCH_LIMIT_BYTES: u64 = 32 * 1024 * 1024;

/// The internal test hook that lowers [`BATCH_LIMIT_BYTES`] (never raises
/// it), so a test splits a few small chats into several batches without
/// sealing 32 MiB of them.
pub const BATCH_LIMIT_TEST_HOOK: &str = "_AH_TEST_CHAT_SYNC_BATCH_BYTES";

/// Arguments for `ah chat-history sync`.
#[derive(Args, Clone, Debug)]
pub struct ChatHistorySyncArgs {
    /// The hub (default: `[import] server`, else the default enrollment's
    /// server).
    #[arg(long, value_name = "NAME")]
    pub server: Option<String>,

    /// Chat service to send (`chatgpt`, `claude`, `gemini`, `grok`, a
    /// comma-separated list, or `all`).
    #[arg(long, default_value = "all", value_name = "SERVICE")]
    pub service: String,

    /// Browser profile to send (profile name, account email, or `all`).
    #[arg(long, default_value = "all", value_name = "NAME")]
    pub browser_profile: String,

    /// Send every selected chat, acknowledged or not.
    #[arg(long)]
    pub all: bool,

    /// The hub verifies the batches and reports its decisions; nothing is
    /// written or acknowledged.
    #[arg(long)]
    pub dry_run: bool,

    /// Output a JSON report.
    #[arg(long)]
    pub json: bool,
}

/// The batch limit of this run: [`BATCH_LIMIT_BYTES`], or less when the
/// test hook asks for less.
fn batch_limit() -> u64 {
    batch_limit_from(std::env::var(BATCH_LIMIT_TEST_HOOK).ok().as_deref())
}

fn batch_limit_from(hook: Option<&str>) -> u64 {
    hook.and_then(|value| value.trim().parse::<u64>().ok())
        .map_or(BATCH_LIMIT_BYTES, |hooked| hooked.min(BATCH_LIMIT_BYTES))
}

/// The hub's base URL as `chat_hub_acks` keys it: the scheme, the host in
/// lower case and the port, the scheme's default port dropped, with no path
/// and no trailing slash (`https://Hub.Example:443/` is
/// `https://hub.example`). The route is addressed from the origin
/// (`/api/v1/chat-history/import`), so two spellings of one origin are one
/// hub.
///
/// # Errors
///
/// A URL that does not parse, is not `http` or `https`, or has no host.
pub fn normalize_hub_url(raw: &str) -> Result<String, String> {
    let url = url::Url::parse(raw.trim()).map_err(|e| format!("the hub URL {raw:?}: {e}"))?;
    let scheme = url.scheme().to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err(format!("the hub URL {raw:?} is not http or https"));
    }
    let host = url
        .host_str()
        .filter(|host| !host.is_empty())
        .ok_or_else(|| format!("the hub URL {raw:?} has no host"))?
        .to_ascii_lowercase();
    // `Url::port` is `None` for the scheme's default port.
    Ok(match url.port() {
        Some(port) => format!("{scheme}://{host}:{port}"),
        None => format!("{scheme}://{host}"),
    })
}

/// The `chat_hub_acks` key of the resolved hub URL `url`
/// ([`normalize_hub_url`]); a URL that does not parse as an `http` or
/// `https` origin fails `invalid-argument`, before anything is sent.
fn hub_ack_key(url: &str) -> Result<String, Failure> {
    normalize_hub_url(url).map_err(|e| Failure::new("invalid-argument", e))
}

/// Splits the chats to send, in order, into batches: an entry joins the
/// current batch while the batch's frames stay within the limit less
/// [`MAX_BUNDLE_FRAMING_BYTES`], so its bundle is at most the limit; an
/// entry larger than that goes in a batch alone.
#[derive(Debug)]
struct BatchSplitter {
    budget: u64,
    used: u64,
    entries: usize,
}

impl BatchSplitter {
    fn new(limit: u64) -> Self {
        Self {
            budget: limit.saturating_sub(MAX_BUNDLE_FRAMING_BYTES),
            used: 0,
            entries: 0,
        }
    }

    /// Place the next entry, whose frame is `size` bytes
    /// ([`sealed_entry_len`]). Returns whether it starts a new batch, which
    /// means the current one (if it has entries) is complete without it.
    fn place(&mut self, size: u64) -> bool {
        if self.entries > 0 && self.used.saturating_add(size) <= self.budget {
            self.used += size;
            self.entries += 1;
            return false;
        }
        let closes = self.entries > 0;
        self.used = size;
        self.entries = 1;
        closes
    }
}

/// The batches of entries of `sizes` under `limit`, as index lists (the
/// splitter's plan, for its tests).
#[cfg(test)]
fn plan_batches(sizes: &[u64], limit: u64) -> Vec<Vec<usize>> {
    let mut splitter = BatchSplitter::new(limit);
    let mut batches: Vec<Vec<usize>> = Vec::new();
    for (index, size) in sizes.iter().enumerate() {
        if splitter.place(*size) || batches.is_empty() {
            batches.push(Vec::new());
        }
        batches.last_mut().expect("a batch").push(index);
    }
    batches
}

/// The route's `200` body, the parts the sync reads
/// (`specs/Hub-Synced-Session-Search.md` § "The ingestion route",
/// "Response `200`").
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HubImportReport {
    dry_run: bool,
    sessions: Vec<HubDecision>,
}

/// The hub's decision for one chat.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HubDecision {
    session_id: String,
    action: String,
    reason: Option<String>,
}

impl HubDecision {
    /// The decision as an import action, or `None` for one outside the
    /// route's contract.
    fn action(&self) -> Option<ImportAction> {
        Some(match (self.action.as_str(), self.reason.as_deref()) {
            ("inserted", _) => ImportAction::Inserted,
            ("updated", _) => ImportAction::Updated,
            ("skipped", Some("unchanged")) => ImportAction::Skipped(SkipReason::Unchanged),
            ("skipped", Some("older")) => ImportAction::Skipped(SkipReason::Older),
            ("skipped", Some("kept-captured")) => ImportAction::Skipped(SkipReason::KeptCaptured),
            ("skipped", Some("account-conflict")) => {
                ImportAction::Skipped(SkipReason::AccountConflict)
            }
            _ => return None,
        })
    }
}

/// The error codes the route answers in its own body
/// (`{"error": {"code", "message"}}`), which the command reports as they
/// are: the import's and the route's (`specs/Hub-Synced-Session-Search.md`
/// § "The ingestion route", "Errors").
const ROUTE_CODES: [&str; 18] = [
    "not-a-bundle",
    "unsupported-version",
    "truncated",
    "malformed",
    "bad-entry",
    "wrong-recipient",
    "unknown-source",
    "bad-signature",
    "key-unwrap-failed",
    "too-large",
    "unsupported-media-type",
    "write-failed",
    "store-error",
    "not-served",
    "vault-locked",
    "no-vault",
    "history-key-missing",
    "index-opening",
];

/// The failure a refused batch is reported as (`specs/CLI/chat-history.md`
/// § "ah chat-history sync", ERRORS): the route's own code when its body
/// carries one; else `unauthorized` for a credential the authentication or
/// tenant layer refused (`401`, `403`), `not-served` for a multi-tenant
/// server (`501`), `rate-limited` for the request limit (`429`, with the
/// hub's `Retry-After` as given, `retryAfter` in the JSON error), and
/// `request-failed` for anything outside the route's contract.
fn refused_batch(status: u16, retry_after: Option<&str>, body: &str) -> Failure {
    let parsed: Option<Value> = serde_json::from_str(body).ok();
    let route_error =
        parsed.as_ref().and_then(|value| value.get("error")).filter(|e| e.is_object());
    if let Some(error) = route_error {
        let known = error
            .get("code")
            .and_then(Value::as_str)
            .and_then(|code| ROUTE_CODES.iter().copied().find(|known| *known == code));
        if let Some(code) = known {
            let message = error.get("message").and_then(Value::as_str).unwrap_or(code);
            let mut extra = serde_json::Map::new();
            for key in ["sessionId", "writtenBeforeFailure"] {
                if let Some(value) = error.get(key) {
                    extra.insert(key.to_string(), value.clone());
                }
            }
            return Failure {
                code,
                message: format!("the hub refused the batch ({status}): {message}"),
                extra: (!extra.is_empty()).then_some(Value::Object(extra)),
            };
        }
    }
    let excerpt: String = body.chars().take(300).collect();
    match status {
        401 | 403 => Failure::new(
            "unauthorized",
            format!("the hub refused the credential ({status}): {excerpt}"),
        ),
        501 => Failure::new(
            "not-served",
            "the hub is a multi-tenant server, which does not serve the chat-history import (501)",
        ),
        // The run ends here; the next sync sends the rest. `Retry-After` is
        // reported as the hub gave it (delay-seconds or an HTTP-date), in
        // the text and as `retryAfter` in the JSON error.
        429 => Failure {
            code: "rate-limited",
            message: match retry_after {
                Some(value) => format!(
                    "the hub's request limit refused the batch (429); Retry-After: {value}; \
                     run the sync again after that to send the rest: {excerpt}"
                ),
                None => format!(
                    "the hub's request limit refused the batch (429, without Retry-After); run \
                     the sync again later to send the rest: {excerpt}"
                ),
            },
            extra: retry_after.map(|value| json!({ "retryAfter": value })),
        },
        _ => Failure::new(
            "request-failed",
            format!("the hub answered {status} outside the route's contract: {excerpt}"),
        ),
    }
}

/// One chat of a batch: its entry and the write time it is acknowledged as
/// of.
struct BatchChat {
    entry: BundleEntry,
    write_at: Option<String>,
}

/// What the run did, for its report.
#[derive(Debug, Default)]
struct SyncReport {
    hub: String,
    dry_run: bool,
    batches: usize,
    sent: usize,
    already_acknowledged: usize,
    inserted: usize,
    updated: usize,
    unchanged: usize,
    older: usize,
    kept_captured: usize,
    account_conflict: usize,
    /// Each chat sent: its session id and the hub's decision.
    sessions: Vec<(String, ImportAction)>,
    /// Each chat skipped on this device, never sent and never acknowledged:
    /// its session id and why ([`local_skip_reason`]).
    skipped_locally: Vec<(String, String)>,
}

impl SyncReport {
    fn record(&mut self, session_id: String, action: ImportAction) {
        match action {
            ImportAction::Inserted => self.inserted += 1,
            ImportAction::Updated => self.updated += 1,
            ImportAction::Skipped(SkipReason::Unchanged) => self.unchanged += 1,
            ImportAction::Skipped(SkipReason::Older) => self.older += 1,
            ImportAction::Skipped(SkipReason::KeptCaptured) => self.kept_captured += 1,
            ImportAction::Skipped(SkipReason::AccountConflict) => self.account_conflict += 1,
        }
        self.sessions.push((session_id, action));
    }

    fn skipped(&self) -> usize {
        self.unchanged + self.older + self.kept_captured + self.account_conflict
    }

    /// The JSON report (`specs/CLI/chat-history.md` § "ah chat-history
    /// sync", OUTPUT).
    fn to_json(&self) -> Value {
        let sessions: Vec<Value> = self
            .sessions
            .iter()
            .map(|(session_id, action)| match action {
                ImportAction::Inserted => json!({ "sessionId": session_id, "action": "inserted" }),
                ImportAction::Updated => json!({ "sessionId": session_id, "action": "updated" }),
                ImportAction::Skipped(reason) => json!({
                    "sessionId": session_id,
                    "action": "skipped",
                    "reason": reason.as_str(),
                }),
            })
            .collect();
        json!({
            "hub": self.hub,
            "dryRun": self.dry_run,
            "batches": self.batches,
            "sent": self.sent,
            "alreadyAcknowledged": self.already_acknowledged,
            "inserted": self.inserted,
            "updated": self.updated,
            "skipped": {
                "total": self.skipped(),
                "unchanged": self.unchanged,
                "older": self.older,
                "keptCaptured": self.kept_captured,
                "accountConflict": self.account_conflict,
            },
            "sessions": sessions,
            "skippedLocally": {
                "total": self.skipped_locally.len(),
                "sessions": self
                    .skipped_locally
                    .iter()
                    .map(|(session_id, reason)| json!({
                        "sessionId": session_id,
                        "reason": reason,
                    }))
                    .collect::<Vec<Value>>(),
            },
        })
    }

    /// The text report: the summary line, then one line per chat skipped
    /// locally.
    fn to_text(&self) -> String {
        let mut text = format!(
            "{} to hub {}: sent={} in {} {}, inserted={} updated={} skipped={} (unchanged={} \
             older={} kept-captured={} account-conflict={}), skipped locally={}; {} already \
             acknowledged.",
            if self.dry_run { "Would sync" } else { "Synced" },
            self.hub,
            self.sent,
            self.batches,
            if self.batches == 1 {
                "batch"
            } else {
                "batches"
            },
            self.inserted,
            self.updated,
            self.skipped(),
            self.unchanged,
            self.older,
            self.kept_captured,
            self.account_conflict,
            self.skipped_locally.len(),
            self.already_acknowledged,
        );
        for (session_id, reason) in &self.skipped_locally {
            text.push_str(&format!("\nSkipped locally {session_id}: {reason}"));
        }
        text
    }
}

/// Run `ah chat-history sync`.
pub async fn execute_sync(
    args: ChatHistorySyncArgs,
    config: &crate::config::ConfigResult,
) -> anyhow::Result<()> {
    let json_output = args.json;
    match sync(&args, config).await {
        Ok(report) => {
            if json_output {
                println!("{}", report.to_json());
            } else {
                println!("{}", report.to_text());
            }
            Ok(())
        }
        Err(failure) => Err(report_failure(failure, json_output)),
    }
}

/// The failure of a hub that cannot be resolved: `no-hub` when none is
/// named or configured; `invalid-argument` when the hub's URL does not
/// parse; `request-failed` when the enrollment daemon issued no token
/// ([`NoTokenIssued`]); `unauthorized` when the named hub has no credential
/// this device can present.
fn unresolved_hub(err: ChatImportTargetError) -> Failure {
    let cause = match &err {
        ChatImportTargetError::NoHub(_) => return Failure::new("no-hub", err.to_string()),
        ChatImportTargetError::Credential(cause) => cause,
    };
    let unparsable_url = cause.chain().any(|e| {
        matches!(
            e.downcast_ref::<RestClientError>(),
            Some(RestClientError::Url(_))
        ) || e.is::<url::ParseError>()
    });
    if unparsable_url {
        Failure::new(
            "invalid-argument",
            format!("the hub's URL does not parse: {err}"),
        )
    } else if cause.chain().any(|e| e.is::<NoTokenIssued>()) {
        Failure::new("request-failed", format!("no token for the hub: {err}"))
    } else {
        Failure::new("unauthorized", format!("no credential for the hub: {err}"))
    }
}

/// The failure of a batch that got no answer from the hub. A credential that
/// could not be renewed is not an unreachable hub: a configured login whose
/// refresh was refused is `unauthorized` (sign in again), and an enrollment
/// whose daemon issued no new token is `request-failed`, as
/// [`unresolved_hub`] reports the first token.
fn send_failure(credential: &ChatImportCredential, err: &RestClientError) -> Failure {
    match (err, credential) {
        (RestClientError::Auth(_), ChatImportCredential::Configured) => Failure::new(
            "unauthorized",
            format!("the credential for the hub could not be renewed: {err}"),
        ),
        (RestClientError::Auth(_), ChatImportCredential::Enrollment(name)) => Failure::new(
            "request-failed",
            format!("no new token for the hub from the enrollment {name}: {err}"),
        ),
        _ => Failure::new(
            "request-failed",
            format!("the hub could not be reached: {err}"),
        ),
    }
}

/// The name the report gives the hub: the server named (`--server` or
/// `[import] server`), else the default enrollment's name, else its URL.
fn hub_label(server: Option<&str>, target: &ChatImportTarget) -> String {
    match (server, &target.credential) {
        (Some(server), _) => server.to_string(),
        (None, ChatImportCredential::Enrollment(name)) => name.clone(),
        (None, ChatImportCredential::Configured) => target.url.clone(),
    }
}

async fn sync(
    args: &ChatHistorySyncArgs,
    config: &crate::config::ConfigResult,
) -> Result<SyncReport, Failure> {
    // Cheap checks first, so a bad argument never reaches the hub or asks
    // for the passphrase.
    let filter = selection_filter(&args.service, &args.browser_profile, None)?;
    let import = ah_config_types::import::ImportConfig::from_resolved(&config.resolved_json)
        .map_err(|e| Failure::new("invalid-argument", e))?;
    let server = args.server.clone().or(import.server);

    // 1. The hub. A socket path that cannot be resolved is one no daemon
    //    answers on: with no hub named, that is `no-hub`.
    let socket = enrollment_daemon_socket(&config.resolved_json).unwrap_or_default();
    let access = crate::server_access::ServerAccessContext::from_config_result(config);
    let target = resolve_chat_import_target(server.as_deref(), &access, &socket)
        .await
        .map_err(unresolved_hub)?;
    let hub_url = hub_ack_key(&target.url)?;
    let mut report = SyncReport {
        hub: hub_label(server.as_deref(), &target),
        dry_run: args.dry_run,
        ..SyncReport::default()
    };

    // 2. The chats, less those the hub has acknowledged since their last
    //    write.
    let backend = crate::chat_history_cmd::open_history_backend_raw().await.map_err(|e| {
        Failure::new(
            "store-error",
            format!("open the encrypted chat history store: {e}"),
        )
    })?;
    let store = backend.sessions();
    crate::chat_history_cmd::report_open_maintenance(store);
    let candidates = backend.hub_sync_candidates(&filter).await?;
    let acks = store
        .sync_state()
        .and_then(|state| state.hub_acks())
        .map_err(|e| Failure::new("store-error", format!("the hub acknowledgements: {e}")))?;
    let acked = acks
        .acked_write_times(&hub_url)
        .await
        .map_err(|e| Failure::new("store-error", format!("read the hub acknowledgements: {e}")))?;
    let to_send: Vec<_> = candidates
        .into_iter()
        .filter(|candidate| {
            let send = needs_send(
                candidate.last_synced_at.as_deref(),
                acked.get(&candidate.session_id).map(String::as_str),
                args.all,
            );
            if !send {
                report.already_acknowledged += 1;
            }
            send
        })
        .collect();
    if to_send.is_empty() {
        return Ok(report);
    }

    // 3. The vault: every batch is sealed to its identity X25519 key and
    //    signed with its identity Ed25519 key, as export seals a bundle.
    let mut vault = open_vault(config)?;
    let trust = vault_trust(&vault)?;
    let source_device = vault.read_this_device().map(|d| d.id).unwrap_or_default();
    vault_unlock::unlock_vault(&mut vault, None)
        .map_err(|e| Failure::new("vault-locked", format!("unlock the vault: {e:#}")))?;
    // The limiter's device (`X-AH-Device-Id`), as `ah session import
    // --upload` sends it; a dry run writes no device identity.
    let device_id = if args.dry_run {
        None
    } else {
        crate::servers_proxy::this_device_id(config)
            .map_err(|error| tracing::warn!("no device id for the chat sync: {error:#}"))
            .ok()
    };
    let mut sender = BatchSender {
        target: &target,
        hub_url: &hub_url,
        vault: &mut vault,
        header: BundleHeader {
            source_device,
            recipient_device: String::new(),
            recipient_x25519_public: trust.x25519_public,
            signer_ed25519_public: trust.ed25519_public,
            created_at_ms: 0,
            session_count: 0,
        },
        device_id: device_id.as_deref(),
        dry_run: args.dry_run,
        acks: &acks,
    };

    // 4. The batches, each sent as soon as it is complete.
    send_chats(
        to_send,
        batch_limit(),
        move |session_id: String| async move { bundle_entry_from(store, &session_id).await },
        &mut sender,
        &mut report,
    )
    .await?;
    Ok(report)
}

/// Why one chat cannot travel in a bundle, when `err` is that chat's own:
/// its entry fails the bundle's entry checks (`bad-entry`), or its stored
/// row does not decode or is over the entry limit (64 MiB uncompressed).
/// `None` for an error of the store or of the run (the store cannot be
/// read, the history key is missing), which stops the run.
fn local_skip_reason(err: &BundleError) -> Option<String> {
    match err {
        BundleError::BadEntry { reason, .. } => {
            Some(format!("it fails the bundle's entry checks: {reason}"))
        }
        // A decryption failure is not skipped: every chat is sealed under the
        // one history key, so a wrong or rotated key would fail them all, and
        // skipping each would end a run that sent nothing with exit 0. It
        // fails the run `store-error`, as a missing history key does.
        BundleError::Store(
            source @ (ChatHistoryError::Compression(_)
            | ChatHistoryError::InvalidFraming(_)
            | ChatHistoryError::Serde(_)),
        ) => Some(format!(
            "it does not decode, or is over the entry limit: {source}"
        )),
        _ => None,
    }
}

/// Where the run's complete batches go: the hub ([`BatchSender`]), or a
/// unit test's recorder.
trait BatchSink {
    /// Send one complete batch and record what the hub acknowledged; a
    /// failure stops the run.
    async fn send(&mut self, batch: Vec<BatchChat>, report: &mut SyncReport)
    -> Result<(), Failure>;
}

/// Load each chat of `to_send` in order (`load`: [`bundle_entry_from`] in the
/// command), split them into batches under `limit` ([`BatchSplitter`]), and
/// hand `sink` each batch as soon as it is complete.
///
/// A chat deleted since it was listed is passed over. A chat that cannot
/// travel ([`local_skip_reason`]) is recorded in `report` and left out of
/// every batch, so it is never sent and never acknowledged: it is reported
/// again on every run, and the chats after it are still sent. Any other
/// error, and a failed batch, stop the run; the batches before it stay
/// acknowledged.
async fn send_chats<L, F>(
    to_send: Vec<HubSyncCandidate>,
    limit: u64,
    mut load: L,
    sink: &mut impl BatchSink,
    report: &mut SyncReport,
) -> Result<(), Failure>
where
    L: FnMut(String) -> F,
    F: Future<Output = Result<Option<BundleEntry>, BundleError>>,
{
    let mut splitter = BatchSplitter::new(limit);
    let mut batch: Vec<BatchChat> = Vec::new();
    for candidate in to_send {
        let mut entry = match load(candidate.session_id.clone()).await {
            Ok(Some(entry)) => entry,
            // A chat deleted since it was listed has nothing left to send.
            Ok(None) => continue,
            Err(err) => {
                if let Err(failure) = skip_locally(&candidate.session_id, err, report) {
                    return stop_after(batch, failure, sink, report).await;
                }
                continue;
            }
        };
        // A browser-automation chat travels without the path of its
        // recording, which means nothing on another device
        // (`specs/Hub-Synced-Session-Search.md`, "Bundle entries of origin
        // `agent_ask`").
        if let ChatOrigin::AgentAsk { ahr_path, .. } = &mut entry.origin {
            *ahr_path = None;
        }
        let size = match sealed_entry_len(&entry) {
            Ok(size) => size,
            Err(err) => {
                if let Err(failure) = skip_locally(&candidate.session_id, err, report) {
                    return stop_after(batch, failure, sink, report).await;
                }
                continue;
            }
        };
        if splitter.place(size) && !batch.is_empty() {
            sink.send(std::mem::take(&mut batch), report).await?;
        }
        batch.push(BatchChat {
            entry,
            write_at: candidate.last_synced_at,
        });
    }
    if !batch.is_empty() {
        sink.send(batch, report).await?;
    }
    Ok(())
}

/// Stop the run with `failure`, after sending the chats already loaded into
/// `batch`: a failure that stops the run is not theirs, so they still reach the
/// hub and are acknowledged, as the batches before a failed batch are. A
/// failure of that last send is the one reported.
async fn stop_after(
    batch: Vec<BatchChat>,
    failure: Failure,
    sink: &mut impl BatchSink,
    report: &mut SyncReport,
) -> Result<(), Failure> {
    if !batch.is_empty() {
        sink.send(batch, report).await?;
    }
    Err(failure)
}

/// Record the chat `session_id` as skipped locally when `err` is its own
/// ([`local_skip_reason`]); otherwise `err` is the run's failure.
fn skip_locally(
    session_id: &str,
    err: BundleError,
    report: &mut SyncReport,
) -> Result<(), Failure> {
    match local_skip_reason(&err) {
        Some(reason) => {
            tracing::warn!(session_id, %reason, "chat sync: a chat is skipped locally");
            report.skipped_locally.push((session_id.to_string(), reason));
            Ok(())
        }
        None => Err(Failure::from(err)),
    }
}

/// Seals and sends the batches of one run, and records their
/// acknowledgements.
struct BatchSender<'a> {
    target: &'a ChatImportTarget,
    hub_url: &'a str,
    vault: &'a mut Vault,
    /// The header every batch's bundle is written with, but its creation
    /// time and entry count.
    header: BundleHeader,
    device_id: Option<&'a str>,
    dry_run: bool,
    acks: &'a ah_local_db::chat_history::HubAcks<'a>,
}

impl BatchSink for BatchSender<'_> {
    /// Seal `batch` into one bundle, post it, and record what the hub
    /// acknowledged. A refused or failed batch is the run's failure; the
    /// batches before it stay acknowledged.
    async fn send(
        &mut self,
        batch: Vec<BatchChat>,
        report: &mut SyncReport,
    ) -> Result<(), Failure> {
        let number = report.batches + 1;
        let dry_run = self.dry_run;
        let stopped = |failure: Failure| Failure {
            message: format!(
                "batch {number} failed, {} before it {}: {}",
                number - 1,
                if dry_run {
                    "verified (dry run, nothing acknowledged)"
                } else {
                    "acknowledged"
                },
                failure.message
            ),
            ..failure
        };

        let mut header = self.header.clone();
        header.created_at_ms = Utc::now().timestamp_millis();
        header.session_count = u32::try_from(batch.len())
            .map_err(|_| Failure::new("malformed", "more than 2^32 chats in one batch"))?;
        let mut builder = BundleBuilder::new(&header)?;
        for chat in &batch {
            builder.push(&chat.entry)?;
        }
        let vault = &mut *self.vault;
        let bundle = builder
            .finish(|digest| vault.sign_chat_history_bundle(digest).map_err(|e| e.to_string()))?;

        let response = self
            .target
            .client
            .import_chat_history_bundle(bundle, self.device_id, self.dry_run)
            .await
            .map_err(|e| stopped(send_failure(&self.target.credential, &e)))?;
        let status = response.status().as_u16();
        let retry_after = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        let body = response.text().await.map_err(|e| {
            stopped(Failure::new(
                "request-failed",
                format!("read the hub's answer: {e}"),
            ))
        })?;
        if status != 200 {
            return Err(stopped(refused_batch(
                status,
                retry_after.as_deref(),
                &body,
            )));
        }
        let decisions = decide_batch(&batch, &body, self.dry_run).map_err(|message| {
            stopped(Failure::new(
                "request-failed",
                format!("the hub answered outside the route's contract: {message}"),
            ))
        })?;

        // The acknowledgements, only from the hub's answer, after the batch
        // returned; never for a dry run or an account conflict.
        if !self.dry_run {
            let acks = acks_for(&decisions);
            self.acks.record(self.hub_url, &acks).await.map_err(|e| {
                stopped(Failure::new(
                    "store-error",
                    format!("record the hub's acknowledgements: {e}"),
                ))
            })?;
        }
        report.batches += 1;
        report.sent += batch.len();
        for (session_id, action, _) in decisions {
            report.record(session_id, action);
        }
        Ok(())
    }
}

/// The hub's decision for one chat of a batch: its session id, the
/// decision, and the write time the chat was sent with (`None`: the row has
/// none).
type BatchDecision = (String, ImportAction, Option<String>);

/// The acknowledgements of one batch's `decisions`: each chat the hub
/// decided, as of the write time it was sent with (`''` for none), with its
/// decision ([`ack_decision`]); never an `account-conflict` skip, which is
/// reported again on every run until it is resolved.
fn acks_for(decisions: &[BatchDecision]) -> Vec<HubAck> {
    decisions
        .iter()
        .filter_map(|(session_id, action, write_at)| {
            ack_decision(*action).map(|decision| HubAck {
                session_id: session_id.clone(),
                acked_write_at: write_at.clone().unwrap_or_default(),
                acked_decision: decision.to_string(),
            })
        })
        .collect()
}

/// The hub's decision for each chat of `batch`, from the route's `200`
/// `body`, in the order the hub reported them, each with the write time the
/// chat is acknowledged as of. The answer must decide every chat sent, and
/// only those, once each, and be a dry run exactly when one was asked for;
/// otherwise it is outside the route's contract and nothing of it is
/// acknowledged.
fn decide_batch(
    batch: &[BatchChat],
    body: &str,
    dry_run: bool,
) -> Result<Vec<BatchDecision>, String> {
    let report: HubImportReport =
        serde_json::from_str(body).map_err(|e| format!("not an import report: {e}"))?;
    if report.dry_run != dry_run {
        return Err(format!(
            "dryRun is {} for a request with dry_run={dry_run}",
            report.dry_run
        ));
    }
    let mut pending: HashMap<&str, &Option<String>> = batch
        .iter()
        .map(|chat| (chat.entry.session_id.as_str(), &chat.write_at))
        .collect();
    let mut decisions = Vec::with_capacity(report.sessions.len());
    for decision in &report.sessions {
        let action = decision.action().ok_or_else(|| {
            format!(
                "an unknown decision {:?} ({:?}) for {}",
                decision.action, decision.reason, decision.session_id
            )
        })?;
        let write_at = pending.remove(decision.session_id.as_str()).ok_or_else(|| {
            format!(
                "a decision for {}, which was not sent or was decided twice",
                decision.session_id
            )
        })?;
        decisions.push((decision.session_id.clone(), action, write_at.clone()));
    }
    if !pending.is_empty() {
        return Err(format!("{} chats sent were not decided", pending.len()));
    }
    Ok(decisions)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hub_url_normalization() {
        for (raw, normalized) in [
            ("https://hub.example.test", "https://hub.example.test"),
            ("https://hub.example.test/", "https://hub.example.test"),
            ("HTTPS://Hub.Example.TEST:443/", "https://hub.example.test"),
            ("http://hub.example.test:80", "http://hub.example.test"),
            (
                "https://hub.example.test:8443/",
                "https://hub.example.test:8443",
            ),
            ("http://127.0.0.1:3001", "http://127.0.0.1:3001"),
            ("http://[::1]:3001/", "http://[::1]:3001"),
            // The route is addressed from the origin: a path is not part of
            // the hub.
            (
                "https://hub.example.test/prefix/",
                "https://hub.example.test",
            ),
            ("  https://hub.example.test  ", "https://hub.example.test"),
        ] {
            assert_eq!(normalize_hub_url(raw).as_deref(), Ok(normalized), "{raw}");
        }
        for bad in [
            "",
            "hub.example.test",
            "ftp://hub.example.test",
            "file:///tmp/x",
        ] {
            assert!(normalize_hub_url(bad).is_err(), "{bad:?} is refused");
            // The run fails `invalid-argument` (_Decided 2026-12-21_), not `no-hub`: a hub is named, its URL is wrong.
            let failure = hub_ack_key(bad).expect_err("refused");
            assert_eq!(failure.code, "invalid-argument", "{bad:?}");
        }
        assert_eq!(
            hub_ack_key("HTTPS://Hub.Example.TEST:443/").expect("parses"),
            "https://hub.example.test"
        );
    }

    #[test]
    fn batch_limit_hook_only_lowers_the_limit() {
        assert_eq!(batch_limit_from(None), BATCH_LIMIT_BYTES);
        assert_eq!(batch_limit_from(Some("4096")), 4096);
        assert_eq!(batch_limit_from(Some(" 1 ")), 1);
        assert_eq!(batch_limit_from(Some("1099511627776")), BATCH_LIMIT_BYTES);
        assert_eq!(batch_limit_from(Some("not a number")), BATCH_LIMIT_BYTES);
    }

    /// The splitter fills a batch up to the limit less the framing, starts a
    /// new one for the entry that does not fit, and puts an entry larger
    /// than the limit alone.
    #[test]
    fn batch_splitter() {
        let limit = MAX_BUNDLE_FRAMING_BYTES + 100;
        // Under the limit: one batch.
        assert_eq!(plan_batches(&[10, 20, 30], limit), vec![vec![0, 1, 2]]);
        // Exactly at the limit: still one batch.
        assert_eq!(plan_batches(&[40, 60], limit), vec![vec![0, 1]]);
        // One byte over: the entry that does not fit starts the next batch.
        assert_eq!(plan_batches(&[40, 61], limit), vec![vec![0], vec![1]]);
        assert_eq!(
            plan_batches(&[50, 50, 50, 50, 1], limit),
            vec![vec![0, 1], vec![2, 3], vec![4]]
        );
        // An entry larger than the limit goes alone, wherever it is.
        assert_eq!(
            plan_batches(&[10, 500, 10, 10], limit),
            vec![vec![0], vec![1], vec![2, 3]]
        );
        assert_eq!(plan_batches(&[500], limit), vec![vec![0]]);
        assert_eq!(plan_batches(&[500, 500], limit), vec![vec![0], vec![1]]);
        // A limit below the framing puts every entry alone (the test hook).
        assert_eq!(plan_batches(&[1, 1, 1], 1), vec![vec![0], vec![1], vec![2]]);
        assert!(plan_batches(&[], limit).is_empty());
    }

    #[test]
    fn the_production_batch_limit_is_32_mib() {
        assert_eq!(BATCH_LIMIT_BYTES, 32 * 1024 * 1024);
    }

    fn report() -> SyncReport {
        let mut report = SyncReport {
            hub: "home-hub".to_string(),
            batches: 1,
            sent: 3,
            already_acknowledged: 1834,
            ..SyncReport::default()
        };
        report.record("s1".to_string(), ImportAction::Inserted);
        report.record("s2".to_string(), ImportAction::Updated);
        report.record(
            "s3".to_string(),
            ImportAction::Skipped(SkipReason::AccountConflict),
        );
        report
    }

    #[test]
    fn json_report_shape() {
        let json = report().to_json();
        assert_eq!(
            json,
            json!({
                "hub": "home-hub",
                "dryRun": false,
                "batches": 1,
                "sent": 3,
                "alreadyAcknowledged": 1834,
                "inserted": 1,
                "updated": 1,
                "skipped": {
                    "total": 1,
                    "unchanged": 0,
                    "older": 0,
                    "keptCaptured": 0,
                    "accountConflict": 1,
                },
                "sessions": [
                    {"sessionId": "s1", "action": "inserted"},
                    {"sessionId": "s2", "action": "updated"},
                    {"sessionId": "s3", "action": "skipped", "reason": "account-conflict"},
                ],
                "skippedLocally": {"total": 0, "sessions": []},
            })
        );
        let mut skipped = report();
        skipped.skipped_locally.push(("s4".to_string(), "a reason".to_string()));
        assert_eq!(
            skipped.to_json()["skippedLocally"],
            json!({"total": 1, "sessions": [{"sessionId": "s4", "reason": "a reason"}]})
        );
    }

    #[test]
    fn text_report() {
        assert_eq!(
            report().to_text(),
            "Synced to hub home-hub: sent=3 in 1 batch, inserted=1 updated=1 skipped=1 \
             (unchanged=0 older=0 kept-captured=0 account-conflict=1), skipped locally=0; 1834 \
             already acknowledged."
        );
        let mut skipped = report();
        skipped.skipped_locally.push((
            "s4".to_string(),
            "it fails the bundle's entry checks: accountKey is missing".to_string(),
        ));
        assert_eq!(
            skipped.to_text(),
            "Synced to hub home-hub: sent=3 in 1 batch, inserted=1 updated=1 skipped=1 \
             (unchanged=0 older=0 kept-captured=0 account-conflict=1), skipped locally=1; 1834 \
             already acknowledged.\nSkipped locally s4: it fails the bundle's entry checks: \
             accountKey is missing"
        );
        let mut dry = report();
        dry.dry_run = true;
        dry.batches = 2;
        assert!(dry.to_text().starts_with("Would sync to hub home-hub: sent=3 in 2 batches,"));
    }

    #[test]
    fn no_hub_is_reported_as_no_hub() {
        let failure = unresolved_hub(ChatImportTargetError::NoHub(anyhow::anyhow!(
            "no default enrollment"
        )));
        assert_eq!(failure.code, "no-hub");
        let failure = unresolved_hub(ChatImportTargetError::Credential(anyhow::anyhow!(
            "no credential"
        )));
        assert_eq!(failure.code, "unauthorized");
    }

    /// The enrollment daemon issuing no token is a failed request, not a
    /// refused credential: `unauthorized` stays for a hub with no credential
    /// and a hub's `401`/`403` (_Decided 2026-12-21_).
    /// The daemon's answer arrives as the token request's error, under
    /// whatever context a caller adds.
    #[test]
    fn no_token_from_the_enrollment_daemon_is_request_failed() {
        let no_token = || NoTokenIssued {
            what: "chat-history import",
            message: "the enrollment is not connected".to_string(),
        };
        let failure = unresolved_hub(ChatImportTargetError::Credential(anyhow::Error::new(
            no_token(),
        )));
        assert_eq!(failure.code, "request-failed", "{}", failure.message);
        assert!(
            failure.message.contains("issued no chat-history import token"),
            "{}",
            failure.message
        );
        let wrapped = anyhow::Error::new(no_token()).context("asking for the hub's credential");
        assert_eq!(
            unresolved_hub(ChatImportTargetError::Credential(wrapped)).code,
            "request-failed"
        );
    }

    /// A credential that could not be renewed is reported as itself, never as
    /// a hub that could not be reached.
    /// Falsifying mutation: drop the two `RestClientError::Auth` arms.
    #[test]
    fn a_failed_credential_renewal_is_not_an_unreachable_hub() {
        let refused = RestClientError::Auth("the login has expired".to_string());
        let failure = send_failure(&ChatImportCredential::Configured, &refused);
        assert_eq!(failure.code, "unauthorized", "{}", failure.message);
        assert!(!failure.message.contains("reached"), "{}", failure.message);

        let enrollment = ChatImportCredential::Enrollment("home".to_string());
        let failure = send_failure(&enrollment, &refused);
        assert_eq!(failure.code, "request-failed", "{}", failure.message);
        assert!(!failure.message.contains("reached"), "{}", failure.message);

        for credential in [ChatImportCredential::Configured, enrollment] {
            let failure = send_failure(&credential, &RestClientError::Timeout);
            assert_eq!(failure.code, "request-failed");
            assert!(failure.message.contains("could not be reached"));
        }
    }

    /// A hub URL that does not parse fails `invalid-argument` where the
    /// client is built, too (`RestClient::from_url`), not `unauthorized`
    /// (_Decided 2026-12-21_).
    #[test]
    fn an_unparsable_hub_url_is_invalid_argument() {
        let parse_error = url::Url::parse("not a url").expect_err("does not parse");
        let failure = unresolved_hub(ChatImportTargetError::Credential(
            anyhow::Error::new(RestClientError::Url(parse_error))
                .context("invalid REST base URL: not a url"),
        ));
        assert_eq!(failure.code, "invalid-argument", "{}", failure.message);
        let failure = unresolved_hub(ChatImportTargetError::Credential(
            anyhow::Error::new(parse_error).context("invalid server URL not a url"),
        ));
        assert_eq!(failure.code, "invalid-argument", "{}", failure.message);
    }

    #[test]
    fn refused_batches_keep_the_route_code() {
        let write_failed = refused_batch(
            500,
            None,
            r#"{"error":{"code":"write-failed","message":"disk full","sessionId":"s2","writtenBeforeFailure":1}}"#,
        );
        assert_eq!(write_failed.code, "write-failed");
        assert_eq!(
            write_failed.extra,
            Some(json!({"sessionId": "s2", "writtenBeforeFailure": 1}))
        );
        assert_eq!(
            refused_batch(
                403,
                None,
                r#"{"error":{"code":"wrong-recipient","message":"x"}}"#
            )
            .code,
            "wrong-recipient"
        );
        assert_eq!(
            refused_batch(
                501,
                None,
                r#"{"error":{"code":"not-served","message":"x"}}"#
            )
            .code,
            "not-served"
        );
        assert_eq!(
            refused_batch(
                503,
                None,
                r#"{"error":{"code":"index-opening","message":"x"}}"#
            )
            .code,
            "index-opening"
        );
        // The middleware's bodies: the tenant layer's and a problem document.
        assert_eq!(
            refused_batch(403, None, r#"{"error":"forbidden","message":"no scope"}"#).code,
            "unauthorized"
        );
        assert_eq!(
            refused_batch(
                401,
                None,
                r#"{"type":"about:blank","title":"Unauthorized","status":401}"#
            )
            .code,
            "unauthorized"
        );
        let limited = refused_batch(429, Some("17"), r#"{"type":"about:blank","status":429}"#);
        assert_eq!(limited.code, "rate-limited");
        assert!(
            limited.message.contains("Retry-After: 17;"),
            "{}",
            limited.message
        );
        assert_eq!(limited.extra, Some(json!({"retryAfter": "17"})));
        // An HTTP-date is reported as the hub gave it.
        let date = "Fri, 18 Dec 2026 12:00:00 GMT";
        let limited = refused_batch(429, Some(date), "");
        assert_eq!(limited.code, "rate-limited");
        assert!(
            limited.message.contains(&format!("Retry-After: {date};")),
            "{}",
            limited.message
        );
        assert_eq!(limited.extra, Some(json!({"retryAfter": date})));
        // Without the header there is no field, and the text says so.
        let limited = refused_batch(429, None, "");
        assert_eq!(limited.code, "rate-limited");
        assert!(
            limited.message.contains("without Retry-After"),
            "{}",
            limited.message
        );
        assert_eq!(limited.extra, None);
        // An unknown code, or no body the route would write, is outside the
        // contract.
        assert_eq!(
            refused_batch(500, None, r#"{"error":{"code":"made-up","message":"x"}}"#).code,
            "request-failed"
        );
        assert_eq!(
            refused_batch(502, None, "Bad Gateway").code,
            "request-failed"
        );
    }

    fn chat(id: &str, write_at: &str) -> BatchChat {
        BatchChat {
            entry: BundleEntry {
                session_id: id.to_string(),
                provider: "chatgpt".to_string(),
                profile_name: "p".to_string(),
                provider_conversation_id: Some(id.to_string()),
                origin: ChatOrigin::Human {
                    surface: ah_local_db::chat_history::ChatSurface::Backfill,
                },
                cipher: ah_local_db::chat_history::ChatAeadCipher::Aes256Gcm,
                created_at: "2026-11-01T08:00:00.000Z".to_string(),
                updated_at: "2026-11-02T08:00:00.000Z".to_string(),
                payload: ah_local_db::chat_history::ChatConversationPayload {
                    title: String::new(),
                    provider_url: None,
                    model: None,
                    turns: Vec::new(),
                    extra_metadata: Default::default(),
                },
                source: None,
                account_key: None,
                account_email: None,
                account_archived: false,
            },
            write_at: Some(write_at.to_string()),
        }
    }

    /// Every chat sent is decided once; an account conflict is reported
    /// but not acknowledged (`ack_decision`); an answer that leaves a chat
    /// undecided, decides one not sent, or is not the requested kind of run
    /// is outside the contract.
    #[test]
    fn a_batch_is_acknowledged_only_from_a_complete_answer() {
        let batch = vec![chat("a", "T-a"), chat("b", "T-b")];
        let body = json!({
            "dryRun": false,
            "sessions": [
                {"sessionId": "b", "action": "skipped", "reason": "account-conflict"},
                {"sessionId": "a", "action": "inserted"},
            ],
        })
        .to_string();
        let decisions = decide_batch(&batch, &body, false).expect("a complete answer");
        assert_eq!(
            decisions,
            vec![
                (
                    "b".to_string(),
                    ImportAction::Skipped(SkipReason::AccountConflict),
                    Some("T-b".to_string())
                ),
                (
                    "a".to_string(),
                    ImportAction::Inserted,
                    Some("T-a".to_string())
                ),
            ]
        );
        assert_eq!(
            acks_for(&decisions),
            vec![HubAck {
                session_id: "a".to_string(),
                acked_write_at: "T-a".to_string(),
                acked_decision: "inserted".to_string(),
            }]
        );

        assert!(
            decide_batch(&batch, &body, true).is_err(),
            "a dry run was asked for"
        );
        let partial =
            json!({"dryRun": false, "sessions": [{"sessionId": "a", "action": "inserted"}]})
                .to_string();
        assert!(
            decide_batch(&batch, &partial, false).is_err(),
            "b is undecided"
        );
        let foreign = json!({"dryRun": false, "sessions": [
            {"sessionId": "a", "action": "inserted"},
            {"sessionId": "b", "action": "inserted"},
            {"sessionId": "c", "action": "inserted"},
        ]})
        .to_string();
        assert!(
            decide_batch(&batch, &foreign, false).is_err(),
            "c was not sent"
        );
        let twice = json!({"dryRun": false, "sessions": [
            {"sessionId": "a", "action": "inserted"},
            {"sessionId": "a", "action": "updated"},
        ]})
        .to_string();
        assert!(
            decide_batch(&batch, &twice, false).is_err(),
            "a is decided twice"
        );
        let unknown = json!({"dryRun": false, "sessions": [
            {"sessionId": "a", "action": "skipped", "reason": "bored"},
            {"sessionId": "b", "action": "inserted"},
        ]})
        .to_string();
        assert!(
            decide_batch(&batch, &unknown, false).is_err(),
            "an unknown reason"
        );
        assert!(decide_batch(&batch, "not json", false).is_err());
    }

    /// Each decided chat is acknowledged as of the write time it was sent
    /// with (`''` for none), with its decision; an `account-conflict` skip
    /// never is, so it is sent, and reported, again on the next run.
    #[test]
    fn acks_for_acknowledges_every_decision_but_an_account_conflict() {
        let decision = |id: &str, action: ImportAction, at: Option<&str>| -> BatchDecision {
            (id.to_string(), action, at.map(str::to_string))
        };
        let ack = |id: &str, at: &str, decided: &str| HubAck {
            session_id: id.to_string(),
            acked_write_at: at.to_string(),
            acked_decision: decided.to_string(),
        };
        let decisions = vec![
            decision("a", ImportAction::Inserted, Some("T-a")),
            decision(
                "b",
                ImportAction::Skipped(SkipReason::AccountConflict),
                Some("T-b"),
            ),
            decision("c", ImportAction::Updated, Some("T-c")),
            decision("d", ImportAction::Skipped(SkipReason::Unchanged), None),
            decision("e", ImportAction::Skipped(SkipReason::Older), Some("T-e")),
            decision(
                "f",
                ImportAction::Skipped(SkipReason::KeptCaptured),
                Some("T-f"),
            ),
        ];
        assert_eq!(
            acks_for(&decisions),
            vec![
                ack("a", "T-a", "inserted"),
                ack("c", "T-c", "updated"),
                ack("d", "", "unchanged"),
                ack("e", "T-e", "older"),
                ack("f", "T-f", "kept-captured"),
            ]
        );
        assert!(
            acks_for(&[decision(
                "b",
                ImportAction::Skipped(SkipReason::AccountConflict),
                Some("T-b"),
            )])
            .is_empty(),
            "an account conflict is never acknowledged"
        );
        assert!(acks_for(&[]).is_empty());
    }

    /// A batch sink standing in for the hub in the unit tests of
    /// [`send_chats`]: it records each batch and answers `inserted` for
    /// every chat, acknowledged through the production [`acks_for`]. The
    /// real sink posts to a hub, which the end-to-end suite
    /// (`tests/chat_history_hub_sync.rs`) runs; here only the loop's
    /// choice of what reaches a batch is under test.
    #[derive(Default)]
    struct RecordingSink {
        batches: Vec<Vec<String>>,
        acks: Vec<HubAck>,
    }

    impl BatchSink for RecordingSink {
        async fn send(
            &mut self,
            batch: Vec<BatchChat>,
            report: &mut SyncReport,
        ) -> Result<(), Failure> {
            let decisions: Vec<BatchDecision> = batch
                .iter()
                .map(|chat| {
                    (
                        chat.entry.session_id.clone(),
                        ImportAction::Inserted,
                        chat.write_at.clone(),
                    )
                })
                .collect();
            self.acks.extend(acks_for(&decisions));
            self.batches
                .push(batch.iter().map(|chat| chat.entry.session_id.clone()).collect());
            report.batches += 1;
            report.sent += batch.len();
            for (session_id, action, _) in decisions {
                report.record(session_id, action);
            }
            Ok(())
        }
    }

    /// An entry that passes the bundle's entry checks: a backfill
    /// provider's chat carries its account key.
    fn valid_entry(id: &str) -> BundleEntry {
        let mut entry = chat(id, "T").entry;
        entry.account_key = Some("id:user-Ch4tImp0rtRouteAccount01".to_string());
        entry.account_email = Some("fixture.owner@example.test".to_string());
        entry
    }

    fn candidates(ids: &[&str]) -> Vec<HubSyncCandidate> {
        ids.iter()
            .map(|id| HubSyncCandidate {
                session_id: (*id).to_string(),
                last_synced_at: Some(format!("T-{id}")),
            })
            .collect()
    }

    /// What the store gives for each chat of the run: `bad` fails the
    /// bundle's entry checks (an empty provider conversation id, caught by
    /// the real [`sealed_entry_len`]), `undecodable` does not decode,
    /// `deleted` is gone, `broken` is a store failure; the rest are valid.
    fn load(session_id: String) -> std::future::Ready<Result<Option<BundleEntry>, BundleError>> {
        std::future::ready(match session_id.as_str() {
            "bad" => {
                let mut entry = valid_entry("bad");
                entry.provider_conversation_id = Some("  ".to_string());
                Ok(Some(entry))
            }
            "undecodable" => Err(BundleError::Store(ChatHistoryError::InvalidFraming(
                "the frame's magic is not AHZ1".to_string(),
            ))),
            "deleted" => Ok(None),
            "broken" => Err(BundleError::Store(ChatHistoryError::DatabaseOpen(
                "fixture: the store is gone".to_string(),
            ))),
            id => Ok(Some(valid_entry(id))),
        })
    }

    /// A chat that cannot travel, in the middle of the run, is skipped and
    /// reported with its reason; the chats after it are still sent, and it
    /// gets no acknowledgement (_Decided 2026-12-21_).
    #[tokio::test]
    async fn a_chat_that_cannot_travel_is_skipped_and_the_rest_are_sent() {
        let ids = ["a", "bad", "c", "undecodable", "deleted", "e"];
        // One chat per batch (a limit of one byte), and all in one batch.
        for (limit, batches) in [
            (1, vec![vec!["a"], vec!["c"], vec!["e"]]),
            (BATCH_LIMIT_BYTES, vec![vec!["a", "c", "e"]]),
        ] {
            let mut sink = RecordingSink::default();
            let mut report = SyncReport::default();
            send_chats(candidates(&ids), limit, load, &mut sink, &mut report)
                .await
                .expect("the run succeeds");
            assert_eq!(sink.batches, batches, "limit {limit}");
            assert_eq!(report.sent, 3);
            let acked: Vec<(&str, &str)> = sink
                .acks
                .iter()
                .map(|ack| (ack.session_id.as_str(), ack.acked_write_at.as_str()))
                .collect();
            assert_eq!(acked, vec![("a", "T-a"), ("c", "T-c"), ("e", "T-e")]);
            let skipped: Vec<&str> =
                report.skipped_locally.iter().map(|(id, _)| id.as_str()).collect();
            assert_eq!(skipped, vec!["bad", "undecodable"]);
            assert!(
                report.skipped_locally[0].1.contains("providerConversationId is empty"),
                "{:?}",
                report.skipped_locally
            );
            assert!(
                report.skipped_locally[1].1.contains("the frame's magic is not AHZ1"),
                "{:?}",
                report.skipped_locally
            );
        }
    }

    /// A store failure is not one chat's: it stops the run (`store-error`),
    /// and the batches before it stay sent.
    #[tokio::test]
    async fn a_store_failure_stops_the_run() {
        let mut sink = RecordingSink::default();
        let mut report = SyncReport::default();
        let failure = send_chats(
            candidates(&["a", "broken", "c"]),
            1,
            load,
            &mut sink,
            &mut report,
        )
        .await
        .expect_err("the run stops");
        assert_eq!(failure.code, "store-error", "{}", failure.message);
        assert_eq!(sink.batches, vec![vec!["a"]]);
        assert!(report.skipped_locally.is_empty());
    }

    #[test]
    fn local_skip_reasons() {
        let bad = BundleError::BadEntry {
            index: 0,
            reason: "accountKey is missing".to_string(),
        };
        assert_eq!(
            local_skip_reason(&bad).as_deref(),
            Some("it fails the bundle's entry checks: accountKey is missing")
        );
        for own in [
            ChatHistoryError::Compression("zstd".to_string()),
            ChatHistoryError::InvalidFraming("over the limit".to_string()),
            ChatHistoryError::Serde(serde_json::from_str::<Value>("{").expect_err("not JSON")),
        ] {
            assert!(local_skip_reason(&BundleError::Store(own)).is_some());
        }
        for run in [
            BundleError::Store(ChatHistoryError::DatabaseOpen("gone".to_string())),
            BundleError::Store(ChatHistoryError::KeyUnavailable("no key".to_string())),
            BundleError::Store(ChatHistoryError::Crypto(
                ah_vault_crypto::CryptoError::Decryption,
            )),
            BundleError::Malformed("x".to_string()),
        ] {
            assert_eq!(local_skip_reason(&run), None, "{run}");
        }
    }
}
