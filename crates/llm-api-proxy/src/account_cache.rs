// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Account-bound credential rewriting and the account-attributed prompt-cache
//! ledger of the raw TLS MITM (RAR1).
//!
//! Providers partition prompt caches by upstream account or organization
//! (`specs/3rd-Party-Agents/Prompt-Caching.md` § "Per-Account Prompt-Cache
//! Isolation and Empirical MITM Research Protocol"). Measuring that boundary,
//! and later switching accounts mid-session without leaking a stale identity,
//! needs two capabilities on the MITM request path:
//!
//! - [`AccountCredentialRewriter`] replaces the **account-bound** request
//!   headers ([`ACCOUNT_BOUND_HEADERS`]) with one configured credential
//!   profile's material. The active profile can change while the MITM runs
//!   (in-process, or by rewriting an "active account" file the rewriter
//!   re-reads on every request), which is how a probe moves one session from
//!   account A to account B while the prompt prefix stays byte-identical.
//!   A subscription transport binds identity in more than one header (Codex
//!   sends `chatgpt-account-id` next to its bearer), so the default rewrite
//!   drops EVERY account-bound header the agent sent before adding the
//!   profile's. A profile can narrow that with `rewrite_only` to reproduce a
//!   naive rewrite on purpose — the probe's "Authorization only" leg.
//! - [`AccountCacheLedger`] appends one JSONL record per inference
//!   request/response pair, attributed to the credential that was active for
//!   it, with the provider's cache tokens and the
//!   [`ah_llm_cost::AccountCacheAttribution`] of the turn (switch, cold reset).
//!   [`AccountCacheSummary`] folds the ledger into per-turn and per-credential
//!   totals.
//!
//! Neither records credential material: the ledger names a credential by its
//! profile id (or by a truncated SHA-256 of the presented credential when no
//! profile is active) and names rewritten headers by name only.

use std::{
    collections::BTreeMap,
    fs::File,
    io::Write,
    path::{Path, PathBuf},
    sync::{Mutex, RwLock},
};

use ah_llm_cost::{
    AccountCacheAttribution, AccountCacheTracker, AccountCacheTrackerState, UsageBreakdown,
    UsageDialect,
};
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Request headers that carry upstream account identity. A credential switch
/// must replace all of them together: a request that pairs account B's bearer
/// with account A's `chatgpt-account-id` is refused by the provider (or,
/// worse, attributed to A).
///
/// - `authorization`: OpenAI/Codex/xAI bearer, Anthropic OAuth bearer.
/// - `x-api-key`: Anthropic API key
///   (<https://docs.anthropic.com/en/api/overview#authentication>).
/// - `chatgpt-account-id`: the ChatGPT account a Codex subscription request is
///   billed to (`third-party/codex/codex-rs/core/src/client.rs`).
/// - `openai-organization`: the OpenAI organization an API request is billed to
///   (<https://platform.openai.com/docs/api-reference/authentication>).
pub const ACCOUNT_BOUND_HEADERS: [&str; 4] = [
    "authorization",
    "x-api-key",
    "chatgpt-account-id",
    "openai-organization",
];

fn is_account_bound(name: &str) -> bool {
    ACCOUNT_BOUND_HEADERS.iter().any(|bound| bound.eq_ignore_ascii_case(name))
}

/// Truncated SHA-256 used to name credential material without recording it.
fn redacted_fingerprint(label: &str, value: &str) -> String {
    let digest = Sha256::digest(value.as_bytes());
    format!("{label}:{}", &hex::encode(digest)[..12])
}

/// One account's credential material for the rewriter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountCredentialProfile {
    /// Stable local name of the credential (an `ah credentials` account name
    /// or a probe label such as `codex-a`). Ledger records carry this id.
    pub id: String,
    /// The provider cache partition the credential belongs to: organization /
    /// workspace ID where the provider exposes one, account ID otherwise. Two
    /// profiles with the same fingerprint are expected to share a warm cache.
    pub upstream_account_fingerprint: String,
    /// Account-bound headers to present, by lower-case name.
    pub headers: BTreeMap<String, String>,
    /// Rewrite only these headers and pass every other account-bound header
    /// through unchanged. `None` (the default) replaces all of
    /// [`ACCOUNT_BOUND_HEADERS`]. Exists so a probe can measure what a partial
    /// rewrite does; production switching never sets it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rewrite_only: Option<Vec<String>>,
}

/// The on-disk form of a profile: everything but the id, which the launcher
/// takes from `--account-credential ID=PATH`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AccountCredentialProfileFile {
    upstream_account_fingerprint: String,
    headers: BTreeMap<String, String>,
    #[serde(default)]
    rewrite_only: Option<Vec<String>>,
}

impl AccountCredentialProfile {
    /// Read a profile from a JSON file
    /// (`{"upstream_account_fingerprint": "...", "headers": {...}, "rewrite_only": [...]}`).
    /// Files rather than arguments, so credential material never appears in a
    /// process listing.
    pub fn from_json_file(id: &str, path: &Path) -> Result<Self> {
        let bytes = std::fs::read(path)
            .with_context(|| format!("read account credential profile {}", path.display()))?;
        let file: AccountCredentialProfileFile = serde_json::from_slice(&bytes)
            .with_context(|| format!("parse account credential profile {}", path.display()))?;
        let profile = Self {
            id: id.to_string(),
            upstream_account_fingerprint: file.upstream_account_fingerprint,
            headers: file.headers,
            rewrite_only: file.rewrite_only,
        };
        profile.validated()
    }

