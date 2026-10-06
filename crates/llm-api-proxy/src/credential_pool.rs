// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Personal-first routing across subscription credential holders.
//!
//! A holder is an authenticated, single-account Responses endpoint. It owns the
//! provider login and refresh lifecycle; this router only holds holder access
//! keys. It never copies OAuth tokens, executes tools, or reconstructs context.
//! Request bodies are forwarded unchanged and successful responses are streamed.
//! See `docs/Personal-First-Credential-Pool.md` for the deployment contract.

use std::{
    collections::{HashMap, HashSet},
    fs::{File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, ensure};
use axum::{
    Router,
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, FromRequest, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use fs2::FileExt;
use futures::{Stream, StreamExt};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

mod capacity;
mod compaction;
pub mod holder;
mod metering;
mod request_policy;
mod routing;
mod stall_guard;
mod stream_start;

#[cfg(test)]
mod tests;

const MAX_ERROR_BYTES: usize = 64 * 1024;
/// Largest request body the pool and its holders will buffer.
///
/// Codex resends the entire thread on every turn: the latest compaction summary,
/// every tool output since, and each screenshot or image as base64. A thread
/// can therefore outgrow a byte cap long before it fills the model's context
/// window, because images cost far more bytes than tokens. A real thread hit
/// the previous 10 MiB cap with 17 screenshots (about 11 MB of base64) while
/// using 225k of its 258k-token window, which stalled it with no way to
/// recover: retrying and `/compact` both resend the same body.
///
/// OpenAI documents up to 50 MB of total payload per request for image inputs
/// (<https://platform.openai.com/docs/guides/images-vision>), but the Codex
/// subscription backend does not enforce that figure: on 2026-09-14 it served
/// a thread's turn of nearly 64 MiB, carrying 87 images at 231k of 258k tokens.
/// That thread's next turn, 66.4 MiB, then stalled on the former 64 MiB cap. The
/// pool must never be the tighter limit; a request the provider refuses fails
/// there, with the provider's error. 256 MiB leaves a thread room to fill its
/// whole context window with images and still send its compaction.
///
/// Only authenticated callers can make the pool buffer this much: both
/// surfaces check the caller's key before reading any body (see
/// [`buffer_body`]).
const MAX_REQUEST_BYTES: usize = 256 * 1024 * 1024;

/// Operator-owned policy. Clients cannot nominate an owner, account, or holder.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PoolConfig {
    /// Dedicated private state file. One router process may own it at a time.
    pub state_file: PathBuf,
    /// Allowed model IDs; all holders must serve these under Codex subscription billing.
    pub models: Vec<String>,
    pub members: Vec<PoolMember>,
    pub accounts: Vec<PoolAccount>,
    /// Fixed borrowing-budget window in seconds, aligned to the Unix epoch.
    /// This is an operator limit, not an estimate of provider subscription quota.
    pub budget_window_seconds: u64,
    /// Delay before probing an exhausted personal account when no reset is supplied.
    pub quota_probe_seconds: u64,
    /// Maximum total upstream request/stream lifetime.
    pub request_timeout_seconds: u64,
    /// How a reply's token counts combine into the weighted tokens that usage
    /// budgets and the usage log are measured in.
    #[serde(default)]
    pub usage_weights: UsageWeights,
    /// Longest a request may wait for a busy account to free a slot before it
    /// is refused. Codex never retries an HTTP 429 from a provider, so without
    /// a wait a moment when every slot is busy ends the member's turn at once.
    /// Only concurrency is waited out: a spent budget or a used-up account is
    /// refused immediately. Zero refuses at once.
    #[serde(default = "default_admission_wait_seconds")]
    pub admission_wait_seconds: u64,
    /// Longest a request waits for a donor whose holder cannot be reached,
    /// when no other account can take it. An internet drop on the holder's
    /// machine or on this one lasts minutes rather than seconds, and the holder
    /// answers again by itself once the connection is back, so waiting lets the
    /// member's turn carry on instead of ending in a refusal Codex never
    /// retries. The larger of this and `admission_wait_seconds` applies once a
    /// request has waited for an unreachable holder. Zero leaves only
    /// `admission_wait_seconds`.
    #[serde(default = "default_unreachable_wait_seconds")]
    pub unreachable_wait_seconds: u64,
}

fn default_admission_wait_seconds() -> u64 {
    DEFAULT_ADMISSION_WAIT_SECONDS
}

fn default_unreachable_wait_seconds() -> u64 {
    DEFAULT_UNREACHABLE_WAIT_SECONDS
}

/// Thirty minutes: long enough for a home connection or a laptop's network to
/// come back, which on 2026-09-17 took about ten minutes for the pool's only
/// donor, and short enough that a machine that has gone away for the night
/// still gets a clear refusal.
const DEFAULT_UNREACHABLE_WAIT_SECONDS: u64 = 1800;

/// Three minutes. Calls usually finish well within one, and Codex 0.154 waits
/// for a response to start without a time limit of its own (it sets only a
/// connect timeout), so a wait shows up as a slower turn rather than an error:
/// <https://github.com/openai/codex/blob/rust-v0.154.0/codex-rs/http-client/src/request.rs>.
/// The refusal it replaces is never retried, because Codex's provider retry
/// policy excludes 429:
/// <https://github.com/openai/codex/blob/rust-v0.154.0/codex-rs/model-provider-info/src/lib.rs>.
const DEFAULT_ADMISSION_WAIT_SECONDS: u64 = 180;

/// How often a waiting request re-checks admission even without being woken,
/// as insurance against a missed wake-up.
const ADMISSION_RECHECK: Duration = Duration::from_secs(5);

/// Pauses before probing a donor's holder again after it could not be
/// reached, while a request waits for it; the last repeats. A holder on a
/// manager's own machine is reached over the tailnet, and a path change there
/// drops connections for seconds, so the first probes come quickly. On
/// 2026-09-17 such a blip ended two sessions' turns at once, because the only
/// donor with allowance left was refused on its first failed connection.
const UNREACHABLE_PROBE_DELAYS: [Duration; 5] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(10),
    Duration::from_secs(20),
];

/// Relative cost of each kind of token, with uncached input counted as one.
///
/// The defaults follow OpenAI's API prices for GPT-5-class models, where
/// cached input costs a tenth of uncached input and output eight times as
/// much: <https://openai.com/api/pricing/>. Subscription limits are not
/// published in tokens, so treat these as a starting point and calibrate them
/// against the usage log.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UsageWeights {
    pub cached_input: f64,
    pub output: f64,
}

impl Default for UsageWeights {
    fn default() -> Self {
        Self {
            cached_input: 0.1,
            output: 8.0,
        }
    }
}

/// A manager identity, authenticated by its own random pool access key.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PoolMember {
    pub id: String,
    /// File containing an opaque pool key of at least 32 bytes, not an OAuth token.
    pub token_file: PathBuf,
    /// The account this member owns and spends before borrowing. Omit for a
    /// borrow-only member: someone the operator has granted shared capacity
    /// without them contributing a subscription of their own. Such a member has
    /// nothing to exhaust, so their borrowing is bounded solely by their own
    /// budgets, each donor's limits, and the donors that name them in
    /// `shared_with`.
    #[serde(default)]
    pub personal_account: Option<String>,
    /// Borrowed upstream attempts permitted per budget window. Omit for no
    /// request cap; zero disables borrowing.
    #[serde(default)]
    pub max_borrowed_requests: Option<u64>,
    /// Weighted tokens this member may draw from other people's accounts per
    /// budget window, charged from each reply's reported usage. Omit for no cap.
    /// Admission checks the total so far, so replies still streaming can carry
    /// a member past it once; `max_concurrent_borrowed` bounds by how much.
    #[serde(default)]
    pub max_borrowed_tokens: Option<u64>,
    /// Borrowed calls this member may have in flight at once, across every
    /// donor. This, not a request count, is what running many sessions in
    /// parallel actually needs bounded. Omit for no cap.
    #[serde(default)]
    pub max_concurrent_borrowed: Option<u32>,
}

/// One account and its credential-owning endpoint.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PoolAccount {
    pub id: String,
    pub owner: String,
    /// Exact single-account POST endpoint (typically `/v1/responses`).
    /// HTTPS is mandatory except for loopback development fixtures.
    pub responses_url: String,
    /// Access key for the holder, distinct from every manager's pool key.
    pub holder_token_file: PathBuf,
    /// Explicit recipients of overflow. An empty list makes this account private.
    pub shared_with: Vec<String>,
    pub max_concurrent_requests: u32,
    /// Slots borrowers may never occupy. This reserves concurrency, not tokens.
    pub owner_reserved_slots: u32,
    /// Total borrowed attempts this account serves per window. Omit for no cap.
    #[serde(default)]
    pub max_shared_requests: Option<u64>,
    /// Weighted tokens this account serves to borrowers per window. Omit for no cap.
    #[serde(default)]
    pub max_shared_tokens: Option<u64>,
    /// Borrowed threads that may be placed on this account at once, following
    /// Agent Harbor's per-account session cap. Threads already placed keep
    /// their place; only new placements are refused. Omit for no cap.
    #[serde(default)]
    pub max_shared_threads: Option<u32>,
}

/// What the pool last saw when it actually used an account.
///
/// Recorded from real traffic rather than a probe, so an operator can read
/// remaining headroom and liveness without spending anyone's quota to ask.
/// Capacity is whatever the holder relayed; a provider that stops sending a
/// field leaves it `None`, which means "unknown", never "zero".
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AccountObservation {
    /// Unix seconds when this observation was taken.
    at: u64,
    /// `ok`, `quota`, `rejected:<status>`, or `unreachable`.
    outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    primary_used_percent: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    secondary_used_percent: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    primary_reset_after_seconds: Option<u64>,
    /// Length of the primary window, so scoring can tell how far into it the
    /// account is and whether it has rolled over since this was observed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    primary_window_minutes: Option<u64>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AccountUsage {
    shared_requests: u64,
    /// Weighted tokens served to borrowers this window.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    shared_tokens: u64,
    exhausted_until: u64,
    /// Absent until this account has served (or failed) at least one request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    observed: Option<AccountObservation>,
    /// Consecutive requests that failed because of the account itself, a dead
    /// login or an unreachable holder, rather than because of the request.
    /// Cleared by the next success.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    consecutive_failures: u32,
    /// Until this time a donor that looked broken sits out borrowing, so
    /// borrowed requests are not spent rediscovering that it is still broken.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    unhealthy_until: u64,
}

fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

/// How long a donor that looked broken sits out: one minute after the first
/// failure, doubling per consecutive failure, capped at half an hour. Short
/// enough that a re-authenticated login returns quickly, long enough that a
/// dead one is not probed with every borrowed request.
fn broken_cooldown_seconds(consecutive_failures: u32) -> u64 {
    (60_u64 << consecutive_failures.saturating_sub(1).min(5)).min(1_800)
}

/// Longest a request is held waiting out provider overloads on one account.
/// Well inside the Codex client's own stream idle timeout, so the wait stays
/// invisible rather than surfacing as a disconnect.
const OVERLOAD_RETRY_BUDGET: Duration = Duration::from_secs(60);

