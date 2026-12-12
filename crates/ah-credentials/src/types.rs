// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Core types for the credentials management system

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::collections::HashSet;
use std::time::UNIX_EPOCH;

// Re-export AgentSoftware as the canonical agent type for credentials
pub use ah_domain_types::AgentSoftware;

/// Rate limit information collected from provider API responses
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub struct RateLimitInfo {
    /// Requests/messages consumed in the current window
    #[serde(default)]
    pub requests_used: Option<u64>,
    /// Maximum requests allowed per time window
    #[serde(default)]
    pub requests_limit: Option<u64>,
    /// Remaining requests in current window
    #[serde(default)]
    pub requests_remaining: Option<u64>,
    /// When the rate limit window resets (UTC timestamp)
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub reset_at: Option<DateTime<Utc>>,
    /// Explicit rate-limit window length in seconds, when known
    #[serde(default)]
    pub window_seconds: Option<u32>,
    /// When the rate-limit observation was collected
    #[serde(default = "default_observed_at")]
    #[schemars(with = "String")]
    pub observed_at: DateTime<Utc>,
    /// Usage percentage (0-100) if available from provider
    #[serde(default)]
    pub usage_percent: Option<u8>,
    /// M11 (provider-gated): number of consumable usage-limit **resets** banked
    /// on this account — tokens that reset the weekly limit ahead of the natural
    /// window boundary (currently OpenAI Codex/ChatGPT "banked resets"). Zero for
    /// providers without `supports_usage_reset`, or when undisclosed.
    #[serde(default)]
    pub available_resets: u32,
    /// M11: per-reset expiry timestamps — each banked reset vanishes if unredeemed
    /// (Codex/ChatGPT: 30 days after grant). The capacity planner tracks the
    /// soonest expiry as the use-it-or-lose-it deadline. Length need not equal
    /// `available_resets` when the provider discloses only some expiries.
    #[serde(default)]
    #[schemars(with = "Vec<String>")]
    pub reset_expiries: Vec<DateTime<Utc>>,
}

impl Default for RateLimitInfo {
    fn default() -> Self {
        Self {
            requests_used: None,
            requests_limit: None,
            requests_remaining: None,
            reset_at: None,
            window_seconds: None,
            observed_at: default_observed_at(),
            usage_percent: None,
            available_resets: 0,
            reset_expiries: Vec::new(),
        }
    }
}

impl RateLimitInfo {
    /// Convert browser usage-adapter telemetry into provider-neutral limit data.
    pub fn from_usage_record(record: &UsageRecord) -> Self {
        let requests_limit = record.messages_limit;
        let requests_remaining =
            requests_limit.map(|limit| limit.saturating_sub(record.messages_used));
        let usage_percent = requests_limit.and_then(|limit| {
            if limit == 0 {
                None
            } else {
                Some(((record.messages_used.saturating_mul(100) / limit).min(100)) as u8)
            }
        });

        Self {
            requests_used: Some(record.messages_used),
            requests_limit,
            requests_remaining,
            reset_at: record.window_reset_at,
            window_seconds: u32::try_from(record.window_seconds).ok(),
            observed_at: record.observed_at,
            usage_percent,
            available_resets: record.available_resets,
            reset_expiries: record.reset_expiries.clone(),
        }
    }

    /// Return used messages/requests even for older telemetry that only stored remaining quota.
    pub fn requests_used(&self) -> Option<u64> {
        self.requests_used.or_else(|| {
            let (limit, remaining) = (self.requests_limit?, self.requests_remaining?);
            Some(limit.saturating_sub(remaining))
        })
    }
}

fn default_observed_at() -> DateTime<Utc> {
    DateTime::<Utc>::from(UNIX_EPOCH)
}

/// Per-model usage-limit details returned by browser usage adapters.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, PartialEq, Default)]
pub struct UsageModelBreakdown {
    /// Provider-specific model identifier or display name.
    pub model: String,
    /// Messages consumed in this model/window, if exposed by the provider.
    pub messages_used: Option<u64>,
    /// Message limit for this model/window, if exposed by the provider.
    pub messages_limit: Option<u64>,
    /// Window length in seconds, if this model has its own window.
    pub window_seconds: Option<u64>,
    /// UTC timestamp when this model/window resets, if exposed.
    #[schemars(with = "Option<String>")]
    pub window_reset_at: Option<DateTime<Utc>>,
}

/// One limit window of a usage reading: one meter of the provider's usage
/// page.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, PartialEq, Default)]
pub struct UsageWindow {
    /// `""` for an account-wide window, otherwise the model family the meter
    /// is limited to (`opus`, `sonnet`).
    #[serde(default)]
    pub scope: String,
    /// The page's name for the meter, if it shows one.
    #[serde(default)]
    pub label: Option<String>,
    /// Messages consumed in this window.
    pub messages_used: u64,
    /// This window's message limit, or none when undisclosed.
    #[serde(default)]
    pub messages_limit: Option<u64>,
    /// This window's length in seconds.
    pub window_seconds: u64,
    /// UTC timestamp when this window resets, if shown.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub window_reset_at: Option<DateTime<Utc>>,
}

/// Usage-limit telemetry emitted by browser service adapters.
///
/// This mirrors `electron-app/src/main/browser-automation/adapters/types.ts`.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, PartialEq, Default)]
pub struct UsageRecord {
    /// Total messages consumed in the active usage window.
    pub messages_used: u64,
    /// Total message limit in the active usage window, or none when undisclosed.
    pub messages_limit: Option<u64>,
    /// Active usage window length in seconds.
    pub window_seconds: u64,
    /// UTC timestamp when the active usage window resets, if exposed.
    #[schemars(with = "Option<String>")]
    pub window_reset_at: Option<DateTime<Utc>>,
    /// Optional provider/model-level breakdowns.
    #[serde(default)]
    pub model_breakdown: Vec<UsageModelBreakdown>,
    /// Every limit window the page showed, one entry per meter, each with its
    /// own counts, length and reset. When present, these are the reading's
    /// windows and the top-level fields only repeat the first; when empty,
    /// the top-level fields are the reading's one window. Adapters emit one
    /// entry per meter and never sum meters or merge their windows
    /// (`specs/Account-Limits-Dashboard.md` § Window kinds and scopes).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<UsageWindow>,
    /// Provider identifier such as claude or gemini.
    pub provider: Option<String>,
    /// Provider-reported subscription tier, if visible.
    pub tier: Option<String>,
    /// UTC timestamp when the adapter observed the usage data.
    #[schemars(with = "String")]
    pub observed_at: DateTime<Utc>,
    /// M11: banked usage-limit resets observed on this account (provider-gated;
    /// zero when the provider has no reset mechanism or discloses none).
    #[serde(default)]
    pub available_resets: u32,
    /// M11: per-reset expiry timestamps, as observed by the usage adapter.
    #[serde(default)]
    #[schemars(with = "Vec<String>")]
    pub reset_expiries: Vec<DateTime<Utc>>,
    /// Extra provider-specific metadata that must not affect stable fields.
    #[serde(default)]
    pub metadata: BTreeMap<String, serde_json::Value>,
}