    /// Lower-case every header name and refuse a profile that would set
    /// anything other than an account-bound header: a profile is credential
    /// material, not a general header-injection mechanism.
    pub fn validated(mut self) -> Result<Self> {
        if self.id.trim().is_empty() {
            bail!("account credential profile id is empty");
        }
        if self.upstream_account_fingerprint.trim().is_empty() {
            bail!(
                "account credential profile {} has an empty upstream_account_fingerprint",
                self.id
            );
        }
        if self.headers.is_empty() {
            bail!("account credential profile {} sets no headers", self.id);
        }
        let mut headers = BTreeMap::new();
        for (name, value) in std::mem::take(&mut self.headers) {
            let lower = name.to_ascii_lowercase();
            if !is_account_bound(&lower) {
                bail!(
                    "account credential profile {} sets {name:?}, which is not an account-bound \
                     header (expected one of {ACCOUNT_BOUND_HEADERS:?})",
                    self.id
                );
            }
            http::HeaderValue::from_str(&value).with_context(|| {
                format!(
                    "account credential profile {} has an invalid {lower} value",
                    self.id
                )
            })?;
            headers.insert(lower, value);
        }
        self.headers = headers;
        if let Some(only) = self.rewrite_only.as_mut() {
            for name in only.iter_mut() {
                *name = name.to_ascii_lowercase();
                if !is_account_bound(name) {
                    bail!(
                        "account credential profile {} lists {name:?} in rewrite_only, which is \
                         not an account-bound header",
                        self.id
                    );
                }
            }
        }
        Ok(self)
    }

    fn in_scope(&self, name: &str) -> bool {
        match &self.rewrite_only {
            Some(only) => only.iter().any(|candidate| candidate.eq_ignore_ascii_case(name)),
            None => is_account_bound(name),
        }
    }
}

/// The credential a rewritten request was sent with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveAccountCredential {
    pub id: String,
    pub upstream_account_fingerprint: String,
    /// Names of the headers the rewrite set (never their values).
    pub rewritten_headers: Vec<String>,
}

/// The headers to forward upstream, and the credential they now carry
/// (`None`: no profile active, headers unchanged).
pub type RewrittenHeaders = (Vec<(String, String)>, Option<ActiveAccountCredential>);

/// Replaces the account-bound headers of every request the MITM forwards with
/// the active profile's material.
#[derive(Debug)]
pub struct AccountCredentialRewriter {
    profiles: BTreeMap<String, AccountCredentialProfile>,
    active: RwLock<Option<String>>,
    active_file: Option<PathBuf>,
}

impl AccountCredentialRewriter {
    /// `initial_active` must name one of `profiles` (or be `None` for
    /// pass-through until a switch). With `active_file`, a non-empty file
    /// overrides the in-process selection on every request, so an external
    /// driver can switch accounts between turns without restarting the MITM.
    pub fn new(
        profiles: Vec<AccountCredentialProfile>,
        initial_active: Option<String>,
        active_file: Option<PathBuf>,
    ) -> Result<Self> {
        let mut by_id = BTreeMap::new();
        for profile in profiles {
            let profile = profile.validated()?;
            if by_id.insert(profile.id.clone(), profile).is_some() {
                bail!("duplicate account credential profile id");
            }
        }
        let rewriter = Self {
            profiles: by_id,
            active: RwLock::new(None),
            active_file,
        };
        rewriter.switch_to(initial_active.as_deref())?;
        Ok(rewriter)
    }

    /// Make `id` the active credential (`None`: pass requests through).
    pub fn switch_to(&self, id: Option<&str>) -> Result<()> {
        if let Some(id) = id {
            if !self.profiles.contains_key(id) {
                bail!("unknown account credential profile {id:?}");
            }
        }
        let mut active = self.active.write().map_err(|_| anyhow!("rewriter lock poisoned"))?;
        *active = id.map(ToOwned::to_owned);
        Ok(())
    }

    /// The active profile id: the active-account file when it names one, the
    /// in-process selection otherwise. An unreadable or missing file is not
    /// an error (the driver may not have written it yet); a file naming an
    /// unknown profile IS one, so a typo fails closed instead of silently
    /// forwarding the agent's own credential.
    pub fn active_id(&self) -> Result<Option<String>> {
        if let Some(path) = &self.active_file {
            if let Ok(contents) = std::fs::read_to_string(path) {
                let id = contents.trim();
                if !id.is_empty() {
                    if !self.profiles.contains_key(id) {
                        bail!(
                            "active account file {} names unknown profile {id:?}",
                            path.display()
                        );
                    }
                    return Ok(Some(id.to_string()));
                }
            }
        }
        self.active
            .read()
            .map(|active| active.clone())
            .map_err(|_| anyhow!("rewriter lock poisoned"))
    }