/// Defence in depth against an upstream that asks for many tiny waits.
const OVERLOAD_RETRY_MAX_ATTEMPTS: u32 = 4;

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ledger {
    version: u32,
    window: u64,
    /// Changing the duration must not silently replenish an existing budget.
    window_seconds: u64,
    accounts: HashMap<String, AccountUsage>,
    borrowers: HashMap<String, u64>,
    /// Weighted tokens each member borrowed this window.
    #[serde(default)]
    borrowed_tokens: HashMap<String, u64>,
}

impl Ledger {
    /// Start a new budget window if `now` has entered one.
    fn roll_window(&mut self, now: u64, window_seconds: u64) {
        let window = now / window_seconds;
        if window > self.window {
            self.window = window;
            self.borrowers.clear();
            self.borrowed_tokens.clear();
            for usage in self.accounts.values_mut() {
                usage.shared_requests = 0;
                usage.shared_tokens = 0;
            }
        }
    }
}

struct Runtime {
    ledger: Ledger,
    in_flight: HashMap<String, u32>,
    borrowed_in_flight: HashMap<String, u32>,
    /// Borrowed calls in flight per member, across donors.
    member_borrowed_in_flight: HashMap<String, u32>,
    /// Which account each recently active thread is placed on.
    placements: HashMap<ThreadKey, Placement>,
    /// Each recently active thread's tool definitions, restored on its
    /// compaction requests; see `compaction`.
    thread_tools: HashMap<ThreadKey, (compaction::ToolSurface, u64)>,
    /// When stale placements were last swept.
    placements_swept_at: u64,
    /// A failed disk write closes admission until the operator restarts/reconciles.
    persistence_failed: bool,
}

/// A member's thread, identified by a hash of its session ID.
type ThreadKey = (String, [u8; 32]);

/// Where a thread was last served. Kept in memory: after a restart a thread is
/// simply placed again, at the cost of one call's cache affinity.
struct Placement {
    account_id: String,
    borrowed: bool,
    last_used: u64,
}

/// A thread counts toward an account's load while it has called recently.
const LIVE_THREAD_SECONDS: u64 = 600;

/// A thread idle this long is forgotten; its next call is placed afresh.
const PLACEMENT_IDLE_SECONDS: u64 = 6 * 3600;

/// Validated policy plus the secrets it references, replaced wholesale on
/// reload. A request pins the snapshot it was admitted under, so a reload never
/// changes which holder, key or account an in-flight request is using.
struct Snapshot {
    config: PoolConfig,
    member_hashes: Vec<[u8; 32]>,
    holder_tokens: Vec<HeaderValue>,
}

/// Reusable pool service. Construct once, then mount [`Self::router`].
///
/// The exclusive state lock and admission ledger cover every session served by
/// this instance. Multiple replicas must not use independent copies of the state.
pub struct CredentialPool {
    snapshot: std::sync::RwLock<Arc<Snapshot>>,
    client: reqwest::Client,
    runtime: Mutex<Runtime>,
    /// Fixed for the life of the process: it names the locked ledger, which a
    /// reload must never silently exchange for another.
    state_file: PathBuf,
    /// Fixed too: a different window would replenish or strand live budgets.
    budget_window_seconds: u64,
    /// Scopes provider turn-state tokens to the account that issued them.
    turn_state: routing::TurnStateScope,
    /// Woken whenever a call releases its slot, so requests waiting for one
    /// re-check admission at once instead of polling.
    slot_freed: tokio::sync::Notify,
    _state_lock: File,
}

fn read_private_file(path: &Path, limit: usize) -> anyhow::Result<Vec<u8>> {
    let file = File::open(path).context("Cannot open private credential file")?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() <= limit as u64,
        "Invalid private credential file"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            metadata.permissions().mode() & 0o077 == 0,
            "Credential file must be private (0600)"
        );
    }
    // Bound the read itself, not just the pre-read size, since a login authority
    // may replace or grow its file while we are reading.
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= limit,
        "Private credential file grew beyond limit"
    );
    Ok(bytes)
}

fn read_secret(path: &Path) -> anyhow::Result<String> {
    let value = String::from_utf8(read_private_file(path, 4096)?)?;
    let value = value.trim();
    ensure!(
        value.len() >= 32 && value.bytes().all(|c| c.is_ascii_graphic()),
        "Pool keys must contain at least 32 non-whitespace ASCII bytes"
    );
    Ok(value.to_owned())
}

fn atomic_json(path: &Path, value: &impl Serialize) -> anyhow::Result<()> {
    let parent = path.parent().context("Missing state directory")?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(file.as_file_mut(), value)?;
    file.flush()?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|e| e.error)?;
    #[cfg(unix)]
    File::open(parent)?.sync_all()?;
    Ok(())
}

async fn bounded_response(response: reqwest::Response) -> anyhow::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        ensure!(
            chunk.len() <= MAX_ERROR_BYTES.saturating_sub(bytes.len()),
            "Upstream control response exceeds limit"
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
}

impl PoolConfig {
    /// Validate references and fail closed on ambiguous ownership or sharing.
    pub fn validate(&self) -> anyhow::Result<()> {
        ensure!(
            !self.members.is_empty() && !self.accounts.is_empty(),
            "Pool is empty"
        );
        ensure!(
            !self.models.is_empty() && self.models.iter().all(|s| !s.is_empty()),
            "Models are required"
        );
        ensure!(
            self.budget_window_seconds > 0,
            "Budget window must be positive"
        );
        ensure!(
            (1..=604800).contains(&self.quota_probe_seconds),
            "Invalid quota probe interval"
        );
        ensure!(
            (1..=3600).contains(&self.request_timeout_seconds),
            "Invalid request timeout"
        );
        ensure!(
            self.admission_wait_seconds <= 3600,
            "Admission wait must be at most an hour"
        );
        ensure!(
            self.unreachable_wait_seconds <= 86400,
            "Unreachable holder wait must be at most a day"
        );
        let members: HashSet<_> = self.members.iter().map(|m| m.id.as_str()).collect();
        let accounts: HashSet<_> = self.accounts.iter().map(|a| a.id.as_str()).collect();
        ensure!(
            members.len() == self.members.len() && accounts.len() == self.accounts.len(),
            "Duplicate pool identity"
        );
        ensure!(
            members.iter().chain(accounts.iter()).all(|id| valid_id(id)),
            "Invalid pool identity"
        );
        let mut endpoints = HashSet::new();
        for account in &self.accounts {
            ensure!(
                members.contains(account.owner.as_str()),
                "Unknown account owner"
            );
            ensure!(
                account
                    .shared_with
                    .iter()
                    .all(|id| members.contains(id.as_str()) && id != &account.owner),
                "Invalid sharing recipient"
            );
            ensure!(
                account.max_concurrent_requests > 0
                    && account.owner_reserved_slots <= account.max_concurrent_requests,
                "Invalid account concurrency reserve"
            );
            let url = reqwest::Url::parse(&account.responses_url).context("Invalid holder URL")?;
            let loopback = matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "::1"));
            ensure!(
                url.scheme() == "https" || (url.scheme() == "http" && loopback),
                "Holder requires HTTPS (or loopback HTTP)"
            );
            ensure!(
                url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none(),
                "Holder URL cannot contain credentials, query, or fragment"
            );
            ensure!(
                endpoints.insert(url),
                "Each account must have a distinct holder endpoint"
            );
        }
        let weights = [self.usage_weights.cached_input, self.usage_weights.output];
        ensure!(
            weights.iter().all(|w| w.is_finite() && (0.0..=1000.0).contains(w)),
            "Usage weights must be between 0 and 1000"
        );
        for member in &self.members {
            if let Some(personal) = &member.personal_account {
                ensure!(
                    self.accounts.iter().any(|a| &a.id == personal && a.owner == member.id),
                    "Personal account must belong to member"
                );
            } else {
                // A borrow-only member is useless (and probably a typo) unless
                // some account actually shares with them.
                ensure!(
                    self.accounts.iter().any(|a| a.shared_with.contains(&member.id)),
                    "Borrow-only member must be named in some account's shared_with"
                );
            }
        }
        Ok(())
    }
}

impl Snapshot {
    /// Validate a policy and read every key it names. Performs disk IO.
    fn load(mut config: PoolConfig) -> anyhow::Result<Self> {
        config.validate()?;
        config.state_file = canonical_state_file(&config.state_file)?;
        let mut keys = HashSet::new();
        let mut member_hashes = Vec::new();
        for member in &config.members {
            let key = read_secret(&member.token_file)?;
            let digest: [u8; 32] = Sha256::digest(key.as_bytes()).into();
            ensure!(keys.insert(digest), "Pool keys must be unique");
            member_hashes.push(digest);
        }
        let mut holder_tokens = Vec::new();
        for account in &config.accounts {
            let key = read_secret(&account.holder_token_file)?;
            ensure!(
                keys.insert(Sha256::digest(key.as_bytes()).into()),
                "Holder keys must be unique and separate from member keys"
            );
            let mut token = HeaderValue::from_str(&format!("Bearer {key}"))?;
            token.set_sensitive(true);
            holder_tokens.push(token);
        }
        Ok(Self {
            config,
            member_hashes,
            holder_tokens,
        })
    }

    fn authenticate(&self, headers: &HeaderMap) -> Option<usize> {
        let token = headers.get("authorization")?.to_str().ok()?.strip_prefix("Bearer ")?;
        // Compare hashes of high-entropy opaque keys, never raw secret prefixes.
        let digest: [u8; 32] = Sha256::digest(token.as_bytes()).into();
        self.member_hashes.iter().position(|expected| expected == &digest)
    }

    fn account_index(&self, id: &str) -> Option<usize> {
        self.config.accounts.iter().position(|account| account.id == id)
    }
}

fn canonical_state_file(path: &Path) -> anyhow::Result<PathBuf> {
    let name = path.file_name().context("State requires a filename")?.to_owned();
    let parent = path.parent().context("State requires a parent directory")?;
    let canonical = dunce::canonicalize(parent)?.join(name);
    if let Ok(metadata) = std::fs::symlink_metadata(&canonical) {
        ensure!(
            !metadata.file_type().is_symlink(),
            "Pool ledger cannot be a symlink"
        );
    }
    Ok(canonical)
}

fn usage<'a>(runtime: &'a Runtime, account_id: &str) -> Option<&'a AccountUsage> {
    runtime.ledger.accounts.get(account_id)
}

/// Translate what the pool observed about an account into the selection
/// policy's inputs.
/// Live threads placed on `account_id`: all of them, or only borrowed
/// (`Some(true)`) or only the owner's (`Some(false)`).
fn live_threads(runtime: &Runtime, account_id: &str, borrowed: Option<bool>, now: u64) -> u32 {
    let count = runtime
        .placements
        .values()
        .filter(|p| {
            p.account_id == account_id
                && borrowed.is_none_or(|b| p.borrowed == b)
                && now.saturating_sub(p.last_used) < LIVE_THREAD_SECONDS
        })
        .count();
    u32::try_from(count).unwrap_or(u32::MAX)
}