/// Provider capability (M11): does this agent's provider expose consumable
/// **usage-limit resets** — banked, expiring tokens that reset the weekly limit
/// ahead of the natural window boundary? Only such providers participate in the
/// horizon-aware capacity planner (`crate::selection` reset-spend + concentrate);
/// all other accounts are unaffected. Currently OpenAI Codex/ChatGPT only
/// (D6, confirmed 2026-09-09).
pub fn supports_usage_reset(agent: &AgentSoftware) -> bool {
    matches!(agent, AgentSoftware::Codex | AgentSoftware::CloudCodex)
}

/// Telemetry data collected during health verification
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, PartialEq, Default)]
#[serde(rename_all = "kebab-case")]
pub struct HealthTelemetry {
    /// When the credential was last verified (probed for validity)
    #[schemars(with = "Option<String>")]
    pub last_verified: Option<DateTime<Utc>>,

    /// Result of the last verification attempt
    pub last_verify_result: Option<VerifyResult>,

    /// Number of consecutive verification failures (for backoff logic)
    #[serde(default)]
    pub consecutive_failures: u32,

    /// When the next verification should be attempted (for backoff)
    #[schemars(with = "Option<String>")]
    pub next_verify_after: Option<DateTime<Utc>>,

    /// The legacy usage snapshot of `accounts.toml`: one merged reading per
    /// account, from before usage moved to the account limits store
    /// (`specs/Account-Limits-Dashboard.md` § What happens to the
    /// `accounts.toml` snapshot). Nothing writes it any more, and nothing
    /// reads it but the one-time import
    /// (`crate::account_limits::legacy_import`), whose daemon task clears it
    /// once the store holds it ([`crate::account_limits::clear_imported_snapshots`]).
    /// An absent value is not written, so a saved registry has no
    /// `rate-limits` table once imported. It stays readable so older files
    /// parse.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limits: Option<RateLimitInfo>,

    /// When the credential is expected to expire (if known)
    #[schemars(with = "Option<String>")]
    pub expires_at: Option<DateTime<Utc>>,

    /// Provider-reported plan/tier (e.g., "free", "pro", "enterprise")
    pub plan_tier: Option<String>,

    /// Human-readable notes from the last verification
    pub verify_notes: Option<String>,
}

/// Result of a verification attempt
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum VerifyResult {
    /// Credentials verified successfully
    Success,
    /// Credentials are expired
    Expired,
    /// Credentials are invalid (e.g., revoked, wrong format)
    Invalid,
    /// Network or API error during verification
    Error,
    /// Verification was skipped (e.g., no network, backoff in effect)
    Skipped,
}

impl HealthTelemetry {
    /// Create empty telemetry (no verification performed yet)
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a successful verification.
    ///
    /// Usage readings never land here: they are window observations of the
    /// account limits store (`specs/Account-Limits-Dashboard.md` § What
    /// happens to the `accounts.toml` snapshot, milestone AL9), so
    /// `rate_limits` is left as it is.
    pub fn record_success(&mut self, plan_tier: Option<String>) {
        self.last_verified = Some(Utc::now());
        self.last_verify_result = Some(VerifyResult::Success);
        self.consecutive_failures = 0;
        self.next_verify_after = None;
        if plan_tier.is_some() {
            self.plan_tier = plan_tier;
        }
        self.verify_notes = None;
    }

    /// Record the plan tier a usage reading reported, if any. The reading's
    /// windows go to the account limits store
    /// (`crate::account_limits::usage_record_observations`), never to
    /// `rate_limits`.
    pub fn record_plan_tier(&mut self, record: &UsageRecord) {
        if let Some(tier) = record.tier.as_ref().filter(|tier| !tier.trim().is_empty()) {
            self.plan_tier = Some(tier.clone());
        }
    }

    /// Record a failed verification with backoff calculation
    ///
    /// Uses exponential backoff: base_delay * 2^(failures-1), capped at max_delay
    pub fn record_failure(&mut self, result: VerifyResult, notes: Option<String>) {
        self.last_verified = Some(Utc::now());
        self.last_verify_result = Some(result);
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);

        // Exponential backoff: 30s, 60s, 120s, 240s, 480s, 960s, 1920s (capped at 30min)
        let base_delay_secs = 30i64;
        let max_delay_secs = 1800i64; // 30 minutes
        let backoff_secs = base_delay_secs
            .saturating_mul(1i64 << self.consecutive_failures.min(10).saturating_sub(1))
            .min(max_delay_secs);

        self.next_verify_after = Some(Utc::now() + chrono::Duration::seconds(backoff_secs));
        self.verify_notes = notes;
    }

    /// Check if we should skip verification due to backoff
    pub fn should_skip_verification(&self) -> bool {
        if let Some(next_after) = self.next_verify_after {
            Utc::now() < next_after
        } else {
            false
        }
    }

    /// Check if credentials are known to be expired
    pub fn is_known_expired(&self) -> bool {
        if let Some(expires_at) = self.expires_at {
            Utc::now() >= expires_at
        } else {
            false
        }
    }
}

/// Status of an account
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum AccountStatus {
    Active,
    Inactive,
    Expired,
    Error,
    /// The copy of a login that another device now holds
    /// (`specs/Remote-LLM-Proxy-Held-Login-Custody.md` § Retiring the other copies). A retired
    /// account is never projected, refreshed, imported, pushed or used for a
    /// launch; `ah credentials remove` deletes it.
    Retired,
}

/// The holder record of a rotating login that one vault device holds alone
/// (`specs/Remote-LLM-Proxy-Held-Logins.md` § Holding a login; the `[accounts.holder]`
/// table of `accounts.toml`).
///
/// On the proxy host that holds the login, the remote LLM proxy refreshes it
/// and serves it; every other copy is retired. The record carries no secret:
/// the refresh token appears only as the SHA-256 recorded when custody started.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, PartialEq, Eq)]
pub struct HolderRecord {
    /// The vault device id of the device that holds the login (as
    /// `ah credentials device list` prints it).
    pub device: String,
    /// When custody started.
    #[schemars(with = "String")]
    pub since: DateTime<Utc>,
    /// SHA-256 (lowercase hex) of the refresh token handed over when custody
    /// started; finds the copies to retire.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub handed_over_refresh_token_sha256: String,
    /// When the holder last committed a refresh.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub last_refresh: Option<DateTime<Utc>>,
    /// The failure code of the last refresh
    /// (`remote_proxy_held_credential_*`), or empty after a success.
    #[serde(default)]
    pub last_refresh_error: String,
    /// Why the last refresh failed when the code alone does not say: the
    /// provider's error code, or `interrupted_refresh`. Empty after a success.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub last_refresh_error_reason: String,
    /// The holder's own name for itself (`ah credentials device rename`), as
    /// the vault entries carry it so every device can show it
    /// (`specs/Vault-Account-Registry.md` § The held entry). `None` in a
    /// record written before that design.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
    /// Whether the remote LLM proxy serves the login (`llm-proxy`) or the
    /// holder's own agents use it (`device`). Absent in a record written
    /// before the vault account registry, which reads as `llm-proxy`: until
    /// then only the proxy held logins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serves: Option<crate::vault_account::HolderServes>,
    /// `held`, or `handover-pending` while a handover to `device` is in
    /// flight from `handover_from` (decision Q72). Absent reads as `held`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custody: Option<crate::vault_account::HolderCustody>,
    /// The device a pending handover comes from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handover_from: Option<String>,
}