    /// Rewrite `headers` for the active credential. Returns the headers to
    /// forward and the credential they now carry (`None`: no profile active,
    /// headers unchanged).
    pub fn rewrite(&self, headers: &[(String, String)]) -> Result<RewrittenHeaders> {
        let Some(id) = self.active_id()? else {
            return Ok((headers.to_vec(), None));
        };
        let profile = self
            .profiles
            .get(&id)
            .ok_or_else(|| anyhow!("unknown account credential profile {id:?}"))?;
        let mut rewritten: Vec<(String, String)> =
            headers.iter().filter(|(name, _)| !profile.in_scope(name)).cloned().collect();
        let mut rewritten_headers = Vec::new();
        for (name, value) in &profile.headers {
            if profile.in_scope(name) {
                rewritten.push((name.clone(), value.clone()));
                rewritten_headers.push(name.clone());
            }
        }
        Ok((
            rewritten,
            Some(ActiveAccountCredential {
                id: profile.id.clone(),
                upstream_account_fingerprint: profile.upstream_account_fingerprint.clone(),
                rewritten_headers,
            }),
        ))
    }
}

/// How a ledger record's credential was identified.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialSource {
    /// The rewriter's active profile.
    Rewrite,
    /// The account the launcher was started for (`--credential-account`).
    Launcher,
    /// A redacted fingerprint of the credential the agent itself presented
    /// (a native agent running under its own login).
    Request,
    /// No credential header at all.
    Unknown,
}

/// The credential a request is attributed to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedCredential {
    pub id: String,
    pub upstream_account_fingerprint: String,
    pub source: CredentialSource,
    pub rewritten_headers: Vec<String>,
}

impl ResolvedCredential {
    /// Attribute a request: the rewritten credential when one was applied,
    /// else the launcher's account, else a redacted fingerprint of what the
    /// request itself presented. The fingerprint prefers the account-level
    /// headers (`chatgpt-account-id`, `openai-organization`), which name the
    /// cache partition, over the bearer, which names only the key.
    pub fn resolve(
        active: Option<&ActiveAccountCredential>,
        launcher_account: Option<&str>,
        request_headers: &[(String, String)],
    ) -> Self {
        if let Some(active) = active {
            return Self {
                id: active.id.clone(),
                upstream_account_fingerprint: active.upstream_account_fingerprint.clone(),
                source: CredentialSource::Rewrite,
                rewritten_headers: active.rewritten_headers.clone(),
            };
        }
        let header = |name: &str| {
            request_headers
                .iter()
                .find(|(candidate, _)| candidate.eq_ignore_ascii_case(name))
                .map(|(_, value)| value.as_str())
                .filter(|value| !value.trim().is_empty())
        };
        let credential = header("authorization").or_else(|| header("x-api-key"));
        let partition = header("chatgpt-account-id")
            .map(|value| redacted_fingerprint("chatgpt-account", value))
            .or_else(|| {
                header("openai-organization")
                    .map(|value| redacted_fingerprint("openai-organization", value))
            });
        if let Some(account) = launcher_account {
            return Self {
                id: account.to_string(),
                upstream_account_fingerprint: partition
                    .unwrap_or_else(|| format!("account:{account}")),
                source: CredentialSource::Launcher,
                rewritten_headers: Vec::new(),
            };
        }
        match credential {
            Some(value) => {
                let id = redacted_fingerprint("credential", value);
                Self {
                    upstream_account_fingerprint: partition.unwrap_or_else(|| id.clone()),
                    id,
                    source: CredentialSource::Request,
                    rewritten_headers: Vec::new(),
                }
            }
            None => Self {
                id: "unknown".to_string(),
                upstream_account_fingerprint: partition.unwrap_or_else(|| "unknown".to_string()),
                source: CredentialSource::Unknown,
                rewritten_headers: Vec::new(),
            },
        }
    }
}

/// How many entries of a request's fingerprint chain a ledger entry keeps
/// ([`AccountCacheLedgerEntry::prefix_chain_tail`]). A follow-up turn is
/// recognised when the earlier turn's fingerprint is among the last this many
/// blocks of its prefix, so it bounds how much a conversation may append
/// between two turns (tool results of one agent step are a handful of blocks)
/// while keeping an entry small: 32 twelve-character fingerprints are under
/// 0.5 KiB of JSON. A turn that appended more is not recognised as a
/// continuation and is classified as a new prefix, never as a loss
/// (LOSS-INV1).
pub const PREFIX_CHAIN_TAIL_LEN: usize = 32;

/// `skip_serializing_if` helper: keeps ledgers without a tier split byte-stable.
fn is_zero_tokens(tokens: &u64) -> bool {
    *tokens == 0
}