/// Forget threads idle long enough that their cache affinity is gone anyway.
/// Runs at most once a minute, so admission stays cheap.
fn sweep_placements(runtime: &mut Runtime, now: u64) {
    if now.saturating_sub(runtime.placements_swept_at) < 60 {
        return;
    }
    runtime.placements_swept_at = now;
    runtime
        .placements
        .retain(|_, placement| now.saturating_sub(placement.last_used) < PLACEMENT_IDLE_SECONDS);
    runtime
        .thread_tools
        .retain(|_, (_, last_used)| now.saturating_sub(*last_used) < PLACEMENT_IDLE_SECONDS);
}

/// Memory kept for threads' tool definitions, all threads together. A Codex
/// tool list is tens of kilobytes, more with many MCP servers; past this the
/// least recently used threads are forgotten first, and their next compaction
/// is simply not restored.
const MAX_THREAD_TOOL_BYTES: usize = 64 * 1024 * 1024;

impl CredentialPool {
    /// Record an ordinary call's tool definitions, or restore them into a
    /// compaction request. Returns the request to forward, unchanged unless a
    /// restoration applied, and whether one did.
    fn keep_compaction_cached(
        &self,
        member_id: &str,
        headers: &HeaderMap,
        kind: Option<&str>,
        value: serde_json::Value,
        body: Bytes,
    ) -> anyhow::Result<(serde_json::Value, Bytes, bool)> {
        let Some(hash) = tool_thread_hash(headers, &value) else {
            return Ok((value, body, false));
        };
        let key = (member_id.to_owned(), hash);
        match kind {
            Some("compaction") => {
                let surface = self.runtime.lock().ok().and_then(|runtime| {
                    runtime.thread_tools.get(&key).map(|(surface, _)| surface.clone())
                });
                match surface.and_then(|surface| compaction::restore_tools(&body, &value, &surface))
                {
                    Some((body, value)) => Ok((value, body, true)),
                    None => Ok((value, body, false)),
                }
            }
            // Only a thread's own turns define the tools its compaction should
            // match. Other kinds, such as memory writes, carry their own.
            Some("turn") | None => {
                if let Some(surface) = compaction::tool_surface(&body, &value) {
                    self.remember_thread_tools(key, surface, now_seconds()?);
                }
                Ok((value, body, false))
            }
            Some(_) => Ok((value, body, false)),
        }
    }

    fn remember_thread_tools(&self, key: ThreadKey, surface: compaction::ToolSurface, now: u64) {
        let Ok(mut runtime) = self.runtime.lock() else {
            return;
        };
        if surface.retained_bytes() > MAX_THREAD_TOOL_BYTES {
            // Too large to keep. An older list for the thread no longer
            // matches its prompt, so it must not be restored either.
            runtime.thread_tools.remove(&key);
            return;
        }
        runtime.thread_tools.insert(key.clone(), (surface, now));
        forget_least_recent_tools(&mut runtime.thread_tools, &key, MAX_THREAD_TOOL_BYTES);
    }
}

/// Keep the recorded tool definitions within `limit` bytes by forgetting the
/// least recently used threads first. Times are whole seconds, so ties are
/// common; the thread just recorded is never the one forgotten.
fn forget_least_recent_tools(
    table: &mut HashMap<ThreadKey, (compaction::ToolSurface, u64)>,
    keep: &ThreadKey,
    limit: usize,
) {
    let mut total: usize = table.values().map(|(kept, _)| kept.retained_bytes()).sum();
    while total > limit {
        let Some(oldest) = table
            .iter()
            .filter(|(key, _)| *key != keep)
            .min_by_key(|(_, (_, last_used))| *last_used)
            .map(|(key, _)| key.clone())
        else {
            break;
        };
        if let Some((forgotten, _)) = table.remove(&oldest) {
            total -= forgotten.retained_bytes();
        }
    }
}

/// "hour", "5 hours", "day": the budget window in words.
fn window_label(seconds: u64) -> String {
    match seconds {
        3_600 => "hour".to_owned(),
        86_400 => "day".to_owned(),
        s if s % 86_400 == 0 => format!("{} days", s / 86_400),
        s if s % 3_600 == 0 => format!("{} hours", s / 3_600),
        s if s % 60 == 0 => format!("{} minutes", s / 60),
        s => format!("{s} seconds"),
    }
}

/// Token counts at a glance: 950, 12.4k, 3.2M.
fn token_label(tokens: u64) -> String {
    match tokens {
        t if t < 1_000 => t.to_string(),
        t if t < 1_000_000 => format!("{:.1}k", t as f64 / 1_000.0),
        t => format!("{:.1}M", t as f64 / 1_000_000.0),
    }
}

/// A plain non-negative number from a relayed capacity header.
fn header_number(headers: &HeaderMap, name: &str) -> Option<f64> {
    let value: f64 = headers.get(name)?.to_str().ok()?.trim().parse().ok()?;
    (value.is_finite() && value >= 0.0).then_some(value)
}

/// A thread's identity for its tool definitions: Codex's `thread-id`, which
/// tells a sub-agent apart from a parent that may share its session, else the
/// placement identity. Hashed, so raw IDs are never retained.
fn tool_thread_hash(headers: &HeaderMap, request: &serde_json::Value) -> Option<[u8; 32]> {
    match routing::thread_id(headers) {
        Some(thread) => Some(Sha256::digest(thread.as_bytes()).into()),
        None => thread_hash(headers, request),
    }
}

/// A thread's identity for placement: the session Codex names in its
/// `session-id` header, or failing that the body's `prompt_cache_key`, which
/// Codex sets to the same session. Hashed, so raw IDs are never retained.
fn thread_hash(headers: &HeaderMap, request: &serde_json::Value) -> Option<[u8; 32]> {
    let session = routing::session_id(headers).map(str::to_owned).or_else(|| {
        request
            .get("prompt_cache_key")
            .and_then(serde_json::Value::as_str)
            .filter(|key| (1..=160).contains(&key.len()))
            .map(str::to_owned)
    })?;
    Some(Sha256::digest(session.as_bytes()).into())
}

fn observed_capacity(
    usage: Option<&AccountUsage>,
    in_flight: u32,
    now: u64,
) -> ah_credentials::selection::ObservedCapacity {
    let observed = usage.and_then(|u| u.observed.as_ref());
    let window_seconds = observed
        .and_then(|o| o.primary_window_minutes)
        .map(|minutes| minutes.saturating_mul(60))
        .filter(|seconds| *seconds > 0);
    let recorded_reset = observed
        .and_then(|o| o.primary_reset_after_seconds.map(|reset| o.at.saturating_add(reset)));
    let (remaining_fraction, reset_at) = match (recorded_reset, window_seconds) {
        // The window has rolled over since it was observed, so it has been
        // refilled. Treat it as full and at the start of its next window, which
        // is exactly the state the fresh-window bonus exists to reward.
        (Some(reset), Some(window)) if reset <= now => {
            let windows_elapsed = (now - reset) / window + 1;
            (
                Some(1.0),
                Some(reset.saturating_add(window.saturating_mul(windows_elapsed))),
            )
        }
        (Some(reset), None) if reset <= now => (Some(1.0), None),
        (reset, _) => (
            observed
                .and_then(|o| o.primary_used_percent)
                .map(|used| (1.0 - used as f64 / 100.0).clamp(0.0, 1.0)),
            reset,
        ),
    };
    ah_credentials::selection::ObservedCapacity {
        remaining_fraction,
        reset_at: reset_at
            .and_then(|seconds| i64::try_from(seconds).ok())
            .and_then(|seconds| chrono::DateTime::from_timestamp(seconds, 0)),
        window_seconds: window_seconds.and_then(|seconds| u32::try_from(seconds).ok()),
        concurrent_sessions: in_flight,
        consecutive_failures: usage.map_or(0, |u| u.consecutive_failures),
    }
}

/// How an attempt bears on the health of the account that served it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Health {
    /// The account worked: clear any failure streak and cooldown.
    Healthy,
    /// The account itself failed: extend its failure streak and cooldown.
    Broken,
    /// Says nothing about the account, such as a quota fault.
    Unchanged,
}