impl HolderRecord {
    /// A record of custody starting now on `device`.
    pub fn new(
        device: impl Into<String>,
        handed_over_refresh_token_sha256: impl Into<String>,
    ) -> Self {
        Self {
            device: device.into(),
            since: Utc::now(),
            handed_over_refresh_token_sha256: handed_over_refresh_token_sha256.into(),
            last_refresh: None,
            last_refresh_error: String::new(),
            last_refresh_error_reason: String::new(),
            device_name: None,
            serves: None,
            custody: None,
            handover_from: None,
        }
    }

    /// What the record says the holder does with the login: `serves`, read
    /// as `llm-proxy` when the record predates the field.
    pub fn serves_or_default(&self) -> crate::vault_account::HolderServes {
        self.serves.unwrap_or(crate::vault_account::HolderServes::LlmProxy)
    }

    /// The record as the vault carries it: the custody fields only. The
    /// refresh state changes with every refresh and travels in the holder's
    /// status object instead (`specs/Vault-Account-Registry.md` § The held
    /// entry, decision Q87).
    pub fn custody_only(&self) -> Self {
        Self {
            last_refresh: None,
            last_refresh_error: String::new(),
            last_refresh_error_reason: String::new(),
            ..self.clone()
        }
    }
}

/// Account metadata and configuration
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, PartialEq)]
pub struct Account {
    /// User-friendly name for the account
    pub name: String,

    /// Type of agent this account is for
    #[serde(alias = "agent_type")]
    pub agent: AgentSoftware,

    /// Alternative names/identifiers for this account: names it answers to
    /// besides its label, whatever added them. A merge
    /// (`specs/Vault-Account-Credentials.md` Q82 rule 5) adds the absorbed
    /// account's name, and an operator may add any name. A merge joins only
    /// the account it was made into
    /// ([`crate::vault_account::VaultSnapshot::merge_is_current`]), but an
    /// alias joins whatever carries it: an operator who gives an account
    /// created again under a merge target's name the absorbed name as an
    /// alias joins the two, as any alias does.
    #[serde(default)]
    pub aliases: Vec<String>,

    /// Whether this account's credentials are encrypted
    #[serde(default)]
    pub encrypted: bool,

    /// Agent Browser Profile to use for browser-backed subscription telemetry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_profile: Option<String>,

    /// When this account was created (ISO 8601 string)
    #[schemars(with = "String")]
    pub created: DateTime<Utc>,

    /// When this account was last used (ISO 8601 string)
    #[schemars(with = "String")]
    pub last_used: DateTime<Utc>,

    /// Current status of the account
    pub status: AccountStatus,

    /// Health telemetry data (verification results, rate limits, expiry info)
    #[serde(default)]
    pub telemetry: HealthTelemetry,

    /// The credential-kind classification for this account's stored credential
    /// (M1). Drives the shareable-vs-per-executor scope rule. When `None`, the
    /// kind is classified on demand from the decrypted payload via
    /// [`crate::kind::CredentialKind::classify`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_kind: Option<crate::kind::CredentialKind>,

    /// The server holding this account's login mailbox, as the base URL
    /// `ah credentials email-forwarding setup` used (Inbound Email M3B,
    /// `specs/Email-Login-Link-Forwarding.md` § "CLI"). Not secret: the
    /// address itself is stored nowhere client-side. `ah credentials remove`
    /// revokes the mailbox there before removing the account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login_mailbox_server: Option<String>,

    /// The holder record of a rotating login one device holds alone
    /// (`specs/Remote-LLM-Proxy-Held-Logins.md` § Holding a login). `None` for every
    /// account that is not held.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder: Option<HolderRecord>,

    /// The credentials minted in this account, as this device knows them
    /// from the vault and from its own store (the `[[accounts.credentials]]`
    /// tables; `specs/Vault-Account-Credentials.md` § Local registry). Empty
    /// for an account this device has not seen in the vault yet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub credentials: Vec<crate::vault_account::LocalCredential>,

    /// What the vault says about the account itself (decision Q67), once
    /// this device has seen its entry; `None` before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault: Option<crate::vault_account::AccountVaultView>,

    /// The operator's short note on the account (`ah credentials note`;
    /// RLP-AREQ7): typically why the provider refuses it and who resolves
    /// it. Free text of at most [`MAX_NOTE_CHARS`] characters on one line,
    /// local to this host's registry (never synced), shown by `ah credentials
    /// status` and never exported as a metric label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,

    /// When [`Self::note`] was written (Unix ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_at_ms: Option<i64>,

    /// The account's standing record (`specs/Account-Onboarding.md` § The
    /// standing record, `MAS-AREQ8`): `None` reads as `active` with no
    /// source, so a registry written before the record existed reads
    /// unchanged. Unlike [`Self::note`] it is shared: it is carried in the
    /// account's vault object and stored by the hub. Read and written only
    /// through [`crate::standing`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standing: Option<crate::standing::AccountStanding>,
}

/// The longest operator note, in characters (`ah credentials note`).
pub const MAX_NOTE_CHARS: usize = 500;

/// The operator's note text as it is stored: trimmed, non-empty, on one
/// line (no control character), at most [`MAX_NOTE_CHARS`] characters. The
/// note is shown on every surface that shows the account, so it is also
/// not the place for a secret; that is the operator's to keep.
pub fn normalize_note(text: &str) -> crate::error::Result<String> {
    let text = text.trim();
    if text.is_empty() {
        return Err(crate::error::Error::Validation(
            "a note cannot be empty (use --clear to remove it)".to_string(),
        ));
    }
    one_line_text(text, "a note", MAX_NOTE_CHARS)
}

/// `text` (already trimmed) as stored by a field shown on every surface that
/// shows the account (the operator's note, the standing's detail): at most
/// `max` characters on one line, no control character. `what` names the
/// field in the refusal ("a note").
pub(crate) fn one_line_text(text: &str, what: &str, max: usize) -> crate::error::Result<String> {
    let length = text.chars().count();
    if length > max {
        return Err(crate::error::Error::Validation(format!(
            "{what} is at most {max} characters; this one has {length}"
        )));
    }
    if text.chars().any(char::is_control) {
        return Err(crate::error::Error::Validation(format!(
            "{what} is one line without control characters"
        )));
    }
    Ok(text.to_string())
}