/// One inference request/response pair in the ledger.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccountCacheLedgerEntry {
    /// 1-based order in which exchanges completed.
    pub seq: u64,
    /// RFC 3339 completion time.
    pub recorded_at: String,
    pub session_id: String,
    pub credential_id: String,
    pub credential_source: CredentialSource,
    pub upstream_account_fingerprint: String,
    /// Names of the account-bound headers the rewriter set.
    pub rewritten_headers: Vec<String>,
    pub origin_host: String,
    pub method: String,
    pub path: String,
    pub status: u16,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_cache_key: Option<String>,
    /// Fingerprint of the request's prefix through its second-to-last block:
    /// what a follow-up turn that appends to this request can reuse. Equal
    /// values across two records mean an identical cacheable prefix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix_fingerprint: Option<String>,
    /// The last [`PREFIX_CHAIN_TAIL_LEN`] entries of the request's fingerprint
    /// chain (`ah_llm_cost::prompt::fingerprint_chain`), oldest first: entry
    /// `i` identifies the prefix through block `i`, so the LAST entry is the
    /// fingerprint of the request's own full prefix.
    ///
    /// `prefix_fingerprint` alone cannot tie a conversation's turns together:
    /// a follow-up appends the assistant's answer and a new user message, so
    /// its second-to-last block is a different block and the two values never
    /// meet. The chain of the follow-up still CONTAINS the earlier turn's
    /// full-prefix fingerprint (its last tail entry), because a hash chain's
    /// entry `i` depends only on blocks `0..=i`. Recording the tail lets the
    /// cold-cache classifier ([`crate::cold_cache_loss`], LOSS-AREQ3) find it;
    /// a turn whose earlier content was edited has a chain that diverges at the
    /// edit and does not contain it. Ledgers written before the field existed
    /// read it as empty, and the classifier then falls back to equality of
    /// `prefix_fingerprint`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prefix_chain_tail: Vec<String>,
    pub prompt_tokens: u64,
    pub uncached_input_tokens: u64,
    pub cache_read_tokens: u64,
    /// Every cache write, whatever its lifetime tier.
    pub cache_creation_tokens: u64,
    /// Of `cache_creation_tokens`, the part written to a 5-minute entry.
    ///
    /// The tier split is what the cold-cache loss classifier
    /// ([`crate::cold_cache_loss`]) needs: the cache lifetime and the write
    /// price both depend on the tier. Ledgers written before the split
    /// existed read these three as zero, which the classifier treats as an
    /// untiered write (never as a guessed tier).
    #[serde(default, skip_serializing_if = "is_zero_tokens")]
    pub cache_creation_5m_tokens: u64,
    /// Of `cache_creation_tokens`, the part written to a 1-hour entry.
    #[serde(default, skip_serializing_if = "is_zero_tokens")]
    pub cache_creation_1h_tokens: u64,
    /// Of `cache_creation_tokens`, the part written at the provider's single
    /// default lifetime (OpenAI).
    #[serde(default, skip_serializing_if = "is_zero_tokens")]
    pub cache_creation_default_tokens: u64,
    pub output_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_hit_ratio: Option<f64>,
    /// Provider error type / code for a non-success response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_type: Option<String>,
    /// `Retry-After` of a throttled response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after: Option<String>,
    pub latency_ms: u64,
    /// The turn's account attribution. A non-success exchange is attributed
    /// against the session's last successful account but moves nothing.
    pub account: AccountCacheAttribution,
}

/// One completed exchange, as the MITM hands it to the ledger.
#[derive(Debug, Clone, Copy)]
pub struct ObservedExchange<'a> {
    pub session_id: &'a str,
    pub credential: &'a ResolvedCredential,
    pub origin_host: &'a str,
    pub method: &'a str,
    pub path: &'a str,
    pub status: u16,
    pub request_body: &'a [u8],
    pub response_body: &'a [u8],
    pub retry_after: Option<&'a str>,
    pub latency_ms: u64,
}

/// Per-turn line of the summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountCacheSummaryTurn {
    pub seq: u64,
    pub credential_id: String,
    pub upstream_account_fingerprint: String,
    pub status: u16,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    pub account_switched: bool,
    pub cross_account_cache_cold_reset: bool,
}

/// Per-credential totals of the summary.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountCacheCredentialTotals {
    pub turns: u64,
    pub successful_turns: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    /// Response status -> count.
    pub statuses: BTreeMap<u16, u64>,
}

/// The ledger folded into turns and per-credential totals.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountCacheSummary {
    pub turns: Vec<AccountCacheSummaryTurn>,
    pub credentials: BTreeMap<String, AccountCacheCredentialTotals>,
    /// Served turns whose account differs from the previous served turn's.
    pub account_switches: u64,
    /// Served turns that crossed a cache partition and reset a warm prefix.
    pub cross_account_cold_resets: u64,
}

impl AccountCacheSummary {
    pub fn from_entries(entries: &[AccountCacheLedgerEntry]) -> Self {
        let mut summary = Self::default();
        for entry in entries {
            summary.turns.push(AccountCacheSummaryTurn {
                seq: entry.seq,
                credential_id: entry.credential_id.clone(),
                upstream_account_fingerprint: entry.upstream_account_fingerprint.clone(),
                status: entry.status,
                cache_read_tokens: entry.cache_read_tokens,
                cache_creation_tokens: entry.cache_creation_tokens,
                account_switched: entry.account.account_switched,
                cross_account_cache_cold_reset: entry.account.cross_account_cache_cold_reset,
            });
            let totals = summary.credentials.entry(entry.credential_id.clone()).or_default();
            totals.turns += 1;
            if (200..300).contains(&entry.status) {
                totals.successful_turns += 1;
            }
            totals.cache_read_tokens += entry.cache_read_tokens;
            totals.cache_creation_tokens += entry.cache_creation_tokens;
            *totals.statuses.entry(entry.status).or_default() += 1;
            // Only a served turn moves the session to another account.
            if (200..300).contains(&entry.status) {
                summary.account_switches += u64::from(entry.account.account_switched);
                summary.cross_account_cold_resets +=
                    u64::from(entry.account.cross_account_cache_cold_reset);
            }
        }
        summary
    }
}