impl CredentialPool {
    /// Load an operator configuration and keys. Performs local disk IO; call at
    /// startup or from a blocking worker, never from an HTTP request handler.
    pub fn open(config: PoolConfig) -> anyhow::Result<Arc<Self>> {
        let snapshot = Snapshot::load(config)?;
        let state_file = snapshot.config.state_file.clone();
        let parent = state_file.parent().context("State requires a parent directory")?;
        ensure!(
            parent.is_dir(),
            "Create a private pool state directory first"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            ensure!(
                std::fs::metadata(parent)?.permissions().mode() & 0o077 == 0,
                "Pool state directory must be private (0700)"
            );
        }
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        // Lock a separate inode: atomic ledger replacement must not replace the lock.
        let state_lock = options.open(state_file.with_extension("lock"))?;
        state_lock.try_lock_exclusive().context("Pool state is already in use")?;
        let budget_window_seconds = snapshot.config.budget_window_seconds;
        let ledger = match std::fs::read(&state_file) {
            Ok(bytes) => {
                let ledger: Ledger = serde_json::from_slice(&bytes)
                    .context("Pool ledger is corrupt; refusing to reset budgets")?;
                ensure!(
                    ledger.version == 1 && ledger.window_seconds == budget_window_seconds,
                    "Incompatible pool ledger"
                );
                ledger
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ledger {
                version: 1,
                window_seconds: budget_window_seconds,
                ..Ledger::default()
            },
            Err(e) => return Err(e.into()),
        };
        // No client-wide timeout: each request applies the timeout from the
        // policy snapshot it was admitted under, so a reload can change it.
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .no_proxy()
            .build()?;
        Ok(Arc::new(Self {
            snapshot: std::sync::RwLock::new(Arc::new(snapshot)),
            client,
            runtime: Mutex::new(Runtime {
                ledger,
                in_flight: HashMap::new(),
                borrowed_in_flight: HashMap::new(),
                member_borrowed_in_flight: HashMap::new(),
                placements: HashMap::new(),
                thread_tools: HashMap::new(),
                placements_swept_at: 0,
                persistence_failed: false,
            }),
            state_file,
            budget_window_seconds,
            turn_state: routing::TurnStateScope::new(),
            slot_freed: tokio::sync::Notify::new(),
            _state_lock: state_lock,
        }))
    }

    /// Replace the policy without restarting or disturbing in-flight requests.
    ///
    /// The ledger, budgets, recorded exhaustion and in-flight counts all carry
    /// over, because they are keyed by stable account and member identities.
    /// Requests already admitted finish under the snapshot they started with;
    /// new requests see the new policy at once. A removed member's key stops
    /// working for new requests, but their active streams are not cut: stop the
    /// router to revoke those.
    ///
    /// Refuses a policy that names a different ledger or budget window, and on
    /// any error keeps serving the previous policy unchanged. Performs disk IO.
    pub fn reload(&self, config: PoolConfig) -> anyhow::Result<()> {
        let snapshot = Snapshot::load(config)?;
        ensure!(
            snapshot.config.state_file == self.state_file,
            "Reload cannot change the pool ledger; restart instead"
        );
        ensure!(
            snapshot.config.budget_window_seconds == self.budget_window_seconds,
            "Reload cannot change the budget window; reconcile the ledger and restart"
        );
        *self.snapshot.write().map_err(|_| anyhow::anyhow!("Pool policy poisoned"))? =
            Arc::new(snapshot);
        Ok(())
    }

    /// Forget every recorded quota exhaustion and broken-account cooldown, so
    /// the next request tries each account again. Returns the accounts cleared.
    ///
    /// The router trusts the provider's reset time, which is wrong whenever an
    /// account recovers early: a redeemed banked reset, a goodwill reset, a plan
    /// change. This is the live alternative to restarting, which would cut every
    /// stream. If an account is in fact still unusable, the next request simply
    /// records it again. Budgets are untouched.
    pub fn forget_recorded_faults(&self) -> anyhow::Result<Vec<String>> {
        let mut runtime =
            self.runtime.lock().map_err(|_| anyhow::anyhow!("Pool state poisoned"))?;
        let mut cleared = Vec::new();
        for (id, usage) in &mut runtime.ledger.accounts {
            if usage.exhausted_until != 0
                || usage.unhealthy_until != 0
                || usage.consecutive_failures != 0
            {
                usage.exhausted_until = 0;
                usage.unhealthy_until = 0;
                usage.consecutive_failures = 0;
                cleared.push(id.clone());
            }
        }
        cleared.sort();
        if !cleared.is_empty() {
            self.persist(&mut runtime)?;
        }
        Ok(cleared)
    }

    fn snapshot(&self) -> anyhow::Result<Arc<Snapshot>> {
        Ok(self
            .snapshot
            .read()
            .map_err(|_| anyhow::anyhow!("Pool policy poisoned"))?
            .clone())
    }

    /// Authenticated POST-only Responses surface. No credential management or
    /// arbitrary upstream URL is exposed to borrowers.
    pub fn router(self: &Arc<Self>) -> Router {
        Router::new()
            .route("/v1/responses", post(handle_request))
            // Read-only and ledger-backed: asking never spends anyone's quota.
            .route("/v1/capacity", get(capacity::handle_capacity))
            .layer(DefaultBodyLimit::max(MAX_REQUEST_BYTES))
            .with_state(self.clone())
    }

    fn persist(&self, runtime: &mut Runtime) -> anyhow::Result<()> {
        ensure!(!runtime.persistence_failed, "Pool ledger unavailable");
        let result = atomic_json(&self.state_file, &runtime.ledger);
        if result.is_err() {
            runtime.persistence_failed = true;
        }
        result
    }

    /// Order the accounts a member may borrow from, best first.
    ///
    /// Scores each donor with Agent Harbor's selection policy from what real
    /// traffic last observed: capacity that would otherwise expire unused at a
    /// window reset ranks up, a freshly reset window ranks up, a near-cap account
    /// under load and a recently failing one rank down. Load is the number of
    /// live threads placed on the account, as Agent Harbor counts concurrent
    /// sessions, so new threads spread toward accounts with headroom. Ties,
    /// including donors with no telemetry yet, go to the fewest live threads,
    /// then the fewest borrowed requests this window, then policy order.
    fn rank_donors(
        snapshot: &Snapshot,
        runtime: &Runtime,
        member: &PoolMember,
        personal: Option<usize>,
        now: u64,
    ) -> Vec<usize> {
        let weights = ah_credentials::selection::PolicyWeights::default();
        let now_utc = i64::try_from(now)
            .ok()
            .and_then(|seconds| chrono::DateTime::from_timestamp(seconds, 0))
            .unwrap_or_default();
        let mut ranked: Vec<(usize, f64, u32, u64)> = snapshot
            .config
            .accounts
            .iter()
            .enumerate()
            .filter(|(index, account)| {
                Some(*index) != personal && account.shared_with.contains(&member.id)
            })
            .map(|(index, account)| {
                let recorded = usage(runtime, &account.id);
                let in_flight = runtime.in_flight.get(&account.id).copied().unwrap_or(0);
                let threads = live_threads(runtime, &account.id, None, now);
                let capacity = observed_capacity(recorded, threads.max(in_flight), now);
                let score = ah_credentials::selection::score_observed(&capacity, &weights, now_utc);
                (
                    index,
                    score,
                    threads,
                    recorded.map_or(0, |u| u.shared_requests),
                )
            })
            .collect();
        ranked.sort_by(|a, b| {
            b.1.total_cmp(&a.1).then(a.2.cmp(&b.2)).then(a.3.cmp(&b.3)).then(a.0.cmp(&b.0))
        });
        ranked.into_iter().map(|(index, ..)| index).collect()
    }

    /// Atomically reserve an attempt before contacting a holder. Charging before
    /// dispatch is conservative across crashes, disconnects and ambiguous failures.
    ///
    /// `thread` identifies the calling thread, when the client named one. A
    /// thread keeps the account it was placed on while that account can take
    /// it, because every move costs the provider-side prompt cache; it moves
    /// only when its account runs out, fails, or hits a limit. The member's own
    /// subscription still comes first whenever it is available.
    ///
    /// When nothing can take the request, the result says what stood in the
    /// way of each account considered. That lets the caller wait out a moment
    /// when every slot is busy, and refuse at once when a budget is spent or an
    /// account is used up, and it lets a refusal name the real limit.
    fn acquire(
        self: &Arc<Self>,
        snapshot: &Snapshot,
        member_index: usize,
        attempts: &Attempts<'_>,
        allow_borrow: bool,
        thread: Option<[u8; 32]>,
        now: u64,
    ) -> anyhow::Result<Admission> {
        let mut runtime =
            self.runtime.lock().map_err(|_| anyhow::anyhow!("Pool state poisoned"))?;
        ensure!(!runtime.persistence_failed, "Pool ledger unavailable");
        runtime.ledger.roll_window(now, self.budget_window_seconds);
        sweep_placements(&mut runtime, now);
        let config = &snapshot.config;
        let member = &config.members[member_index];
        let thread_key = thread.map(|hash| (member.id.clone(), hash));
        let personal = match &member.personal_account {
            Some(id) => Some(snapshot.account_index(id).context("Missing personal account")?),
            None => None,
        };
        let placed = thread_key
            .as_ref()
            .and_then(|key| runtime.placements.get(key))
            .map(|placement| placement.account_id.clone());
        let mut obstacles = Vec::new();
        // A busy/offline owner account is not evidence that its quota ran out.
        // Only a confirmed quota fault unlocks borrowing. A borrow-only member
        // has no personal tier at all, so the shared tier is reachable at once;
        // every other borrowing limit still applies to them unchanged.
        let candidates: Vec<usize> = match personal {
            Some(personal) if !is_exhausted(&runtime, &config.accounts[personal], now) => {
                vec![personal]
            }
            _ => {
                if let Some(personal) = personal {
                    obstacles.push(Obstacle::new(
                        &config.accounts[personal],
                        false,
                        Blocked::Exhausted,
                    ));
                }
                if !allow_borrow {
                    return Ok(Admission::Unavailable(obstacles));
                }
                let mut ranked = Self::rank_donors(snapshot, &runtime, member, personal, now);
                if let Some(position) = placed.as_ref().and_then(|id| {
                    ranked.iter().position(|&index| &config.accounts[index].id == id)
                }) {
                    let index = ranked.remove(position);
                    ranked.insert(0, index);
                }
                ranked
            }
        };
        for index in candidates {
            let account = &config.accounts[index];
            let borrowed = Some(index) != personal;
            let lending = Lending {
                member,
                borrowed,
                attempts,
                placed: placed.as_deref(),
            };
            if let Some(blocked) = Self::obstacle(&runtime, account, &lending, now) {
                obstacles.push(Obstacle::new(account, borrowed, blocked));
                continue;
            }
            if borrowed {
                *runtime.ledger.borrowers.entry(member.id.clone()).or_default() += 1;
                runtime.ledger.accounts.entry(account.id.clone()).or_default().shared_requests += 1;
            }
            self.persist(&mut runtime)?;
            *runtime.in_flight.entry(account.id.clone()).or_default() += 1;
            if borrowed {
                *runtime.borrowed_in_flight.entry(account.id.clone()).or_default() += 1;
                *runtime.member_borrowed_in_flight.entry(member.id.clone()).or_default() += 1;
            }
            if let Some(key) = thread_key {
                runtime.placements.insert(
                    key,
                    Placement {
                        account_id: account.id.clone(),
                        borrowed,
                        last_used: now,
                    },
                );
            }
            return Ok(Admission::Leased(Lease {
                pool: self.clone(),
                account_id: account.id.clone(),
                member_id: member.id.clone(),
                borrowed,
            }));
        }
        Ok(Admission::Unavailable(obstacles))
    }

    /// What stops `account` taking the request right now, if anything.
    ///
    /// Conditions that persist are checked before the ones a finishing call
    /// clears, so a request is never kept waiting for a slot on an account
    /// that would refuse it anyway once the slot came free.
    fn obstacle(
        runtime: &Runtime,
        account: &PoolAccount,
        lending: &Lending<'_>,
        now: u64,
    ) -> Option<Blocked> {
        if lending.attempts.tried.contains(&account.id) {
            return Some(Blocked::Tried);
        }
        if is_exhausted(runtime, account, now) {
            return Some(Blocked::Exhausted);
        }
        let member_limit = if lending.borrowed {
            Self::borrow_limit(runtime, lending.member)
        } else {
            None
        };
        // A donor whose holder could not be reached, by this request or, during
        // its cooldown, by an earlier one, and that nobody has reached since.
        // Unlike a rejected login, that tends to clear by itself, so it is
        // waited out rather than refused (see `forward`); a probing request
        // tries it again despite the cooldown. Once any request gets through,
        // the others waiting stop treating the holder as down and take its
        // next free slot as soon as it frees, instead of their next probe.
        let recorded = usage(runtime, &account.id);
        let last_seen_unreachable = recorded
            .and_then(|u| u.observed.as_ref())
            .is_some_and(|o| o.outcome == UNREACHABLE);
        let holder_down = lending.borrowed
            && last_seen_unreachable
            && (lending.attempts.unreachable.contains(&account.id)
                || recorded.is_some_and(|u| u.unhealthy_until > now));
        if lending.borrowed {
            // A donor that recently looked broken sits out its cooldown. The
            // member's own account is always tried: they should see its real
            // error, and see it recover the moment it does.
            if !holder_down && recorded.is_some_and(|u| u.unhealthy_until > now) {
                return Some(Blocked::CoolingDown);
            }
            if let Some(limit @ (BorrowLimit::Requests { .. } | BorrowLimit::Tokens { .. })) =
                member_limit
            {
                return Some(Blocked::MemberLimit(limit));
            }
            if !account.shared_with.contains(&lending.member.id) {
                return Some(Blocked::NotShared);
            }
            let served = recorded.map_or(0, |u| u.shared_requests);
            let served_tokens = recorded.map_or(0, |u| u.shared_tokens);
            if account.max_shared_requests.is_some_and(|cap| served >= cap)
                || account.max_shared_tokens.is_some_and(|cap| served_tokens >= cap)
            {
                return Some(Blocked::SharingBudget);
            }
            let already_here = lending.placed == Some(account.id.as_str());
            if let Some(cap) = account.max_shared_threads.filter(|&cap| {
                !already_here && live_threads(runtime, &account.id, Some(true), now) >= cap
            }) {
                return Some(Blocked::ThreadCap { cap });
            }
            // Checked after every limit that persists, so a request is never
            // kept waiting for a holder that would refuse it anyway.
            if holder_down && !lending.attempts.probe {
                return Some(Blocked::Unreachable);
            }
        }
        if let Some(limit @ BorrowLimit::Concurrent { .. }) = member_limit {
            return Some(Blocked::MemberLimit(limit));
        }
        let active = runtime.in_flight.get(&account.id).copied().unwrap_or(0);
        if active >= account.max_concurrent_requests {
            return Some(Blocked::AccountFull {
                slots: account.max_concurrent_requests,
            });
        }
        let lending_slots = account.max_concurrent_requests - account.owner_reserved_slots;
        if lending.borrowed
            && runtime.borrowed_in_flight.get(&account.id).copied().unwrap_or(0) >= lending_slots
        {
            return Some(Blocked::BorrowerSlotsFull {
                slots: lending_slots,
            });
        }
        None
    }

    /// The member-level limit that stops this member borrowing right now, if
    /// any. Independent of which donor would serve, and ordered so a spent
    /// budget is reported ahead of calls in flight.
    fn borrow_limit(runtime: &Runtime, member: &PoolMember) -> Option<BorrowLimit> {
        let requests = runtime.ledger.borrowers.get(&member.id).copied().unwrap_or(0);
        let tokens = runtime.ledger.borrowed_tokens.get(&member.id).copied().unwrap_or(0);
        let active = runtime.member_borrowed_in_flight.get(&member.id).copied().unwrap_or(0);
        if let Some(cap) = member.max_borrowed_requests.filter(|cap| requests >= *cap) {
            return Some(BorrowLimit::Requests { cap });
        }
        if let Some(cap) = member.max_borrowed_tokens.filter(|cap| tokens >= *cap) {
            return Some(BorrowLimit::Tokens { cap });
        }
        member
            .max_concurrent_borrowed
            .filter(|cap| active >= *cap)
            .map(|cap| BorrowLimit::Concurrent { cap })
    }

    /// Charge a finished reply's usage to the budgets it was drawn from, and
    /// append it to the usage log that subscription sizing reads.
    fn charge(&self, lease: &LeaseRecord, usage: metering::ReplyUsage) -> anyhow::Result<()> {
        let snapshot = self.snapshot()?;
        let weights = snapshot.config.usage_weights;
        let weighted = usage.weighted(weights.cached_input, weights.output);
        let now = now_seconds()?;
        {
            let mut runtime =
                self.runtime.lock().map_err(|_| anyhow::anyhow!("Pool state poisoned"))?;
            runtime.ledger.roll_window(now, self.budget_window_seconds);
            if lease.borrowed {
                *runtime.ledger.borrowed_tokens.entry(lease.member_id.clone()).or_default() +=
                    weighted;
                runtime
                    .ledger
                    .accounts
                    .entry(lease.account_id.clone())
                    .or_default()
                    .shared_tokens += weighted;
                if !runtime.persistence_failed {
                    let _ = self.persist(&mut runtime);
                }
            }
        }
        self.append_usage(lease, usage, weighted, now)
    }

    /// Record the outcome of a real request against an account.
    ///
    /// Always writes through. Deferring healthy observations to the next
    /// admission's persist made `status` report a stale outcome for as long as
    /// the pool was idle, which is exactly when an operator looks at it: an
    /// account that had recovered still read as exhausted. Admission already
    /// writes this same small file once per request, so the extra write costs
    /// little next to reporting the wrong state.
    fn record_observation(
        &self,
        account_id: &str,
        outcome: &str,
        headers: &HeaderMap,
        health: Health,
    ) -> anyhow::Result<()> {
        // Percentages may be fractional; the ledger keeps whole numbers, which
        // is all an operator reading remaining capacity needs.
        let number = |name: &str| -> Option<u64> {
            let value: f64 = headers.get(name)?.to_str().ok()?.trim().parse().ok()?;
            (value.is_finite() && value >= 0.0).then(|| value.round() as u64)
        };
        let now = now_seconds()?;
        let observation = AccountObservation {
            at: now,
            outcome: outcome.to_owned(),
            primary_used_percent: number("x-codex-primary-used-percent"),
            secondary_used_percent: number("x-codex-secondary-used-percent"),
            primary_reset_after_seconds: number("x-codex-primary-reset-after-seconds"),
            primary_window_minutes: number("x-codex-primary-window-minutes"),
        };
        let mut runtime =
            self.runtime.lock().map_err(|_| anyhow::anyhow!("Pool state poisoned"))?;
        let usage = runtime.ledger.accounts.entry(account_id.to_owned()).or_default();
        usage.observed = Some(observation);
        match health {
            Health::Healthy => {
                usage.consecutive_failures = 0;
                usage.unhealthy_until = 0;
            }
            Health::Broken => {
                usage.consecutive_failures = usage.consecutive_failures.saturating_add(1);
                usage.unhealthy_until =
                    now.saturating_add(broken_cooldown_seconds(usage.consecutive_failures));
            }
            Health::Unchanged => {}
        }
        if !runtime.persistence_failed {
            // A recording failure must not turn a served request into an error.
            let _ = self.persist(&mut runtime);
        }
        Ok(())
    }

    fn mark_exhausted(&self, account_id: &str, until: u64) -> anyhow::Result<()> {
        let mut runtime =
            self.runtime.lock().map_err(|_| anyhow::anyhow!("Pool state poisoned"))?;
        let usage = runtime.ledger.accounts.entry(account_id.to_owned()).or_default();
        usage.exhausted_until = usage.exhausted_until.max(until);
        self.persist(&mut runtime)
    }
}

/// Whether an account's recorded quota exhaustion is still in force.
fn is_exhausted(runtime: &Runtime, account: &PoolAccount, now: u64) -> bool {
    usage(runtime, &account.id).is_some_and(|u| u.exhausted_until > now)
}

/// The request-specific context of one admission check.
struct Lending<'a> {
    member: &'a PoolMember,
    /// Someone else's account, as opposed to the member's own subscription.
    borrowed: bool,
    /// What this request already found out about accounts.
    attempts: &'a Attempts<'a>,
    /// The account the calling thread is placed on, if any.
    placed: Option<&'a str>,
}