impl Account {
    /// Create a new account with the given parameters
    pub fn new(name: String, agent: AgentSoftware) -> Self {
        let now = Utc::now();
        Self {
            name,
            agent,
            aliases: Vec::new(),
            encrypted: false,
            browser_profile: None,
            created: now,
            last_used: now,
            status: AccountStatus::Active,
            telemetry: HealthTelemetry::default(),
            credential_kind: None,
            login_mailbox_server: None,
            holder: None,
            credentials: Vec::new(),
            vault: None,
            note: None,
            note_at_ms: None,
            standing: None,
        }
    }

    /// Whether this entry is a **metadata entry** (decision Q68): an account
    /// the vault lists whose secrets are all on other devices. It has no key
    /// file here and is never launched, refreshed, projected or sealed.
    pub fn is_metadata_entry(&self) -> bool {
        self.vault.as_ref().is_some_and(|view| view.metadata_only)
    }

    /// Set this account's credential-kind classification (builder style).
    pub fn with_credential_kind(mut self, kind: crate::kind::CredentialKind) -> Self {
        self.credential_kind = Some(kind);
        self
    }

    /// The credential-kind scope for this account, if a kind has been recorded.
    ///
    /// Returns `None` when the kind has not been classified yet (callers then
    /// classify from the decrypted payload). A recorded kind maps directly to
    /// its [`crate::kind::CredentialScope`].
    pub fn credential_scope(&self) -> Option<crate::kind::CredentialScope> {
        self.credential_kind.map(|kind| kind.scope())
    }

    /// Add an alias to this account
    pub fn add_alias(&mut self, alias: String) {
        if !self.aliases.contains(&alias) {
            self.aliases.push(alias);
        }
    }

    /// Remove an alias from this account
    pub fn remove_alias(&mut self, alias: &str) {
        self.aliases.retain(|a| a != alias);
    }

    /// Update the last used timestamp
    pub fn mark_used(&mut self) {
        self.last_used = Utc::now();
    }

    /// Check if this account has the given alias
    pub fn has_alias(&self, alias: &str) -> bool {
        self.aliases.iter().any(|a| a == alias)
    }

    /// Get all identifiers for this account (name + aliases)
    pub fn all_identifiers(&self) -> HashSet<&str> {
        let mut identifiers: HashSet<&str> = HashSet::new();
        identifiers.insert(&self.name);
        for alias in &self.aliases {
            identifiers.insert(alias);
        }
        identifiers
    }
}

/// Registry containing all accounts
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, Default)]
pub struct AccountRegistry {
    /// List of all accounts
    pub accounts: Vec<Account>,
}

impl AccountRegistry {
    /// Create a new empty registry
    pub fn new() -> Self {
        Self::default()
    }

    /// Add an account to the registry
    pub fn add_account(&mut self, account: Account) {
        self.accounts.push(account);
    }

    /// Remove an account by name (removes first matching account).
    ///
    /// Note: With the new storage layout, multiple accounts can share the same name
    /// (for different agents). Use `remove_account_by_name_and_agent` for precise removal.
    pub fn remove_account(&mut self, name: &str) -> Option<Account> {
        let pos = self.accounts.iter().position(|a| a.name == name)?;
        Some(self.accounts.remove(pos))
    }

    /// Remove an account by (name, agent) pair for precise removal.
    pub fn remove_account_by_name_and_agent(
        &mut self,
        name: &str,
        agent: &AgentSoftware,
    ) -> Option<Account> {
        let pos = self.accounts.iter().position(|a| a.name == name && &a.agent == agent)?;
        Some(self.accounts.remove(pos))
    }

    /// Find an account by name or alias.
    ///
    /// Note: With the new storage layout, if multiple accounts share the same name
    /// (for different agents), this returns the first match. Use
    /// `find_account_by_name_and_agent` for precise lookup.
    pub fn find_account(&self, identifier: &str) -> Option<&Account> {
        self.accounts
            .iter()
            .find(|account| account.name == identifier || account.has_alias(identifier))
    }

    /// Find an account by exact (name, agent) pair.
    pub fn find_account_by_name_and_agent(
        &self,
        name: &str,
        agent: &AgentSoftware,
    ) -> Option<&Account> {
        self.accounts
            .iter()
            .find(|account| account.name == name && &account.agent == agent)
    }

    /// Find an account by name or alias (mutable)
    pub fn find_account_mut(&mut self, identifier: &str) -> Option<&mut Account> {
        self.accounts
            .iter_mut()
            .find(|account| account.name == identifier || account.has_alias(identifier))
    }

    /// Get all accounts for a specific agent software type
    pub fn accounts_for_agent(&self, agent: &AgentSoftware) -> Vec<&Account> {
        self.accounts.iter().filter(|account| account.agent == *agent).collect()
    }

    /// Get active accounts for a specific agent software type.
    ///
    /// Returns only accounts with `AccountStatus::Active`, sorted by `last_used`
    /// (most recently used first) for consistent ordering.
    pub fn active_accounts_for_agent(&self, agent: &AgentSoftware) -> Vec<&Account> {
        let mut accounts: Vec<_> = self
            .accounts
            .iter()
            .filter(|account| account.agent == *agent && account.status == AccountStatus::Active)
            .collect();
        // Sort by last_used descending (most recently used first)
        accounts.sort_by(|a, b| b.last_used.cmp(&a.last_used));
        accounts
    }

    /// Check if an identifier (name or alias) is already taken.
    ///
    /// Note: With the new storage layout, account names can be shared across
    /// different agents. This checks if ANY account uses this identifier.
    pub fn is_identifier_taken(&self, identifier: &str) -> bool {
        self.accounts
            .iter()
            .any(|account| account.all_identifiers().contains(identifier))
    }

    /// Check if an alias is already taken (ignores account names).
    ///
    /// Aliases must be globally unique across all accounts.
    pub fn is_alias_taken(&self, alias: &str) -> bool {
        self.accounts.iter().any(|account| account.has_alias(alias))
    }

    /// Get the number of accounts in the registry
    pub fn len(&self) -> usize {
        self.accounts.len()
    }