/// Where [`AccountCacheLedger::resume_from`] picks up: the state a
/// checkpoint holds after the ledger's entry `last_seq`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumePoint {
    /// The account tracker after entry `last_seq`.
    pub tracker: AccountCacheTrackerState,
    /// The sequence number the next entry gets.
    pub next_seq: u64,
    /// The last entry the checkpoint covers; later entries are replayed.
    pub last_seq: u64,
}

/// Open (create when absent) a ledger segment for appending, owner-only.
fn open_segment(path: &Path) -> Result<File> {
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // The ledger names accounts and sessions: owner only, like the rest
        // of the proxy's state directory.
        options.mode(0o600);
    }
    options
        .open(path)
        .with_context(|| format!("open cache affinity ledger {}", path.display()))
}

#[derive(Debug, Default)]
struct LedgerState {
    file: Option<File>,
    next_seq: u64,
    tracker: AccountCacheTracker,
    /// Whether `entries` keeps what is recorded. A long-lived process
    /// ([`AccountCacheLedger::resume`]) keeps only the file, so memory does
    /// not grow with the number of turns served.
    retain: bool,
    entries: Vec<AccountCacheLedgerEntry>,
}

/// Append-only JSONL ledger of account-attributed inference exchanges.
///
/// Opt-in research capture (`raw-tls-mitm-launch --cache-affinity-ledger`):
/// it keeps every entry in memory for [`Self::summary`], which suits a probe
/// run and is not meant for an unbounded production session.
#[derive(Debug)]
pub struct AccountCacheLedger {
    path: Option<PathBuf>,
    state: Mutex<LedgerState>,
}

impl AccountCacheLedger {
    /// A ledger appending to `path` (created, truncated).
    pub fn create(path: &Path) -> Result<Self> {
        let file = File::create(path)
            .with_context(|| format!("create cache affinity ledger {}", path.display()))?;
        Ok(Self {
            path: Some(path.to_path_buf()),
            state: Mutex::new(LedgerState {
                file: Some(file),
                next_seq: 1,
                retain: true,
                ..LedgerState::default()
            }),
        })
    }

    /// A ledger that keeps entries in memory only.
    pub fn in_memory() -> Self {
        Self {
            path: None,
            state: Mutex::new(LedgerState {
                next_seq: 1,
                retain: true,
                ..LedgerState::default()
            }),
        }
    }

    /// Open the ledger of a long-lived process: append to `path` (created
    /// with owner-only permissions when absent) after the entries it already
    /// holds, and return those entries so the caller can rebuild whatever it
    /// derives from them (the cold-cache counters, LOSS-INV2).
    ///
    /// [`Self::resume_from`] with no checkpoint, collecting the entries.
    pub fn resume(path: &Path) -> Result<(Self, Vec<AccountCacheLedgerEntry>)> {
        let mut entries = Vec::new();
        let ledger = Self::resume_from(path, None, |entry| {
            entries.push(entry);
            Ok(())
        })?;
        Ok((ledger, entries))
    }

    /// Open the ledger of a long-lived process at `path`, picking up from
    /// `from` (a checkpoint of the state after its entry `from.last_seq`) when
    /// given, and hand every entry after that to `on_entry` in file order. The
    /// file is read line by line, never whole.
    ///
    /// What a restart must restore is exactly what the next record depends
    /// on: the sequence number continues after the last entry, and the
    /// account tracker is the checkpoint's, replayed over the served entries
    /// after it, so a session's first turn after the restart is still
    /// recognised as a switch of account. Entries the checkpoint already
    /// covers (a rotation interrupted between writing the checkpoint and
    /// starting a new segment) are skipped, so nothing is counted twice. This
    /// never truncates a whole entry, and it does not keep the entries in
    /// memory: a proxy that serves turns for weeks would otherwise grow with
    /// every one.
    ///
    /// A line that is not an entry is an error (a count derived from a
    /// silently shortened ledger is wrong in the quiet direction), with one
    /// exception: an unterminated last line is a write the previous process
    /// did not finish, and is cut off (or, when it is a whole entry that only
    /// lacks its newline, terminated and kept).
    pub fn resume_from(
        path: &Path,
        from: Option<ResumePoint>,
        mut on_entry: impl FnMut(AccountCacheLedgerEntry) -> Result<()>,
    ) -> Result<Self> {
        use std::io::BufRead as _;
        let (mut tracker, mut next_seq, covered) = match from {
            Some(point) => (
                AccountCacheTracker::from_state(point.tracker),
                point.next_seq,
                point.last_seq,
            ),
            None => (AccountCacheTracker::new(), 1, 0),
        };
        // The byte length of the complete lines, and what to do with an
        // unterminated last line: `Some(true)` keep it (a whole entry),
        // `Some(false)` cut it off.
        let mut complete_len = 0_u64;
        let mut torn: Option<bool> = None;
        match File::open(path) {
            Ok(file) => {
                let mut reader = std::io::BufReader::new(file);
                let mut line = Vec::new();
                let mut number = 0_u64;
                loop {
                    line.clear();
                    let read = reader.read_until(b'\n', &mut line).with_context(|| {
                        format!("read cache affinity ledger {}", path.display())
                    })?;
                    if read == 0 {
                        break;
                    }
                    number += 1;
                    let terminated = line.ends_with(b"\n");
                    if terminated {
                        complete_len += read as u64;
                    }
                    if line.iter().all(u8::is_ascii_whitespace) {
                        if !terminated {
                            torn = Some(false);
                        }
                        continue;
                    }
                    let entry = match serde_json::from_slice::<AccountCacheLedgerEntry>(&line) {
                        Ok(entry) => {
                            if !terminated {
                                torn = Some(true);
                            }
                            entry
                        }
                        Err(_) if !terminated => {
                            torn = Some(false);
                            break;
                        }
                        Err(error) => bail!(
                            "ledger line {number} is not an entry ({}): {error}",
                            path.display()
                        ),
                    };
                    if entry.seq <= covered {
                        continue;
                    }
                    if (200..300).contains(&entry.status) {
                        // Only the cached total of a served turn moves the
                        // tracker, so a breakdown carrying just the read and
                        // the (untiered) write is the same input the live
                        // turn gave it.
                        tracker.observe_turn(
                            &entry.session_id,
                            &entry.credential_id,
                            &entry.upstream_account_fingerprint,
                            &UsageBreakdown {
                                cache_read: entry.cache_read_tokens,
                                cache_write_default: entry.cache_creation_tokens,
                                ..UsageBreakdown::default()
                            },
                        );
                    }
                    next_seq = next_seq.max(entry.seq + 1);
                    on_entry(entry)?;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("read cache affinity ledger {}", path.display()));
            }
        }
        let file = open_segment(path)?;
        match torn {
            // A whole entry that only lacks its newline was handed on: keep
            // it, so a count never falls across a restart.
            Some(true) => (&file)
                .write_all(b"\n")
                .context("terminate the last cache affinity ledger line")?,
            // Cut the unfinished line off, so the next entry starts on its
            // own line and the file stays a ledger a later restart can read.
            Some(false) => file
                .set_len(complete_len)
                .context("cut an unfinished cache affinity ledger line")?,
            None => {}
        }
        Ok(Self {
            path: Some(path.to_path_buf()),
            state: Mutex::new(LedgerState {
                file: Some(file),
                next_seq,
                tracker,
                retain: false,
                entries: Vec::new(),
            }),
        })
    }