/// What one request already found out about accounts, for its next
/// admission check.
struct Attempts<'a> {
    /// Accounts this request tried and found unusable.
    tried: &'a HashSet<String>,
    /// Donors whose holders this request could not reach.
    unreachable: &'a HashSet<String>,
    /// Try unreachable donors even during their cooldown: the request has
    /// waited a probe interval for them.
    probe: bool,
}

/// The observation outcome recorded when an account's holder cannot be reached.
const UNREACHABLE: &str = "unreachable";

/// The outcome of one admission check.
enum Admission {
    Leased(Lease),
    /// Nothing can take the request right now: what stood in the way of each
    /// account considered, in the order they were considered.
    Unavailable(Vec<Obstacle>),
}

/// Why one account could not take a request.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Obstacle {
    account_id: String,
    /// Someone else's account, as opposed to the member's own subscription.
    borrowed: bool,
    blocked: Blocked,
}

impl Obstacle {
    fn new(account: &PoolAccount, borrowed: bool, blocked: Blocked) -> Self {
        Self {
            account_id: account.id.clone(),
            borrowed,
            blocked,
        }
    }
}

/// What stopped one account taking a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Blocked {
    /// This request already tried the account and found it unusable.
    Tried,
    /// The account's quota ran out and has not reset.
    Exhausted,
    /// A donor that recently looked broken, sitting out its cooldown.
    CoolingDown,
    /// A donor whose holder could not be reached. Waited out: it is usually a
    /// passing network problem between this router and that holder.
    Unreachable,
    /// A limit on how much this member may borrow.
    MemberLimit(BorrowLimit),
    /// The account does not share with this member.
    NotShared,
    /// The account's sharing budget for this window is spent.
    SharingBudget,
    /// The account already serves as many borrowed threads as it allows.
    ThreadCap { cap: u32 },
    /// Every one of the account's slots is in use.
    AccountFull { slots: u32 },
    /// Every slot the account lends to borrowers is in use.
    BorrowerSlotsFull { slots: u32 },
}

impl Blocked {
    /// Whether a call finishing can clear this, which is what makes waiting
    /// worthwhile. A limit of zero never clears, so it is not waited on.
    fn clears_when_a_call_finishes(self) -> bool {
        match self {
            Self::AccountFull { slots } | Self::BorrowerSlotsFull { slots } => slots > 0,
            Self::MemberLimit(BorrowLimit::Concurrent { cap }) => cap > 0,
            _ => false,
        }
    }

    /// Whether a request should wait instead of being refused: a slot may
    /// free up, or an unreachable holder may come back.
    fn worth_waiting_for(self) -> bool {
        self == Self::Unreachable || self.clears_when_a_call_finishes()
    }

    /// A short label for the operator's log, where account names may appear.
    fn label(self) -> String {
        match self {
            Self::Tried => "tried".to_owned(),
            Self::Exhausted => "used up".to_owned(),
            Self::CoolingDown => "cooling down".to_owned(),
            Self::Unreachable => "holder unreachable".to_owned(),
            Self::MemberLimit(BorrowLimit::Requests { cap }) => {
                format!("member request budget {cap} spent")
            }
            Self::MemberLimit(BorrowLimit::Tokens { cap }) => {
                format!("member token budget {} spent", token_label(cap))
            }
            Self::MemberLimit(BorrowLimit::Concurrent { cap }) => {
                format!("member has {cap} borrowed calls in flight")
            }
            Self::NotShared => "not shared".to_owned(),
            Self::SharingBudget => "sharing budget spent".to_owned(),
            Self::ThreadCap { cap } => format!("{cap} borrowed threads placed"),
            Self::AccountFull { slots } => format!("all {slots} slots busy"),
            Self::BorrowerSlotsFull { slots } => format!("all {slots} lending slots busy"),
        }
    }
}

/// A limit on one member's borrowing, whichever donor would serve.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BorrowLimit {
    Requests { cap: u64 },
    Tokens { cap: u64 },
    Concurrent { cap: u32 },
}

impl BorrowLimit {
    /// The limit in the member's own terms.
    fn describe(self, window_seconds: u64) -> String {
        match self {
            Self::Requests { cap } => format!(
                "your budget of {cap} borrowed requests per {} is spent",
                window_label(window_seconds)
            ),
            Self::Tokens { cap } => format!(
                "your budget of {} weighted tokens per {} is spent",
                token_label(cap),
                window_label(window_seconds)
            ),
            Self::Concurrent { cap } => {
                format!("you already have {cap} borrowed calls in flight, the most allowed")
            }
        }
    }
}

/// Account-by-account obstacles for the operator's log.
fn obstacle_summary(obstacles: &[Obstacle]) -> String {
    if obstacles.is_empty() {
        return "no account considered".to_owned();
    }
    obstacles
        .iter()
        .map(|obstacle| format!("{}: {}", obstacle.account_id, obstacle.blocked.label()))
        .collect::<Vec<_>>()
        .join("; ")
}