    /// Check if the registry is empty
    pub fn is_empty(&self) -> bool {
        self.accounts.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_process_output::ReliableOutput;
    use serde_json::json;
    use std::io::Write;
    use std::process::Command;

    /// Locate the `node` executable so tests that shell out to a Node.js
    /// script can find it without depending on the inherited PATH.
    ///
    /// Nextest can strip the DIY node install dir from the test binary's
    /// PATH (see `test_usage_record_schema_round_trip` for the failure
    /// mode). We try `where node.exe` / `which node` first — both live in
    /// system directories that are on PATH under any reasonable Windows or
    /// POSIX login — and fall back to a bare `Command::new("node")` probe
    /// in case a niche PATH still resolves the name.
    ///
    /// Returns `None` when node is genuinely not available. Tests that need a
    /// JS runtime should fail with a diagnostic so the Nix test environment can
    /// be fixed instead of silently accepting a weaker check.
    fn find_node_executable() -> Option<std::path::PathBuf> {
        let (locator, target) = if cfg!(windows) {
            ("where", "node.exe")
        } else {
            ("which", "node")
        };
        if let Ok(out) = Command::new(locator).arg(target).reliable_output() {
            if out.status.success() {
                if let Some(line) = String::from_utf8_lossy(&out.stdout).lines().next() {
                    let candidate = std::path::PathBuf::from(line.trim());
                    if candidate.is_file() {
                        return Some(candidate);
                    }
                }
            }
        }
        // Fallback: bare-name probe. If the PATH resolves "node" for us we
        // let Command::new do the same resolution when we actually spawn.
        if let Ok(out) = Command::new("node").arg("--version").reliable_output() {
            if out.status.success() {
                return Some(std::path::PathBuf::from("node"));
            }
        }
        None
    }

    /// Verifies new Account has correct defaults for name, agent, and status.
    #[test]
    fn test_account_creation() {
        let account = Account::new("test-account".to_string(), AgentSoftware::Codex);
        assert_eq!(account.name, "test-account");
        assert_eq!(account.agent, AgentSoftware::Codex);
        assert!(account.aliases.is_empty());
        assert!(!account.encrypted);
        assert_eq!(account.status, AccountStatus::Active);
    }

    /// Tests adding aliases and retrieving all identifiers for an account.
    #[test]
    fn test_account_aliases() {
        let mut account = Account::new("test-account".to_string(), AgentSoftware::Codex);
        account.add_alias("alias1".to_string());
        account.add_alias("alias2".to_string());

        assert!(account.has_alias("alias1"));
        assert!(account.has_alias("alias2"));
        assert!(!account.has_alias("alias3"));

        let identifiers: Vec<&str> = account.all_identifiers().into_iter().collect();
        assert!(identifiers.contains(&"test-account"));
        assert!(identifiers.contains(&"alias1"));
        assert!(identifiers.contains(&"alias2"));
    }

    /// Verifies mark_used updates the last_used timestamp.
    #[test]
    fn test_account_mark_used() {
        let mut account = Account::new("test-account".to_string(), AgentSoftware::Codex);
        let original_time = account.last_used;

        std::thread::sleep(std::time::Duration::from_millis(1));
        account.mark_used();

        assert!(account.last_used > original_time);
    }

    /// Tests AccountRegistry add, find, remove, and agent filtering operations.
    #[test]
    fn test_registry_operations() {
        let mut registry = AccountRegistry::new();

        // Test empty registry
        assert!(registry.is_empty());
        assert_eq!(registry.len(), 0);

        // Add accounts
        let account1 = Account::new("codex-work".to_string(), AgentSoftware::Codex);
        let account2 = Account::new("claude-personal".to_string(), AgentSoftware::Claude);

        registry.add_account(account1.clone());
        registry.add_account(account2.clone());

        assert_eq!(registry.len(), 2);
        assert!(!registry.is_empty());

        // Test finding accounts
        assert_eq!(registry.find_account("codex-work"), Some(&account1));
        assert_eq!(registry.find_account("claude-personal"), Some(&account2));
        assert_eq!(registry.find_account("nonexistent"), None);

        // Test accounts for agent
        let codex_accounts = registry.accounts_for_agent(&AgentSoftware::Codex);
        assert_eq!(codex_accounts.len(), 1);
        assert_eq!(codex_accounts[0].name, "codex-work");

        // Test identifier conflicts
        assert!(registry.is_identifier_taken("codex-work"));
        assert!(registry.is_identifier_taken("claude-personal"));
        assert!(!registry.is_identifier_taken("available-name"));

        // Test removal
        let removed = registry.remove_account("codex-work");
        assert_eq!(removed, Some(account1));
        assert_eq!(registry.len(), 1);
        assert_eq!(registry.find_account("codex-work"), None);
    }

    // =========================================================================
    // M9 active_accounts_for_agent Tests
    // =========================================================================

    /// Test: active_accounts_for_agent filters by Active status.
    #[test]
    fn test_active_accounts_for_agent_filters_inactive() {
        let mut registry = AccountRegistry::new();

        // Add mix of active and inactive accounts
        let mut active1 = Account::new("active1".to_string(), AgentSoftware::Claude);
        active1.status = AccountStatus::Active;

        let mut inactive = Account::new("inactive".to_string(), AgentSoftware::Claude);
        inactive.status = AccountStatus::Inactive;

        let mut expired = Account::new("expired".to_string(), AgentSoftware::Claude);
        expired.status = AccountStatus::Expired;

        let mut error = Account::new("error".to_string(), AgentSoftware::Claude);
        error.status = AccountStatus::Error;

        let mut active2 = Account::new("active2".to_string(), AgentSoftware::Claude);
        active2.status = AccountStatus::Active;

        registry.add_account(active1);
        registry.add_account(inactive);
        registry.add_account(expired);
        registry.add_account(error);
        registry.add_account(active2);

        let active_accounts = registry.active_accounts_for_agent(&AgentSoftware::Claude);
        assert_eq!(
            active_accounts.len(),
            2,
            "Should only return active accounts"
        );

        let names: Vec<_> = active_accounts.iter().map(|a| a.name.as_str()).collect();
        assert!(names.contains(&"active1"), "Should include active1");
        assert!(names.contains(&"active2"), "Should include active2");
    }

    /// Test: active_accounts_for_agent sorts by last_used descending.
    #[test]
    fn test_active_accounts_for_agent_sorted_by_last_used() {
        let mut registry = AccountRegistry::new();

        // Create accounts with different last_used times
        let mut oldest = Account::new("oldest".to_string(), AgentSoftware::Codex);
        oldest.status = AccountStatus::Active;
        oldest.last_used = chrono::Utc::now() - chrono::Duration::days(7);
        oldest.created = oldest.last_used - chrono::Duration::hours(1);

        let mut middle = Account::new("middle".to_string(), AgentSoftware::Codex);
        middle.status = AccountStatus::Active;
        middle.last_used = chrono::Utc::now() - chrono::Duration::days(3);
        middle.created = middle.last_used - chrono::Duration::hours(1);

        let mut newest = Account::new("newest".to_string(), AgentSoftware::Codex);
        newest.status = AccountStatus::Active;
        // newest uses default (now)

        // Add in random order
        registry.add_account(middle);
        registry.add_account(oldest);
        registry.add_account(newest);

        let accounts = registry.active_accounts_for_agent(&AgentSoftware::Codex);
        assert_eq!(accounts.len(), 3);
        assert_eq!(accounts[0].name, "newest", "Most recent should be first");
        assert_eq!(accounts[1].name, "middle", "Middle should be second");
        assert_eq!(accounts[2].name, "oldest", "Oldest should be last");
    }

    /// Test: active_accounts_for_agent filters by agent type.
    #[test]
    fn test_active_accounts_for_agent_filters_by_agent() {
        let mut registry = AccountRegistry::new();

        let mut claude = Account::new("claude-account".to_string(), AgentSoftware::Claude);
        claude.status = AccountStatus::Active;

        let mut codex = Account::new("codex-account".to_string(), AgentSoftware::Codex);
        codex.status = AccountStatus::Active;

        registry.add_account(claude);
        registry.add_account(codex);

        let claude_accounts = registry.active_accounts_for_agent(&AgentSoftware::Claude);
        assert_eq!(claude_accounts.len(), 1);
        assert_eq!(claude_accounts[0].name, "claude-account");

        let codex_accounts = registry.active_accounts_for_agent(&AgentSoftware::Codex);
        assert_eq!(codex_accounts.len(), 1);
        assert_eq!(codex_accounts[0].name, "codex-account");
    }

    /// Test: active_accounts_for_agent returns empty for no matches.
    #[test]
    fn test_active_accounts_for_agent_empty() {
        let registry = AccountRegistry::new();
        let accounts = registry.active_accounts_for_agent(&AgentSoftware::Claude);
        assert!(accounts.is_empty(), "Empty registry should return empty");
    }

    /// Verifies AccountRegistry serializes to TOML and deserializes correctly.
    #[test]
    fn test_toml_round_trip() {
        let mut registry = AccountRegistry::new();
        let mut account = Account::new("test-account".to_string(), AgentSoftware::Codex);
        account.add_alias("alias1".to_string());
        account.encrypted = true;
        account.browser_profile = Some("work-chatgpt".to_string());
        account.status = AccountStatus::Active;

        registry.add_account(account);

        // Serialize to TOML
        let toml_string = toml::to_string_pretty(&registry).unwrap();

        // Deserialize back
        let deserialized: AccountRegistry = toml::from_str(&toml_string).unwrap();

        assert_eq!(deserialized.len(), 1);
        let deserialized_account = deserialized.find_account("test-account").unwrap();
        assert_eq!(deserialized_account.name, "test-account");
        assert_eq!(deserialized_account.agent, AgentSoftware::Codex);
        assert_eq!(deserialized_account.aliases, vec!["alias1"]);
        assert!(deserialized_account.encrypted);
        assert_eq!(
            deserialized_account.browser_profile.as_deref(),
            Some("work-chatgpt")
        );
        assert_eq!(deserialized_account.status, AccountStatus::Active);
    }

    /// Verifies TypeScript UsageRecord JSON deserializes into the Rust mirror
    /// without losing stable fields.
    #[test]
    // Skip-path diagnostics go straight to stderr so nextest surfaces them when
    // the JS toolchain isn't materialized; tracing is not wired for this probe.
    #[allow(clippy::disallowed_methods)]
    fn test_usage_record_schema_round_trip() {
        let log = crate::test_utils::setup_test_logging("test_usage_record_schema_round_trip");
        let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let repo_root = manifest_dir.parent().and_then(std::path::Path::parent).expect("repo root");

        // We drive tsx by invoking node.exe directly against tsx's `cli.mjs`
        // rather than through `node_modules/.bin/tsx(.cmd)`. Two reasons:
        //  1. The Windows shim `tsx.cmd` delegates to a bare `node` PATH
        //     lookup (see the `.cmd` body). Under nextest the test binary's
        //     inherited PATH does not always include the node install dir,
        //     so that lookup fails with
        //     "'node' is not recognized as an internal or external command".
        //  2. Spawning `.cmd` shims from Rust routes through cmd.exe and
        //     rebinds argument quoting; skipping the shim removes that class
        //     of surprises.
        let tsx_cli = repo_root.join("node_modules/tsx/dist/cli.mjs");
        assert!(
            tsx_cli.is_file(),
            "tsx cli.mjs not found at {}; run `yarn install` at the repo root to materialize it; log={} size={} bytes",
            tsx_cli.display(),
            log.display(),
            std::fs::metadata(&log).map(|m| m.len()).unwrap_or(0)
        );

        let node = find_node_executable().unwrap_or_else(|| {
            panic!(
                "node executable not found; neither `where`/`which node` nor a bare `node --version` succeeded; log={} size={} bytes",
                log.display(),
                std::fs::metadata(&log).map(|m| m.len()).unwrap_or(0)
            )
        });

        let types_url = format!(
            "file://{}",
            repo_root
                .join("electron-app/src/main/browser-automation/adapters/types.ts")
                .display()
        );
        let temp = tempfile::tempdir().expect("tempdir");
        let script_path = temp.path().join("usage-record-round-trip.ts");
        std::fs::write(
            &script_path,
            format!(
                r#"
import {{ usageRecordToJson }} from {types_url:?};

const record = usageRecordToJson({{
  provider: 'claude',
  tier: 'pro',
  messages_used: 12,
  messages_limit: 45,
  window_seconds: 18000,
  window_reset_at: '2026-06-19T12:00:00.000Z',
  observed_at: '2026-06-19T07:00:00.000Z',
  model_breakdown: [{{
    model: 'session',
    messages_used: 12,
    messages_limit: 45,
    window_seconds: 18000,
    window_reset_at: '2026-06-19T12:00:00.000Z',
  }}],
  metadata: {{ source_kind: 'settings_usage_dom' }},
}});

process.stdout.write(JSON.stringify(record));
"#
            ),
        )
        .expect("write ts round-trip script");

        let mut cmd = Command::new(&node);
        cmd.arg(&tsx_cli).arg(&script_path);
        // If we resolved node to an absolute path, make sure its directory is
        // on PATH for any child that node itself might spawn (tsx's ESM loader
        // occasionally shells out). We only prepend; we do not clear the rest
        // of the environment so parent variables (TMP, USERPROFILE, ...) still
        // reach node.
        if let Some(dir) = node.parent().filter(|d| !d.as_os_str().is_empty()) {
            let existing = std::env::var_os("PATH").unwrap_or_default();
            let mut entries: Vec<std::path::PathBuf> = vec![dir.to_path_buf()];
            entries.extend(std::env::split_paths(&existing));
            if let Ok(new_path) = std::env::join_paths(entries) {
                cmd.env("PATH", new_path);
            }
        }
        let output = cmd
            .reliable_output()
            .unwrap_or_else(|err| panic!("run {} {}: {err}", node.display(), tsx_cli.display()));
        let mut log_file = std::fs::OpenOptions::new().append(true).open(&log).expect("open log");
        writeln!(log_file, "node={}", node.display()).unwrap();
        writeln!(log_file, "tsx_cli={}", tsx_cli.display()).unwrap();
        writeln!(log_file, "status={}", output.status).unwrap();
        writeln!(log_file, "-- stdout --").unwrap();
        log_file.write_all(&output.stdout).unwrap();
        writeln!(log_file, "\n-- stderr --").unwrap();
        log_file.write_all(&output.stderr).unwrap();

        assert!(
            output.status.success(),
            "TypeScript UsageRecord serialization failed; log={} size={} bytes",
            log.display(),
            std::fs::metadata(&log).map(|m| m.len()).unwrap_or(0)
        );

        let ts_json: serde_json::Value =
            serde_json::from_slice(&output.stdout).expect("typescript usage JSON");
        let record: UsageRecord = serde_json::from_value(ts_json).expect("deserialize UsageRecord");
        let rust_json = serde_json::to_value(&record).expect("reserialize UsageRecord");
        let expected = json!({
            "provider": "claude",
            "tier": "pro",
            "messages_used": 12,
            "messages_limit": 45,
            "window_seconds": 18000,
            "window_reset_at": "2026-06-19T12:00:00Z",
            "observed_at": "2026-06-19T07:00:00Z",
            "model_breakdown": [{
                "model": "session",
                "messages_used": 12,
                "messages_limit": 45,
                "window_seconds": 18000,
                "window_reset_at": "2026-06-19T12:00:00Z"
            }],
            // M11 (provider-gated usage-limit resets): both fields are part of the
            // canonical UsageRecord wire shape and serialize on every provider,
            // defaulting to 0 / empty when — as here for Claude — the provider has
            // no reset mechanism (see `supports_usage_reset`).
            "available_resets": 0,
            "reset_expiries": [],
            "metadata": { "source_kind": "settings_usage_dom" }
        });
        assert_eq!(rust_json, expected);
    }

    // =========================================================================
    // Telemetry Persistence Tests - M6 Verification Requirement 2
    // =========================================================================

    /// Test: Status and limits are updated atomically and survive serialization.
    ///
    /// This verifies that telemetry data (last_verified, rate_limits, expiry, etc.)
    /// is properly serialized to TOML and deserialized back without data loss.
    #[test]
    fn test_telemetry_persistence_round_trip() {
        let mut registry = AccountRegistry::new();
        let mut account = Account::new("telemetry-test".to_string(), AgentSoftware::Codex);

        // Set up comprehensive telemetry data
        account.telemetry.last_verified = Some(Utc::now());
        account.telemetry.last_verify_result = Some(VerifyResult::Success);
        account.telemetry.consecutive_failures = 0;
        account.telemetry.rate_limits = Some(RateLimitInfo {
            requests_used: Some(150),
            requests_limit: Some(1000),
            requests_remaining: Some(850),
            reset_at: Some(Utc::now() + chrono::Duration::hours(1)),
            window_seconds: Some(3600),
            observed_at: Utc::now(),
            usage_percent: Some(15),
            ..Default::default()
        });
        account.telemetry.expires_at = Some(Utc::now() + chrono::Duration::days(30));
        account.telemetry.plan_tier = Some("pro".to_string());
        account.telemetry.verify_notes = Some("Last verification successful".to_string());

        registry.add_account(account.clone());

        // Serialize to TOML (simulating write to disk)
        let toml_string = toml::to_string_pretty(&registry).unwrap();

        // Deserialize back (simulating read from disk after process restart)
        let deserialized: AccountRegistry = toml::from_str(&toml_string).unwrap();

        // Verify all telemetry data survived the round-trip
        let restored_account = deserialized.find_account("telemetry-test").unwrap();
        let restored_telemetry = &restored_account.telemetry;

        assert!(
            restored_telemetry.last_verified.is_some(),
            "last_verified should persist"
        );
        assert_eq!(
            restored_telemetry.last_verify_result,
            Some(VerifyResult::Success),
            "last_verify_result should persist"
        );
        assert_eq!(
            restored_telemetry.consecutive_failures, 0,
            "consecutive_failures should persist"
        );

        // Verify rate limits
        let rate_limits =
            restored_telemetry.rate_limits.as_ref().expect("rate_limits should persist");
        assert_eq!(rate_limits.requests_limit, Some(1000));
        assert_eq!(rate_limits.requests_used(), Some(150));
        assert_eq!(rate_limits.requests_remaining, Some(850));
        assert!(rate_limits.reset_at.is_some());
        assert_eq!(rate_limits.window_seconds, Some(3600));
        assert_ne!(rate_limits.observed_at, default_observed_at());
        assert_eq!(rate_limits.usage_percent, Some(15));

        // Verify other telemetry fields
        assert!(
            restored_telemetry.expires_at.is_some(),
            "expires_at should persist"
        );
        assert_eq!(
            restored_telemetry.plan_tier,
            Some("pro".to_string()),
            "plan_tier should persist"
        );
        assert_eq!(
            restored_telemetry.verify_notes,
            Some("Last verification successful".to_string()),
            "verify_notes should persist"
        );
    }

    /// Test: Telemetry with failure state persists correctly.
    ///
    /// Verifies that backoff state (consecutive_failures, next_verify_after)
    /// survives serialization.
    #[test]
    fn test_telemetry_failure_state_persistence() {
        let mut registry = AccountRegistry::new();
        let mut account = Account::new("failure-state".to_string(), AgentSoftware::Claude);

        // Simulate failure state with backoff
        account.telemetry.last_verified = Some(Utc::now() - chrono::Duration::minutes(5));
        account.telemetry.last_verify_result = Some(VerifyResult::Error);
        account.telemetry.consecutive_failures = 3;
        account.telemetry.next_verify_after = Some(Utc::now() + chrono::Duration::minutes(10));
        account.telemetry.verify_notes = Some("API rate limit exceeded".to_string());

        registry.add_account(account);

        // Serialize and deserialize
        let toml_string = toml::to_string_pretty(&registry).unwrap();
        let deserialized: AccountRegistry = toml::from_str(&toml_string).unwrap();

        let restored = deserialized.find_account("failure-state").unwrap();

        // Verify failure state persists
        assert_eq!(
            restored.telemetry.last_verify_result,
            Some(VerifyResult::Error)
        );
        assert_eq!(restored.telemetry.consecutive_failures, 3);
        assert!(
            restored.telemetry.next_verify_after.is_some(),
            "Backoff time should persist"
        );
        assert_eq!(
            restored.telemetry.verify_notes,
            Some("API rate limit exceeded".to_string())
        );
    }

    /// Test: Empty telemetry deserializes to defaults.
    ///
    /// Ensures backward compatibility - accounts without telemetry data
    /// (created before M6) should deserialize with default telemetry.
    #[test]
    fn test_telemetry_backward_compatibility() {
        // Simulate an old-format TOML without telemetry fields
        // Note: AgentSoftware enum uses PascalCase for serialization
        let old_format_toml = r#"
[[accounts]]
name = "legacy-account"
agent = "Codex"
aliases = []
encrypted = false
created = "2025-01-01T00:00:00Z"
last_used = "2025-01-01T00:00:00Z"
status = "active"
"#;

        let registry: AccountRegistry = toml::from_str(old_format_toml).unwrap();
        let account = registry.find_account("legacy-account").unwrap();

        // Telemetry should be default (empty/none values)
        assert!(
            account.telemetry.last_verified.is_none(),
            "Default telemetry should have no last_verified"
        );
        assert!(
            account.telemetry.last_verify_result.is_none(),
            "Default telemetry should have no last_verify_result"
        );
        assert_eq!(
            account.telemetry.consecutive_failures, 0,
            "Default telemetry should have zero failures"
        );
        assert!(
            account.telemetry.rate_limits.is_none(),
            "Default telemetry should have no rate_limits"
        );
    }

    #[test]
    fn test_rate_limit_info_window_seconds_serde() {
        let observed_at: DateTime<Utc> =
            DateTime::parse_from_rfc3339("2026-06-19T08:30:00Z").unwrap().into();
        let reset_at: DateTime<Utc> =
            DateTime::parse_from_rfc3339("2026-06-19T13:30:00Z").unwrap().into();
        let info = RateLimitInfo {
            requests_used: Some(12),
            requests_limit: Some(45),
            requests_remaining: Some(33),
            reset_at: Some(reset_at),
            window_seconds: Some(18_000),
            observed_at,
            usage_percent: Some(26),
            ..Default::default()
        };

        let toml = toml::to_string_pretty(&info).expect("serialize rate limit info");
        assert!(
            toml.contains("window-seconds = 18000"),
            "new telemetry should persist explicit window length: {toml}"
        );
        assert!(
            toml.contains("observed-at = \"2026-06-19T08:30:00Z\""),
            "new telemetry should persist observation time: {toml}"
        );
        let restored: RateLimitInfo = toml::from_str(&toml).expect("deserialize rate limit info");
        assert_eq!(restored, info);

        let older_info_toml = r#"
requests-limit = 45
requests-remaining = 33
reset-at = "2026-06-19T13:30:00Z"
usage-percent = 26
"#;
        let older: RateLimitInfo =
            toml::from_str(older_info_toml).expect("old RateLimitInfo deserializes");
        assert_eq!(older.requests_used(), Some(12));
        assert_eq!(older.window_seconds, None);
        assert_eq!(older.observed_at, default_observed_at());

        let older_registry_toml = r#"
[[accounts]]
name = "legacy-window"
agent = "Claude"
aliases = []
encrypted = false
created = "2026-06-18T00:00:00Z"
last_used = "2026-06-18T00:00:00Z"
status = "active"

[accounts.telemetry.rate-limits]
requests-limit = 100
requests-remaining = 90
reset-at = "2026-06-20T00:00:00Z"
usage-percent = 10
"#;
        let registry: AccountRegistry =
            toml::from_str(older_registry_toml).expect("old accounts.toml deserializes");
        let account = registry.find_account("legacy-window").expect("legacy account");
        let limits = account.telemetry.rate_limits.as_ref().expect("rate limits");
        assert_eq!(limits.requests_used(), Some(10));
        assert_eq!(limits.window_seconds, None);
        assert_eq!(limits.observed_at, default_observed_at());

        let record = UsageRecord {
            messages_used: 12,
            messages_limit: Some(45),
            window_seconds: 18_000,
            window_reset_at: Some(reset_at),
            model_breakdown: Vec::new(),
            provider: Some("claude".to_string()),
            tier: Some("pro".to_string()),
            observed_at,
            metadata: BTreeMap::new(),
            ..Default::default()
        };
        let converted = RateLimitInfo::from_usage_record(&record);
        assert_eq!(converted.requests_used, Some(12));
        assert_eq!(converted.requests_limit, Some(45));
        assert_eq!(converted.requests_remaining, Some(33));
        assert_eq!(converted.window_seconds, Some(18_000));
        assert_eq!(converted.observed_at, observed_at);
        assert_eq!(converted.usage_percent, Some(26));
    }

    /// Test: All VerifyResult variants serialize correctly.
    #[test]
    fn test_verify_result_serialization() {
        let variants = [
            (VerifyResult::Success, "success"),
            (VerifyResult::Expired, "expired"),
            (VerifyResult::Invalid, "invalid"),
            (VerifyResult::Error, "error"),
            (VerifyResult::Skipped, "skipped"),
        ];

        for (variant, expected_str) in variants {
            let json = serde_json::to_string(&variant).unwrap();
            assert!(
                json.contains(expected_str),
                "VerifyResult::{:?} should serialize to '{}'",
                variant,
                expected_str
            );

            // Verify round-trip
            let deserialized: VerifyResult = serde_json::from_str(&json).unwrap();
            assert_eq!(deserialized, variant, "Round-trip should preserve variant");
        }
    }

    /// Test: HealthTelemetry methods work correctly.
    #[test]
    fn test_health_telemetry_methods() {
        let mut telemetry = HealthTelemetry::new();

        // Test initial state
        assert!(!telemetry.should_skip_verification());
        assert!(!telemetry.is_known_expired());

        // Test record_success. A legacy usage snapshot not yet imported is
        // left exactly as it was: usage is the account limits store's (AL9).
        let legacy = RateLimitInfo {
            requests_used: Some(50),
            requests_limit: Some(100),
            requests_remaining: Some(50),
            reset_at: None,
            window_seconds: None,
            observed_at: Utc::now(),
            usage_percent: Some(50),
            ..Default::default()
        };
        telemetry.rate_limits = Some(legacy.clone());
        telemetry.record_success(Some("enterprise".to_string()));

        assert!(telemetry.last_verified.is_some());
        assert_eq!(telemetry.last_verify_result, Some(VerifyResult::Success));
        assert_eq!(telemetry.consecutive_failures, 0);
        assert!(telemetry.next_verify_after.is_none());
        assert_eq!(telemetry.rate_limits, Some(legacy));
        assert_eq!(telemetry.plan_tier, Some("enterprise".to_string()));

        // Test record_failure
        telemetry.record_failure(VerifyResult::Error, Some("Connection failed".to_string()));

        assert_eq!(telemetry.last_verify_result, Some(VerifyResult::Error));
        assert_eq!(telemetry.consecutive_failures, 1);
        assert!(telemetry.next_verify_after.is_some());
        assert_eq!(
            telemetry.verify_notes,
            Some("Connection failed".to_string())
        );
    }

    #[test]
    fn a_note_is_trimmed_at_most_500_characters_on_one_line_and_not_empty() {
        assert_eq!(
            normalize_note("  unpaid invoice  ").unwrap(),
            "unpaid invoice"
        );
        assert!(
            normalize_note(&"é".repeat(MAX_NOTE_CHARS)).is_ok(),
            "500 characters, not bytes"
        );
        assert!(normalize_note(&"x".repeat(MAX_NOTE_CHARS + 1)).is_err());
        assert!(normalize_note("   ").is_err());
        assert!(normalize_note("two\nlines").is_err());
        assert!(normalize_note("bell\u{7}").is_err());
    }
}