    /// What a checkpoint must hold of this ledger to resume it
    /// ([`Self::resume_from`]): the account tracker and the next sequence
    /// number.
    pub fn resume_state(&self) -> (AccountCacheTrackerState, u64) {
        let state = self.lock_state();
        (state.tracker.state(), state.next_seq)
    }

    /// Forget every session `keep` rejects in the account tracker.
    pub fn retain_sessions(&self, keep: impl FnMut(&str) -> bool) {
        self.lock_state().tracker.retain_sessions(keep);
    }

    /// The size of the file being appended to, in bytes (0 for a ledger
    /// without a file).
    pub fn segment_len(&self) -> Result<u64> {
        let state = self.lock_state();
        match &state.file {
            Some(file) => Ok(file.metadata().context("stat cache affinity ledger")?.len()),
            None => Ok(0),
        }
    }

    /// Close the file being appended to, move it to `older` (replacing what
    /// was there), and continue in a new, empty file at the ledger's path.
    /// The sequence numbers and the tracker carry on. Fails, changing
    /// nothing, for a ledger that never had a path.
    ///
    /// When the move succeeds but the new file cannot be opened, the ledger
    /// is left with no file ([`Self::has_file`] is false), never with the
    /// moved one, so nothing is appended to the older segment; the next call
    /// opens the new file without moving anything.
    pub fn rotate(&self, older: &Path) -> Result<()> {
        let path = self
            .path
            .as_deref()
            .ok_or_else(|| anyhow!("a ledger without a file does not rotate"))?;
        let mut state = self.lock_state();
        if let Some(mut file) = state.file.take() {
            let moved = file.flush().context("flush cache affinity ledger").and_then(|()| {
                std::fs::rename(path, older).with_context(|| {
                    format!(
                        "move cache affinity ledger {} to {}",
                        path.display(),
                        older.display()
                    )
                })
            });
            if let Err(error) = moved {
                // Nothing moved: keep appending where we were.
                state.file = Some(file);
                return Err(error);
            }
        }
        state.file = Some(open_segment(path)?);
        Ok(())
    }