/// Why no account could take a request, in the member's terms.
///
/// Names no account: a member sees the accounts shared with them only in
/// aggregate (see `capacity`). `waited` is how long the request was held for a
/// free slot first.
fn refusal_message(obstacles: &[Obstacle], window_seconds: u64, waited: Duration) -> String {
    let mut reasons = Vec::new();
    if let Some(own) = obstacles.iter().find(|obstacle| !obstacle.borrowed) {
        reasons.push(match own.blocked {
            Blocked::AccountFull { slots } => {
                format!("your own subscription already has all {slots} of its calls in flight")
            }
            Blocked::Tried | Blocked::Exhausted => "your own subscription has run out".to_owned(),
            _ => "your own subscription is unavailable".to_owned(),
        });
    }
    let shared: Vec<Blocked> = obstacles
        .iter()
        .filter(|obstacle| obstacle.borrowed)
        .map(|obstacle| obstacle.blocked)
        .collect();
    let member_limit = shared.iter().find_map(|blocked| match blocked {
        Blocked::MemberLimit(limit) => Some(*limit),
        _ => None,
    });
    if let Some(limit) = member_limit {
        reasons.push(limit.describe(window_seconds));
    } else if !shared.is_empty() {
        const STATES: [&str; 7] = [
            "busy, with every lending slot in use",
            "used up",
            "sitting out a cooldown after failing",
            "out of sharing budget for this window",
            "at its limit of borrowed threads",
            "unavailable",
            "offline, its holder not reachable",
        ];
        let mut counts = [0_usize; 7];
        for blocked in &shared {
            counts[match blocked {
                Blocked::AccountFull { .. } | Blocked::BorrowerSlotsFull { .. } => 0,
                Blocked::Tried | Blocked::Exhausted => 1,
                Blocked::CoolingDown => 2,
                Blocked::SharingBudget => 3,
                Blocked::ThreadCap { .. } => 4,
                Blocked::MemberLimit(_) | Blocked::NotShared => 5,
                Blocked::Unreachable => 6,
            }] += 1;
        }
        if shared.len() == 1 {
            let state =
                counts.iter().position(|&count| count > 0).map_or("unavailable", |i| STATES[i]);
            reasons.push(format!("the account shared with you is {state}"));
        } else {
            let states: Vec<String> = counts
                .iter()
                .zip(STATES)
                .filter(|(count, _)| **count > 0)
                .map(|(count, state)| {
                    format!("{count} {} {state}", if *count == 1 { "is" } else { "are" })
                })
                .collect();
            reasons.push(format!(
                "of the {} accounts shared with you, {}",
                shared.len(),
                states.join(", ")
            ));
        }
    }
    if reasons.is_empty() {
        reasons.push("no account is shared with you".to_owned());
    }
    let mut message = format!(
        "No account can take this request right now: {}.",
        reasons.join("; ")
    );
    if obstacles.iter().any(|obstacle| obstacle.blocked.worth_waiting_for()) {
        let slot_awaited = obstacles.iter().any(|o| o.blocked.clears_when_a_call_finishes());
        let awaited = if slot_awaited {
            "a slot to free up"
        } else {
            "the shared account to come back"
        };
        // A wait for an unreachable holder runs to half an hour, which reads
        // better in minutes.
        match waited.as_secs() {
            0 => {}
            1 => message.push_str(&format!(" The pool waited 1 second for {awaited}.")),
            seconds @ 2..300 => message.push_str(&format!(
                " The pool waited {seconds} seconds for {awaited}."
            )),
            seconds => message.push_str(&format!(
                " The pool waited {} minutes for {awaited}.",
                seconds / 60
            )),
        }
        message.push_str(if slot_awaited {
            " Try again in a moment."
        } else {
            " Try again once it is back online."
        });
    } else if matches!(
        member_limit,
        Some(BorrowLimit::Requests { .. } | BorrowLimit::Tokens { .. })
    ) {
        message.push_str(" It resets with the budget window.");
    }
    message
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

struct Lease {
    pool: Arc<CredentialPool>,
    /// Identity rather than position, so a reload that reorders or removes
    /// accounts cannot release the wrong account's slot.
    account_id: String,
    member_id: String,
    borrowed: bool,
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Ok(mut runtime) = self.pool.runtime.lock() {
            if let Some(count) = runtime.in_flight.get_mut(&self.account_id) {
                *count = count.saturating_sub(1);
            }
            if self.borrowed {
                if let Some(count) = runtime.borrowed_in_flight.get_mut(&self.account_id) {
                    *count = count.saturating_sub(1);
                }
                if let Some(count) = runtime.member_borrowed_in_flight.get_mut(&self.member_id) {
                    *count = count.saturating_sub(1);
                }
            }
        }
        // A slot is free: let requests waiting for one re-check at once.
        self.pool.slot_freed.notify_waiters();
    }
}

/// What a served call is charged to and logged as. Settings, never content.
#[derive(Clone)]
struct LeaseRecord {
    account_id: String,
    member_id: String,
    borrowed: bool,
    thread: Option<[u8; 32]>,
    model: Option<String>,
    effort: Option<String>,
    service_tier: Option<String>,
    /// The account's primary-window usage as reported when this reply began,
    /// which lets sizing relate tokens to a share of a subscription.
    primary_used_percent: Option<f64>,
    primary_window_minutes: Option<u64>,
    /// Codex's request kind, such as `turn` or `compaction`.
    request_kind: Option<String>,
    /// Whether the pool restored the thread's tools into this compaction.
    tools_restored: bool,
    /// How long the request waited for a free slot before it was admitted.
    waited_ms: u64,
    /// Provider overload failures waited out on this account before this reply.
    overload_retries: u32,
}

/// One line of the usage log.
#[derive(Serialize)]
struct UsageLine<'a> {
    at: u64,
    member: &'a str,
    account: &'a str,
    borrowed: bool,
    /// First 16 hex characters of the thread's hashed session ID.
    #[serde(skip_serializing_if = "Option::is_none")]
    thread: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    effort: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    service_tier: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    primary_used_percent: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    primary_window_minutes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    request_kind: Option<&'a str>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    tools_restored: bool,
    /// Milliseconds the request waited for a free slot, when it waited.
    #[serde(skip_serializing_if = "is_zero_u64")]
    admission_wait_ms: u64,
    /// Provider overloads waited out before this reply, when there were any.
    #[serde(skip_serializing_if = "is_zero_u32")]
    overload_retries: u32,
    input_tokens: u64,
    cached_input_tokens: u64,
    output_tokens: u64,
    reasoning_output_tokens: u64,
    weighted_tokens: u64,
}

impl CredentialPool {
    /// Directory of daily usage logs, beside the ledger in the private state directory.
    fn usage_dir(&self) -> PathBuf {
        self.state_file.with_file_name("usage")
    }

    fn append_usage(
        &self,
        lease: &LeaseRecord,
        usage: metering::ReplyUsage,
        weighted: u64,
        now: u64,
    ) -> anyhow::Result<()> {
        use std::io::Write as _;
        let day = i64::try_from(now)
            .ok()
            .and_then(|seconds| chrono::DateTime::from_timestamp(seconds, 0))
            .context("Clock out of range")?
            .format("%Y-%m-%d");
        let directory = self.usage_dir();
        if !directory.exists() {
            std::fs::create_dir(&directory).or_else(|error| {
                if error.kind() == std::io::ErrorKind::AlreadyExists {
                    Ok(())
                } else {
                    Err(error)
                }
            })?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))?;
            }
        }
        let line = UsageLine {
            at: now,
            member: &lease.member_id,
            account: &lease.account_id,
            borrowed: lease.borrowed,
            thread: lease
                .thread
                .map(|hash| hash[..8].iter().map(|byte| format!("{byte:02x}")).collect()),
            model: lease.model.as_deref(),
            effort: lease.effort.as_deref(),
            service_tier: lease.service_tier.as_deref(),
            primary_used_percent: lease.primary_used_percent,
            primary_window_minutes: lease.primary_window_minutes,
            request_kind: lease.request_kind.as_deref(),
            tools_restored: lease.tools_restored,
            admission_wait_ms: lease.waited_ms,
            overload_retries: lease.overload_retries,
            input_tokens: usage.input,
            cached_input_tokens: usage.cached_input,
            output_tokens: usage.output,
            reasoning_output_tokens: usage.reasoning_output,
            weighted_tokens: weighted,
        };
        let mut options = std::fs::OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(directory.join(format!("{day}.jsonl")))?;
        let mut bytes = serde_json::to_vec(&line)?;
        bytes.push(b'\n');
        file.write_all(&bytes)?;
        Ok(())
    }
}

struct LeasedStream {
    inner: stream_start::ByteStream,
    // Keep admission until EOF, timeout, or downstream cancellation, not just headers.
    lease: Lease,
    record: LeaseRecord,
    meter: metering::UsageMeter,
}

impl Stream for LeasedStream {
    type Item = Result<Bytes, reqwest::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let polled = self.inner.as_mut().poll_next(cx);
        if let Poll::Ready(Some(Ok(chunk))) = &polled {
            if let Some(usage) = self.meter.observe(chunk) {
                // Charging writes the ledger and the usage log; keep that disk
                // IO off the task relaying the stream.
                let pool = self.lease.pool.clone();
                let record = self.record.clone();
                tokio::task::spawn_blocking(move || {
                    if let Err(error) = pool.charge(&record, usage) {
                        tracing::warn!(%error, "Credential pool could not record reply usage");
                    }
                });
            }
        }
        polled
    }
}

fn now_seconds() -> anyhow::Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

fn failure(status: StatusCode, code: &str) -> Response {
    failure_body(
        status,
        serde_json::json!({"type": "credential_pool_error", "code": code}),
    )
}

/// A refusal the borrower can act on. Codex shows the error body to the user,
/// so the message says what happened in their terms.
fn explained_failure(status: StatusCode, code: &str, message: &str) -> Response {
    failure_body(
        status,
        serde_json::json!({"type": "credential_pool_error", "code": code, "message": message}),
    )
}

fn failure_body(status: StatusCode, error: serde_json::Value) -> Response {
    let mut response = (status, axum::Json(serde_json::json!({"error": error}))).into_response();
    response
        .headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    response
}

/// Only explicit account-quota errors enable spending a colleague's allowance.
/// Generic 429 overload, auth errors, timeouts and 5xx never trigger borrowing.
fn quota_reset(
    status: StatusCode,
    headers: &HeaderMap,
    body: &[u8],
    now: u64,
    probe: u64,
) -> Option<u64> {
    if status != StatusCode::TOO_MANY_REQUESTS {
        return None;
    }
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    let error = value.get("error")?;
    let is_quota = ["type", "code"]
        .iter()
        .any(|field| error.get(field).and_then(|v| v.as_str()) == Some("usage_limit_reached"));
    if !is_quota {
        return None;
    }
    let reset = error.get("resets_at").and_then(|v| v.as_u64()).filter(|t| *t > now);
    let retry = headers
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|s| *s > 0)
        .map(|s| now.saturating_add(s));
    Some(reset.or(retry).unwrap_or_else(|| now.saturating_add(probe)))
}

async fn handle_request(State(pool): State<Arc<CredentialPool>>, request: Request) -> Response {
    // Check the key before reading the body, so only members can make the
    // router buffer a request. `forward` authenticates again against the
    // policy it pins; a reload in between only turns this into a refusal.
    match pool.snapshot() {
        Ok(snapshot) if snapshot.authenticate(request.headers()).is_some() => {}
        Ok(_) => return failure(StatusCode::UNAUTHORIZED, "invalid_pool_key"),
        Err(_) => return failure(StatusCode::SERVICE_UNAVAILABLE, "pool_unavailable"),
    }
    let (headers, body) = match buffer_body(request).await {
        Ok(parts) => parts,
        Err(refusal) => return refusal,
    };
    match forward(pool, headers, body).await {
        Ok(response) => response,
        // Never expose URLs, request bodies, access keys or provider diagnostics.
        Err(_) => failure(StatusCode::SERVICE_UNAVAILABLE, "pool_unavailable"),
    }
}

/// Buffer an authenticated caller's request body, up to [`MAX_REQUEST_BYTES`].
///
/// Shared by the router and its holders, which must both check the caller's
/// key before calling this: the cap is large enough that buffering bodies for
/// anyone who can reach the port would let them hold that much memory per
/// connection. A body that declares a length over the cap is refused without
/// reading any of it; one that streams past the cap without declaring its
/// length is refused as soon as it crosses. The route's [`DefaultBodyLimit`]
/// layer sets the limit applied while reading.
async fn buffer_body(request: Request) -> Result<(HeaderMap, Bytes), Response> {
    let declared_bytes = request
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if declared_bytes.is_some_and(|bytes| bytes > MAX_REQUEST_BYTES as u64) {
        return Err(refused_body(StatusCode::PAYLOAD_TOO_LARGE, declared_bytes));
    }
    let headers = request.headers().clone();
    match Bytes::from_request(request, &()).await {
        Ok(body) => Ok((headers, body)),
        Err(rejection) => Err(refused_body(rejection.status(), declared_bytes)),
    }
}

/// Answer a body the pool would not buffer, and leave a trace of it.
///
/// Without this the router log shows nothing while the client reports a bare
/// "length limit exceeded". Only sizes are logged, never the body or the key.
fn refused_body(status: StatusCode, declared_bytes: Option<u64>) -> Response {
    tracing::warn!(
        status = status.as_u16(),
        declared_bytes = ?declared_bytes,
        limit_bytes = MAX_REQUEST_BYTES,
        "Credential pool refused a request body"
    );
    let code = if status == StatusCode::PAYLOAD_TOO_LARGE {
        "request_too_large"
    } else {
        "unreadable_request_body"
    };
    failure(status, code)
}

/// How one account attempt ended, after waiting out any provider overloads.
enum Attempt {
    /// Response headers arrived with a success status and the reply did not
    /// fail for load before its output began; stream the body.
    Served(Served),
    /// A structured `usage_limit_reached`, with when the account recovers.
    Exhausted { until: u64, headers: HeaderMap },
    /// The account itself failed: a dead login (401/403) or an unreachable
    /// holder (`status` absent). Says nothing against the request.
    Broken {
        status: Option<StatusCode>,
        headers: HeaderMap,
    },
    /// Any other refusal. It may well be the request's fault, so it neither
    /// marks the account unhealthy nor justifies trying another account.
    Rejected {
        status: StatusCode,
        headers: HeaderMap,
    },
}

/// A reply the pool is relaying.
struct Served {
    status: StatusCode,
    headers: HeaderMap,
    /// The reply, including any opening already read.
    body: stream_start::ByteStream,
    /// Provider overloads waited out on this account first, whether refused
    /// outright or failed inside the stream before any output.
    overload_retries: u32,
}

/// Send one request to one account's holder, waiting out provider overloads.
///
/// Overload detection is Agent Harbor's own [`crate::proxy::overload_retry_wait`],
/// so the pool and the proxy agree on what counts as a transient capacity
/// problem as opposed to a per-account quota. A reply that starts and then
/// fails for load before any output is waited out the same way; see
/// `stream_start`. Resending is safe: the attempt that was refused produced no
/// model output, so no local tool ran on its behalf, and nothing has been
/// streamed to the client yet.
async fn attempt(
    pool: &CredentialPool,
    snapshot: &Snapshot,
    index: usize,
    body: &Bytes,
    client_headers: &HeaderMap,
    borrowed: bool,
) -> anyhow::Result<Attempt> {
    let account = &snapshot.config.accounts[index];
    let deadline = tokio::time::Instant::now() + OVERLOAD_RETRY_BUDGET;
    let mut overload_retries = 0;
    // Cache routing travels with the call; see `routing`. A turn-state token
    // is presented only to the account that issued it.
    let mut routing_headers = routing::forwarded_headers(client_headers, borrowed);
    if let Some(token) = pool.turn_state.unwrap(&account.id, client_headers) {
        routing_headers.insert(routing::TURN_STATE, token);
    }
    loop {
        let mut request = pool
            .client
            .post(&account.responses_url)
            .timeout(Duration::from_secs(snapshot.config.request_timeout_seconds))
            .header("authorization", snapshot.holder_tokens[index].clone())
            .header("content-type", "application/json")
            .headers(routing_headers.clone())
            .body(body.clone());
        // Explicit allowlist: do not forward cookies, provider auth/account IDs,
        // proxy credentials or arbitrary routing overrides from borrowers.
        for name in ["accept", "openai-beta"] {
            if let Some(value) = client_headers.get(name) {
                request = request.header(name, value);
            }
        }
        let response = match request.send().await {
            Ok(response) => response,
            Err(_) => {
                return Ok(Attempt::Broken {
                    status: None,
                    headers: HeaderMap::new(),
                });
            }
        };
        let status = response.status();
        let headers = response.headers().clone();
        if status.is_success() {
            let body: stream_start::ByteStream = Box::pin(response.bytes_stream());
            if !stream_start::is_event_stream(&headers) {
                return Ok(Attempt::Served(Served {
                    status,
                    headers,
                    body,
                    overload_retries,
                }));
            }
            // Read far enough to see whether the provider is failing this
            // reply for load before relaying any of it.
            let opening = stream_start::read_opening(body, stream_start::OPENING_WINDOW).await;
            if opening.verdict == stream_start::Verdict::Overloaded {
                overload_retries += 1;
                let wait = stream_start::overload_wait(overload_retries);
                if overload_retries <= OVERLOAD_RETRY_MAX_ATTEMPTS
                    && tokio::time::Instant::now() + wait <= deadline
                {
                    tracing::info!(
                        account = %account.id,
                        attempt = overload_retries,
                        wait_ms = millis(wait),
                        "Provider failed a reply for load before any output; retrying the same account"
                    );
                    // Dropping the reply closes it upstream. Nothing of it
                    // reached the client.
                    drop(opening);
                    tokio::time::sleep(wait).await;
                    continue;
                }
                tracing::warn!(
                    account = %account.id,
                    attempts = overload_retries,
                    "Provider kept failing replies for load; relaying its failure"
                );
            }
            return Ok(Attempt::Served(Served {
                status,
                headers,
                body: opening.body,
                overload_retries,
            }));
        }
        let error_body = bounded_response(response).await?;
        if let Some(until) = quota_reset(
            status,
            &headers,
            &error_body,
            now_seconds()?,
            snapshot.config.quota_probe_seconds,
        ) {
            return Ok(Attempt::Exhausted { until, headers });
        }
        if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
            return Ok(Attempt::Broken {
                status: Some(status),
                headers,
            });
        }
        let retry_after = headers
            .get("retry-after")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse::<u64>().ok())
            .map(Duration::from_secs);
        let wait = crate::proxy::overload_retry_wait(
            status.as_u16(),
            &String::from_utf8_lossy(&error_body),
            retry_after,
        );
        if let Some(wait) = wait {
            overload_retries += 1;
            if overload_retries <= OVERLOAD_RETRY_MAX_ATTEMPTS
                && tokio::time::Instant::now() + wait <= deadline
            {
                tracing::info!(
                    account = %account.id,
                    status = status.as_u16(),
                    wait_ms = millis(wait),
                    "Waiting out a provider overload before retrying the same account"
                );
                tokio::time::sleep(wait).await;
                continue;
            }
        }
        return Ok(Attempt::Rejected { status, headers });
    }
}

/// Sanitized refusal for the client. A redirect is never followed, nor is its
/// Location exposed, so holder and provider diagnostics stay private.
fn rejected_response(status: StatusCode, upstream: &HeaderMap) -> Response {
    let status = if status.is_redirection() {
        StatusCode::BAD_GATEWAY
    } else {
        status
    };
    let mut downstream = failure(status, "holder_rejected_request");
    if let Some(value) = upstream.get("retry-after") {
        downstream.headers_mut().insert("retry-after", value.clone());
    }
    downstream
}