    /// Whether the ledger has a file to append to: false for an in-memory
    /// ledger, and after a rotation that could not open its new file.
    pub fn has_file(&self) -> bool {
        self.lock_state().file.is_some()
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, LedgerState> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Attribute, measure and append one exchange.
    pub fn record(&self, exchange: ObservedExchange<'_>) -> Result<AccountCacheLedgerEntry> {
        self.record_at(exchange, chrono::Utc::now())
    }

    /// [`Self::record`] with the completion time given instead of read from
    /// the wall clock. A cache lifetime is minutes to an hour, so a test of
    /// anything that reads the gap between turns
    /// ([`crate::cold_cache_loss`]) must be able to place turns on a clock it
    /// controls, over the same real recording path.
    pub fn record_at(
        &self,
        exchange: ObservedExchange<'_>,
        completed_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<AccountCacheLedgerEntry> {
        let request = serde_json::from_slice::<serde_json::Value>(exchange.request_body).ok();
        let model = request
            .as_ref()
            .and_then(|value| value.get("model"))
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_string();
        let prompt_cache_key = request
            .as_ref()
            .and_then(|value| value.get("prompt_cache_key"))
            .and_then(|value| value.as_str())
            .map(ToOwned::to_owned);
        let dialect = UsageDialect::from_path(exchange.path);
        let (prefix_fingerprint, prefix_chain_tail) = request
            .as_ref()
            .map(|request| {
                let flat = ah_llm_cost::prompt::flatten_request(dialect, request);
                let chain = ah_llm_cost::prompt::fingerprint_chain(dialect, &model, &flat.blocks);
                let index = chain.len().checked_sub(2).or_else(|| chain.len().checked_sub(1));
                let cut = index.and_then(|index| chain.get(index).cloned());
                let tail = chain[chain.len().saturating_sub(PREFIX_CHAIN_TAIL_LEN)..].to_vec();
                (cut, tail)
            })
            .unwrap_or_default();
        let tokens = ah_llm_cost::response_usage(exchange.response_body)
            .map(|usage| {
                UsageBreakdown::from_usage(&ah_llm_cost::normalize_usage(
                    dialect,
                    &usage,
                    ah_domain_types::TokenUsageSource::ProxyResponse,
                ))
            })
            .unwrap_or_default();
        let error_type = (!(200..300).contains(&exchange.status))
            .then(|| provider_error_type(exchange.response_body))
            .flatten();

        let mut state = self.state.lock().map_err(|_| anyhow!("ledger lock poisoned"))?;
        let credential = exchange.credential;
        // Only a served turn reaches the cache: it moves the session to its
        // account and leaves a prefix warm. A refused or throttled turn is
        // attributed but changes nothing.
        let served = (200..300).contains(&exchange.status);
        let mut account = if served {
            state
                .tracker
                .observe_turn(
                    exchange.session_id,
                    &credential.id,
                    &credential.upstream_account_fingerprint,
                    &tokens,
                )
                .attribution
        } else {
            state.tracker.attribute(
                exchange.session_id,
                &credential.id,
                &credential.upstream_account_fingerprint,
            )
        };
        if !served {
            // A refused or throttled request wrote nothing, so it reset
            // nothing either; `account_switched` still says which account it
            // presented.
            account.cross_account_cache_cold_reset = false;
        }
        let seq = state.next_seq;
        state.next_seq += 1;
        let entry = AccountCacheLedgerEntry {
            seq,
            recorded_at: completed_at.to_rfc3339(),
            session_id: exchange.session_id.to_string(),
            credential_id: credential.id.clone(),
            credential_source: credential.source,
            upstream_account_fingerprint: credential.upstream_account_fingerprint.clone(),
            rewritten_headers: credential.rewritten_headers.clone(),
            origin_host: exchange.origin_host.to_string(),
            method: exchange.method.to_string(),
            path: exchange.path.to_string(),
            status: exchange.status,
            model,
            prompt_cache_key,
            prefix_fingerprint,
            prefix_chain_tail,
            prompt_tokens: tokens.prompt(),
            uncached_input_tokens: tokens.uncached_input,
            cache_read_tokens: tokens.cache_read,
            cache_creation_tokens: tokens.cache_write(),
            cache_creation_5m_tokens: tokens.cache_write_5m,
            cache_creation_1h_tokens: tokens.cache_write_1h,
            cache_creation_default_tokens: tokens.cache_write_default,
            output_tokens: tokens.output,
            cache_hit_ratio: tokens.cache_hit_rate(),
            error_type,
            retry_after: exchange.retry_after.map(ToOwned::to_owned),
            latency_ms: exchange.latency_ms,
            account,
        };
        if let Some(file) = state.file.as_mut() {
            let mut line = serde_json::to_vec(&entry).context("serialize ledger entry")?;
            line.push(b'\n');
            file.write_all(&line).context("append cache affinity ledger")?;
            file.flush().context("flush cache affinity ledger")?;
        }
        if state.retain {
            state.entries.push(entry.clone());
        }
        Ok(entry)
    }

    /// Every entry recorded so far, in completion order.
    pub fn entries(&self) -> Vec<AccountCacheLedgerEntry> {
        self.state.lock().map(|state| state.entries.clone()).unwrap_or_default()
    }

    pub fn summary(&self) -> AccountCacheSummary {
        AccountCacheSummary::from_entries(&self.entries())
    }

    /// Write [`Self::summary`] as pretty JSON.
    pub fn write_summary(&self, path: &Path) -> Result<AccountCacheSummary> {
        let summary = self.summary();
        std::fs::write(
            path,
            serde_json::to_vec_pretty(&summary).context("serialize cache affinity summary")?,
        )
        .with_context(|| format!("write cache affinity summary {}", path.display()))?;
        Ok(summary)
    }
}

/// Parse a persisted ledger (JSONL). Fails, naming the line, on a line that
/// is not an entry, except an unterminated last one (see
/// [`AccountCacheLedger::resume`]).
pub fn parse_ledger_text(text: &str) -> Result<Vec<AccountCacheLedgerEntry>> {
    let terminated = text.is_empty() || text.ends_with('\n');
    let lines: Vec<&str> = text.lines().collect();
    let mut entries = Vec::with_capacity(lines.len());
    for (index, line) in lines.iter().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<AccountCacheLedgerEntry>(line) {
            Ok(entry) => entries.push(entry),
            Err(_) if !terminated && index + 1 == lines.len() => {}
            Err(error) => bail!("ledger line {} is not an entry: {error}", index + 1),
        }
    }
    Ok(entries)
}

/// `error.type` / `error.code` / top-level `type` of a provider error body.
fn provider_error_type(body: &[u8]) -> Option<String> {
    let value = serde_json::from_slice::<serde_json::Value>(body).ok()?;
    let error = value.get("error");
    let found = [
        error.and_then(|error| error.get("type")),
        error.and_then(|error| error.get("code")),
        value.get("type"),
    ]
    .into_iter()
    .flatten()
    .find_map(|candidate| candidate.as_str().map(ToOwned::to_owned));
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(id: &str, fingerprint: &str, headers: &[(&str, &str)]) -> AccountCredentialProfile {
        AccountCredentialProfile {
            id: id.to_string(),
            upstream_account_fingerprint: fingerprint.to_string(),
            headers: headers.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect(),
            rewrite_only: None,
        }
    }

    fn headers(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect()
    }

    #[test]
    fn a_rewrite_replaces_every_account_bound_header_and_keeps_the_rest() {
        let rewriter = AccountCredentialRewriter::new(
            vec![profile(
                "b",
                "acct-b",
                &[
                    ("Authorization", "Bearer tok-b"),
                    ("chatgpt-account-id", "acct-b"),
                ],
            )],
            Some("b".to_string()),
            None,
        )
        .expect("rewriter");
        let (out, active) = rewriter
            .rewrite(&headers(&[
                ("authorization", "Bearer tok-a"),
                ("ChatGPT-Account-Id", "acct-a"),
                ("x-api-key", "stale"),
                ("content-type", "application/json"),
            ]))
            .expect("rewrite");
        let active = active.expect("active");
        assert_eq!(active.id, "b");
        assert_eq!(
            active.rewritten_headers,
            vec!["authorization", "chatgpt-account-id"]
        );
        assert_eq!(
            out,
            headers(&[
                ("content-type", "application/json"),
                ("authorization", "Bearer tok-b"),
                ("chatgpt-account-id", "acct-b"),
            ])
        );
    }

    #[test]
    fn rewrite_only_passes_other_account_headers_through() {
        let mut naive = profile(
            "b-auth-only",
            "acct-b",
            &[
                ("authorization", "Bearer tok-b"),
                ("chatgpt-account-id", "acct-b"),
            ],
        );
        naive.rewrite_only = Some(vec!["Authorization".to_string()]);
        let rewriter =
            AccountCredentialRewriter::new(vec![naive], Some("b-auth-only".to_string()), None)
                .expect("rewriter");
        let (out, active) = rewriter
            .rewrite(&headers(&[
                ("authorization", "Bearer tok-a"),
                ("chatgpt-account-id", "acct-a"),
            ]))
            .expect("rewrite");
        assert_eq!(
            active.expect("active").rewritten_headers,
            vec!["authorization"]
        );
        assert_eq!(
            out,
            headers(&[
                ("chatgpt-account-id", "acct-a"),
                ("authorization", "Bearer tok-b")
            ])
        );
    }

    #[test]
    fn profiles_refuse_non_account_headers_and_unknown_active_ids_fail_closed() {
        let error = profile("x", "fp", &[("x-forwarded-for", "1.2.3.4")])
            .validated()
            .expect_err("non account-bound header");
        assert!(
            error.to_string().contains("not an account-bound header"),
            "{error}"
        );

        let dir = tempfile::tempdir().expect("tempdir");
        let active_file = dir.path().join("active");
        let rewriter = AccountCredentialRewriter::new(
            vec![profile("a", "fp-a", &[("authorization", "Bearer a")])],
            None,
            Some(active_file.clone()),
        )
        .expect("rewriter");
        // No file yet, nothing selected: pass-through.
        let (out, active) = rewriter.rewrite(&headers(&[("authorization", "x")])).expect("ok");
        assert!(active.is_none());
        assert_eq!(out, headers(&[("authorization", "x")]));
        std::fs::write(&active_file, "a\n").expect("write active");
        assert_eq!(rewriter.active_id().expect("id").as_deref(), Some("a"));
        std::fs::write(&active_file, "typo").expect("write active");
        assert!(rewriter.rewrite(&headers(&[])).is_err());
        assert!(rewriter.switch_to(Some("nope")).is_err());
    }

    #[test]
    fn an_unrewritten_request_is_attributed_by_redacted_fingerprints() {
        let resolved = ResolvedCredential::resolve(
            None,
            None,
            &headers(&[
                ("authorization", "Bearer secret"),
                ("chatgpt-account-id", "acct-9"),
            ]),
        );
        assert_eq!(resolved.source, CredentialSource::Request);
        assert!(resolved.id.starts_with("credential:"));
        assert!(!resolved.id.contains("secret"));
        assert!(resolved.upstream_account_fingerprint.starts_with("chatgpt-account:"));
        let launcher = ResolvedCredential::resolve(None, Some("work"), &[]);
        assert_eq!(launcher.source, CredentialSource::Launcher);
        assert_eq!(launcher.upstream_account_fingerprint, "account:work");
    }
}