async fn forward(
    pool: Arc<CredentialPool>,
    headers: HeaderMap,
    body: Bytes,
) -> anyhow::Result<Response> {
    // Pin one policy for the whole request, so a reload mid-request cannot
    // change which accounts, holders or keys it uses.
    let snapshot = pool.snapshot()?;
    let Some(member) = snapshot.authenticate(&headers) else {
        return Ok(failure(StatusCode::UNAUTHORIZED, "invalid_pool_key"));
    };
    let value: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => return Ok(failure(StatusCode::BAD_REQUEST, "invalid_json")),
    };
    let Some(model) = value.get("model").and_then(|v| v.as_str()) else {
        return Ok(failure(StatusCode::BAD_REQUEST, "model_required"));
    };
    if !snapshot.config.models.iter().any(|m| m == model) {
        return Ok(failure(StatusCode::BAD_REQUEST, "model_not_allowed"));
    }
    if value
        .get("background")
        .is_some_and(|v| v != &serde_json::Value::Bool(false) && !v.is_null())
    {
        return Ok(failure(
            StatusCode::BAD_REQUEST,
            "background_requests_not_supported",
        ));
    }
    // Ordinary calls leave their thread's tool definitions with the pool, and
    // a compaction request gets them back so the provider can reuse the
    // thread's cached prefix. See `compaction`.
    let request_kind = compaction::request_kind(&headers, &value);
    let (value, body, tools_restored) = pool.keep_compaction_cached(
        &snapshot.config.members[member].id,
        &headers,
        request_kind.as_deref(),
        value,
        body,
    )?;
    if tools_restored {
        tracing::info!(member = %snapshot.config.members[member].id, "Credential pool restored a thread's tools for its compaction");
    }
    // A previous_response_id names account-side state. Never move that reference
    // to a colleague's account and claim to have preserved the conversation.
    // Computed once per request: why this conversation could not move to a
    // colleague's account, if anything. Only field and item type names.
    let blocker = request_policy::shared_request_blocker(&value);
    let portable = blocker.is_none();
    let member_id = snapshot.config.members[member].id.clone();
    // The thread keeps its account between calls; see `acquire`.
    let thread = thread_hash(&headers, &value);
    // Recorded with each reply's usage, for sizing subscriptions later.
    let setting = |pointer: &str| {
        value
            .pointer(pointer)
            .and_then(serde_json::Value::as_str)
            .filter(|text| text.len() <= 64)
            .map(str::to_owned)
    };
    let (model_setting, effort_setting, tier_setting) = (
        setting("/model"),
        setting("/reasoning/effort"),
        setting("/service_tier"),
    );
    // Prepared once: the same conversation with the originating account's item
    // IDs removed. Only a borrowed attempt uses it, so requests served by the
    // caller's own account are still forwarded byte-for-byte.
    let shared_body = portable
        .then(|| request_policy::borrowed_request_body(&value))
        .flatten()
        .map(Bytes::from);
    let mut attempted = HashSet::new();
    // Donors this request could not reach, and how often it has probed them.
    let mut unreachable = HashSet::new();
    let mut probe = false;
    let mut probes = 0_usize;
    // One wait budget for the whole request, however many accounts it tries,
    // counted on the clock from the moment the request first had to wait. That
    // includes attempts on a holder that then turns out to be unreachable, each
    // of which can take as long as the connect timeout: counting only the pauses
    // between them stretched a three-minute wait to five minutes and twenty
    // seconds on 2026-09-17.
    let admission_wait = Duration::from_secs(snapshot.config.admission_wait_seconds);
    let unreachable_wait = admission_wait.max(Duration::from_secs(
        snapshot.config.unreachable_wait_seconds,
    ));
    let mut held_since: Option<tokio::time::Instant> = None;
    let waited = |held_since: Option<tokio::time::Instant>| {
        held_since.map_or(Duration::ZERO, |since| since.elapsed())
    };
    // Once a request has waited for an unreachable holder it keeps the longer
    // budget, so a holder that comes back with its slots taken is still waited
    // for rather than refused on the spot.
    let mut awaiting_holder = false;
    loop {
        let lease = loop {
            // Register for a slot release before checking, so a call that
            // finishes between the check and the wait still wakes this one.
            let freed = pool.slot_freed.notified();
            tokio::pin!(freed);
            freed.as_mut().enable();
            let admission_pool = pool.clone();
            let admission_snapshot = snapshot.clone();
            let attempted_copy = attempted.clone();
            let unreachable_copy = unreachable.clone();
            let probing = std::mem::take(&mut probe);
            let admission = tokio::task::spawn_blocking(move || {
                admission_pool.acquire(
                    &admission_snapshot,
                    member,
                    &Attempts {
                        tried: &attempted_copy,
                        unreachable: &unreachable_copy,
                        probe: probing,
                    },
                    portable,
                    thread,
                    now_seconds()?,
                )
            })
            .await??;
            let obstacles = match admission {
                Admission::Leased(lease) => break lease,
                Admission::Unavailable(obstacles) => obstacles,
            };
            // Codex ends the turn on a pool refusal, so a moment when every
            // slot is busy, or a donor's holder is briefly unreachable, is
            // waited out instead. Nothing else is: a spent budget or a used-up
            // account will not clear within minutes.
            let slots_busy =
                obstacles.iter().any(|obstacle| obstacle.blocked.clears_when_a_call_finishes());
            let holder_down =
                obstacles.iter().any(|obstacle| obstacle.blocked == Blocked::Unreachable);
            awaiting_holder |= holder_down;
            let budget = if awaiting_holder {
                unreachable_wait
            } else {
                admission_wait
            };
            let slot_wait = waited(held_since);
            if slot_wait < budget && (slots_busy || holder_down) {
                if held_since.is_none() {
                    held_since = Some(tokio::time::Instant::now());
                    tracing::info!(
                        member = %member_id,
                        obstacles = %obstacle_summary(&obstacles),
                        "Credential pool is holding a request until an account can take it"
                    );
                }
                let remaining = budget - slot_wait;
                let paused = tokio::time::Instant::now();
                if holder_down {
                    let delay = UNREACHABLE_PROBE_DELAYS
                        [probes.min(UNREACHABLE_PROBE_DELAYS.len() - 1)]
                    .min(remaining);
                    if slots_busy {
                        // A finished call may free a slot sooner; take it.
                        let _ = tokio::time::timeout(delay, freed).await;
                    } else {
                        tokio::time::sleep(delay).await;
                    }
                    // The next check tries unreachable donors again.
                    probe = paused.elapsed() >= delay;
                    probes += usize::from(probe);
                } else {
                    let _ = tokio::time::timeout(remaining.min(ADMISSION_RECHECK), freed).await;
                }
                continue;
            }
            // Whether the member's own subscription is out of the picture, so
            // that borrowing was the only way this request could be served.
            let needed_to_borrow = obstacles.iter().all(|obstacle| {
                obstacle.borrowed || matches!(obstacle.blocked, Blocked::Tried | Blocked::Exhausted)
            });
            let message = match &blocker {
                Some(reason) if needed_to_borrow => {
                    tracing::warn!(member = %member_id, %reason, "Credential pool cannot lend for this conversation");
                    format!(
                        "No account can take this request. Your own subscription is unavailable, and this \
                         conversation cannot use shared capacity because it contains {reason}."
                    )
                }
                _ => {
                    let message = refusal_message(
                        &obstacles,
                        snapshot.config.budget_window_seconds,
                        slot_wait,
                    );
                    tracing::warn!(
                        member = %member_id,
                        waited_ms = millis(slot_wait),
                        obstacles = %obstacle_summary(&obstacles),
                        "Credential pool found no eligible account"
                    );
                    message
                }
            };
            return Ok(explained_failure(
                StatusCode::TOO_MANY_REQUESTS,
                "no_eligible_account",
                &message,
            ));
        };
        let index = snapshot
            .account_index(&lease.account_id)
            .context("Admitted account is not in the pinned policy")?;
        let slot_wait = waited(held_since);
        attempted.insert(lease.account_id.clone());
        tracing::info!(
            member = %member_id,
            account = %lease.account_id,
            borrowed = lease.borrowed,
            waited_ms = millis(slot_wait),
            "Credential pool admitted request"
        );
        // Borrowed attempts carry the ID-stripped conversation; the owner's own
        // account receives the caller's original bytes unchanged.
        let outgoing = match (lease.borrowed, shared_body.as_ref()) {
            (true, Some(stripped)) => stripped.clone(),
            _ => body.clone(),
        };
        match attempt(&pool, &snapshot, index, &outgoing, &headers, lease.borrowed).await? {
            Attempt::Served(served) => {
                let upstream_headers = served.headers;
                let status = served.status;
                let source = if lease.borrowed { "shared" } else { "personal" };
                let account_id = lease.account_id.clone();
                let record = LeaseRecord {
                    account_id: lease.account_id.clone(),
                    member_id: lease.member_id.clone(),
                    borrowed: lease.borrowed,
                    thread,
                    model: model_setting.clone(),
                    effort: effort_setting.clone(),
                    service_tier: tier_setting.clone(),
                    primary_used_percent: header_number(
                        &upstream_headers,
                        "x-codex-primary-used-percent",
                    ),
                    primary_window_minutes: header_number(
                        &upstream_headers,
                        "x-codex-primary-window-minutes",
                    )
                    .map(|minutes| minutes.round() as u64),
                    request_kind: request_kind.clone(),
                    tools_restored,
                    waited_ms: millis(slot_wait),
                    overload_retries: served.overload_retries,
                };
                let mut downstream = Response::new(Body::from_stream(LeasedStream {
                    inner: Box::pin(stall_guard::StallGuard::new(served.body, thread)),
                    lease,
                    record,
                    meter: metering::UsageMeter::new(),
                }));
                *downstream.status_mut() = status;
                downstream
                    .headers_mut()
                    .insert("x-ah-credential-source", HeaderValue::from_static(source));
                downstream
                    .headers_mut()
                    .insert("cache-control", HeaderValue::from_static("no-store"));
                if let Some(value) = upstream_headers.get("content-type") {
                    downstream.headers_mut().insert("content-type", value.clone());
                }
                // The holder has already reduced provider rate-limit headers to
                // plain numbers; re-validate rather than copy so a compromised or
                // misconfigured holder still cannot inject free-form text here.
                for (name, value) in request_policy::relay_usage(&upstream_headers) {
                    downstream.headers_mut().insert(name, value);
                }
                // Hand the turn's sticky-routing token back, bound to this account.
                if let Some(token) = routing::relayable_turn_state(&upstream_headers)
                    .and_then(|token| pool.turn_state.wrap(&account_id, &token))
                {
                    downstream.headers_mut().insert(routing::TURN_STATE, token);
                }
                let _ =
                    pool.record_observation(&account_id, "ok", &upstream_headers, Health::Healthy);
                return Ok(downstream);
            }
            Attempt::Exhausted {
                until,
                headers: upstream_headers,
            } => {
                let _ = pool.record_observation(
                    &lease.account_id,
                    "quota",
                    &upstream_headers,
                    Health::Unchanged,
                );
                let update_pool = pool.clone();
                let account_id = lease.account_id.clone();
                tokio::task::spawn_blocking(move || update_pool.mark_exhausted(&account_id, until))
                    .await??;
                drop(lease);
                if let Some(reason) = &blocker {
                    tracing::warn!(member = %member_id, %reason, "Credential pool cannot lend for this conversation");
                    return Ok(explained_failure(
                        StatusCode::CONFLICT,
                        "full_context_required_for_overflow",
                        &format!(
                            "Your own subscription is exhausted, and this conversation cannot use \
                             shared capacity because it contains {reason}."
                        ),
                    ));
                }
            }
            Attempt::Broken {
                status,
                headers: upstream_headers,
            } => {
                // A 401 here usually means the login was invalidated upstream
                // (password reset, "log out everywhere"); no status means the
                // holder was unreachable. Either way the account needs a human.
                let outcome = status.map_or_else(
                    || UNREACHABLE.to_owned(),
                    |s| format!("rejected:{}", s.as_u16()),
                );
                let _ = pool.record_observation(
                    &lease.account_id,
                    &outcome,
                    &upstream_headers,
                    Health::Broken,
                );
                if lease.borrowed {
                    // Borrowing was already authorised, so a colleague's dead
                    // login is no reason to fail this turn: try the next donor.
                    // The donor now sits out a cooldown, so later requests skip
                    // it instead of each rediscovering that it is broken.
                    if status.is_none() {
                        // Unreachable, not refused: this request may wait for
                        // it and try it again if nothing else can serve.
                        tracing::warn!(
                            member = %member_id,
                            account = %lease.account_id,
                            "Credential pool could not reach a donor's holder"
                        );
                        attempted.remove(&lease.account_id);
                        unreachable.insert(lease.account_id.clone());
                    }
                    drop(lease);
                    continue;
                }
                // The member's own account is broken. That never authorises
                // spending a colleague's allowance, so surface it instead.
                return Ok(match status {
                    None => failure(StatusCode::SERVICE_UNAVAILABLE, "holder_unreachable"),
                    Some(status) => rejected_response(status, &upstream_headers),
                });
            }
            Attempt::Rejected {
                status,
                headers: upstream_headers,
            } => {
                // Not recorded as an observation: a malformed request or a
                // provider error says nothing about the account's own state,
                // and must not make a healthy account read as broken.
                if status.is_server_error() {
                    tracing::warn!(
                        account = %lease.account_id,
                        status = status.as_u16(),
                        "Holder returned a server error"
                    );
                }
                return Ok(rejected_response(status, &upstream_headers));
            }
        }
    }
}
