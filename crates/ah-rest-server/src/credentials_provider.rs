// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Local credentials provider seam for the M12 credentials REST API
//! (Credential-Automation).
//!
//! The vault-holding daemon exposes per-executor credential **health/metadata**
//! over REST so the WebUI (M13) / TUI (M14) can render an account's status matrix
//! and drive Refresh-now / Verify / 2FA / browser-session / reset actions —
//! WITHOUT ever moving credential plaintext across the wire.
//!
//! This module defines:
//!
//! * the metadata **view types** ([`CredentialHealthView`], [`ExecutorHealthEntry`],
//!   [`FactorView`], [`BrowserSessionView`], and the action outcomes). By
//!   construction NONE of these carry a token, cookie value, seed, or any sealed
//!   byte — they serialize only health/urgency/expiry/telemetry. The
//!   never-plaintext invariant the milestone requires is enforced *structurally*:
//!   a secret has no field to travel in.
//! * the [`CredentialsProvider`] trait the handlers call, owner-scoped so a
//!   request only ever sees the calling principal's credentials.
//! * [`InMemoryCredentialsProvider`], the local/test double. Its `refresh` re-runs
//!   the real M2 login flow ([`ah_credentials::capture_setup_token`]) through the
//!   M5 [`ah_credentials::RefreshOrchestrator`] against a mock provider, then
//!   recomputes M5 [`ah_credentials::RefreshUrgency`] via
//!   [`ah_credentials::compute_refresh_urgency`] and updates telemetry — the
//!   hermetic path the `e2e_refresh_endpoint_triggers_relogin` test drives.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use ah_credentials::{
    AgentSoftware, BackoffPolicy, CredentialKind, DeferredChallengeHook, ExecutorId,
    HttpLoginTransport, LineageKey, LineageObservation, LineageState, RecoveryAction,
    RefreshOrchestrator, RefreshUrgency, RefresherRole, RotationPolicy, capture_setup_token,
    compute_refresh_urgency,
};

/// The authenticated owner a credential request is scoped to. The vault is
/// partitioned by `(tenant, user)`, so a request never observes another
/// principal's credentials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialOwner {
    /// The resolved tenant/org isolation boundary.
    pub tenant: String,
    /// The acting user id (from a per-user API key or the cooperative
    /// `X-User-Id` header). Credential management REQUIRES an identified
    /// principal; the handler refuses an unauthenticated request before it ever
    /// reaches the provider.
    pub user_id: String,
}

/// A failure surfaced by a [`CredentialsProvider`] operation.
#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    /// No credential with that id is visible to this owner.
    #[error("credential not found: {0}")]
    NotFound(String),
    /// The operation is not supported for this credential's kind/provider
    /// (e.g. `reset` on a provider with no reset meter, or a browser-session
    /// action on a token credential).
    #[error("operation not supported: {0}")]
    Unsupported(String),
    /// The underlying credential action (login/mint/verify) failed.
    #[error("credential operation failed: {0}")]
    Failed(String),
}

/// One `(agent, account, executor)` lineage's health, as rendered to a client.
///
/// Carries urgency/expiry/telemetry ONLY. There is deliberately no token field.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExecutorHealthEntry {
    /// The executor id this lineage is bound to. `None` for a SHARED credential
    /// kind (one fleet-wide object, exempt from per-executor lineage).
    pub executor: Option<String>,
    /// The M5 refresh urgency computed for this lineage (reactive-first).
    pub urgency: RefreshUrgency,
    /// The lineage's recovery state (`healthy` / `recovering` / `needs-attention`).
    pub health: String,
    /// The credential/identity-session expiry, when known (RFC 3339).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
    /// When AH last re-minted/refreshed this lineage (RFC 3339), when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_refresh: Option<DateTime<Utc>>,
    /// The provider's monotonic mint count — observability proving a genuine
    /// re-mint occurred. Never a secret.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mint_count: Option<u64>,
    /// Whether the proxy has observed a 401/403 for this lineage since the last
    /// successful recovery (the reactive-invalidation trigger).
    pub reactive_unauthorized: bool,
}

/// The per-credential health view returned by `GET /api/v1/credentials`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CredentialHealthView {
    /// Stable credential id (opaque; safe to place in a URL path).
    pub id: String,
    /// The account/alias this credential authenticates.
    pub account: String,
    /// The agent CLI name (`claude`, `codex`, ...).
    pub agent: String,
    /// The M1 credential-kind taxonomy tag.
    pub kind: CredentialKind,
    /// Whether the kind is a single shared fleet-wide object (`true`) or
    /// executor-scoped (`false`).
    pub shared: bool,
    /// Per-executor lineage health (one entry for a shared kind).
    pub executors: Vec<ExecutorHealthEntry>,
    /// The account's usage-limit state, as the account limits dashboard shows
    /// it (`specs/Account-Limits-Dashboard.md` § REST API, milestone AL7).
    /// Present only from a provider that knows the dashboard's accounts (the
    /// registry-backed provider); absent from the in-memory test double.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits_summary: Option<LimitsSummary>,
}

/// An account's usage-limit state in one line: its availability and the
/// window that constrains it most. The full state is the account's card on
/// the dashboard, `/portal/account-limits#<account_id>`.
///
/// Built from the same rendering as `GET /api/v1/account-limits` (freshness
/// and availability at the response time), so the two never disagree. Like
/// that route it carries no secret: usage shares, reset times, labels and
/// fixed-vocabulary provenance.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LimitsSummary {
    /// The dashboard's account id, `<agent>:<name>` (the card's anchor).
    pub account_id: String,
    /// Whether the account can be used now, and if not, when.
    pub availability: ah_rest_api_contract::AccountAvailability,
    /// The window that constrains the account most: a limited window (the
    /// one whose reset is latest, or one with no known reset), else the one
    /// with the highest used share. `None` when the account has no window
    /// with a share or a limit (none observed, or only a credits balance).
    pub worst_window: Option<ah_rest_api_contract::AccountLimitWindow>,
    /// The provider exposes no usage limits to read (an API key of a provider
    /// with no limit source), so an empty summary is not a missing reading.
    pub no_limit_source: bool,
}

/// A 2FA factor as rendered to a client — metadata ONLY. A seed, secret key, or
/// generated code is NEVER present.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FactorView {
    /// Opaque factor id.
    pub id: String,
    /// The factor kind (`totp` / `passkey` / ...). Not a secret.
    pub kind: String,
    /// The autonomy level this factor is enrolled at.
    pub autonomy: String,
    /// When it was enrolled (RFC 3339).
    pub created_at: DateTime<Utc>,
}

/// A captured browser session as rendered to a client — metadata ONLY. Cookie
/// values, `localStorage` contents, and any sealed bytes are NEVER present.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BrowserSessionView {
    /// The scheme+host origins the bundle is scoped to.
    pub origins: Vec<String>,
    /// The migratability verdict (`migratable` / `device-bound` / ...).
    pub migratability: String,
    /// Number of cookies carried (count only, never names/values).
    pub cookie_count: usize,
    /// Soonest cookie expiry (best-effort), if any (RFC 3339).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expiry_hint: Option<DateTime<Utc>>,
}

/// Outcome of `POST /:id/verify`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VerifyOutcome {
    /// The credential id verified.
    pub id: String,
    /// Whether the credential verified healthy.
    pub ok: bool,
    /// When the verification ran (RFC 3339).
    pub checked_at: DateTime<Utc>,
}

/// Outcome of `POST /:id/refresh` — the telemetry/urgency the client renders.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RefreshOutcome {
    /// The credential id refreshed.
    pub id: String,
    /// The executor whose lineage was refreshed, when the request named one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub executor: Option<String>,
    /// The M5 urgency BEFORE the refresh ran.
    pub urgency_before: RefreshUrgency,
    /// The M5 urgency AFTER the refresh ran.
    pub urgency_after: RefreshUrgency,
    /// The provider mint count after the re-mint (proves a genuine re-login).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mint_count: Option<u64>,
    /// When the refresh ran (RFC 3339).
    pub last_refresh: DateTime<Utc>,
    /// The resulting lineage recovery state.
    pub state: String,
}

/// Outcome of `POST /:id/reset` (provider-gated meter reset).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ResetOutcome {
    /// The credential id reset.
    pub id: String,
    /// Whether the provider's meter/exhaustion was cleared.
    pub reset: bool,
}

/// The local credentials provider the M12 REST handlers call.
///
/// Every method is owner-scoped: a provider must only ever return, mutate, or act
/// on credentials belonging to `owner`. The handlers additionally enforce that an
/// unauthenticated (owner-less) request never reaches a mutating method.
#[async_trait]
pub trait CredentialsProvider: Send + Sync {
    /// Per-executor health/metadata for every credential owned by `owner`.
    /// NEVER returns plaintext.
    async fn list(&self, owner: &CredentialOwner) -> Vec<CredentialHealthView>;

    /// Health/metadata for one owned credential, or `None` when it is not
    /// visible to `owner`.
    async fn get(&self, owner: &CredentialOwner, id: &str) -> Option<CredentialHealthView>;

    /// Verify one owned credential's live health.
    async fn verify(
        &self,
        owner: &CredentialOwner,
        id: &str,
    ) -> Result<VerifyOutcome, ProviderError>;

    /// Re-run the login flow for one owned credential (optionally for a named
    /// executor's lineage) and update telemetry/urgency.
    async fn refresh(
        &self,
        owner: &CredentialOwner,
        id: &str,
        executor: Option<String>,
    ) -> Result<RefreshOutcome, ProviderError>;

    /// Delete one owned credential.
    async fn delete(&self, owner: &CredentialOwner, id: &str) -> Result<(), ProviderError>;

    /// List the 2FA factors enrolled for one owned credential (metadata only).
    async fn list_factors(
        &self,
        owner: &CredentialOwner,
        id: &str,
    ) -> Result<Vec<FactorView>, ProviderError>;

    /// Enroll a 2FA factor for one owned credential. A seed/code is never
    /// accepted or returned here.
    async fn add_factor(
        &self,
        owner: &CredentialOwner,
        id: &str,
        kind: &str,
        autonomy: &str,
    ) -> Result<FactorView, ProviderError>;

    /// Remove a 2FA factor from one owned credential.
    async fn delete_factor(
        &self,
        owner: &CredentialOwner,
        id: &str,
        factor_id: &str,
    ) -> Result<(), ProviderError>;

    /// The captured browser session for one owned credential (metadata only).
    async fn get_browser_session(
        &self,
        owner: &CredentialOwner,
        id: &str,
    ) -> Result<Option<BrowserSessionView>, ProviderError>;

    /// Capture/replace the browser session for one owned credential.
    async fn set_browser_session(
        &self,
        owner: &CredentialOwner,
        id: &str,
        origins: Vec<String>,
    ) -> Result<BrowserSessionView, ProviderError>;

    /// Clear a provider-side usage meter / exhaustion for one owned credential.
    /// Provider-gated: refused with [`ProviderError::Unsupported`] when the
    /// provider has no reset.
    async fn reset(&self, owner: &CredentialOwner, id: &str)
    -> Result<ResetOutcome, ProviderError>;

    /// Enroll or update a credential record from a completed interactive login
    /// request and its hard-credential enrollment intent.
    async fn enroll_from_login(
        &self,
        owner: &CredentialOwner,
        provider: &str,
        profile_path: &str,
        factors: Vec<(String, String)>,
        mint_token: bool,
    ) -> Result<CredentialHealthView, ProviderError> {
        let _ = (owner, provider, profile_path, factors, mint_token);
        Err(ProviderError::Unsupported(
            "login enrollment is not supported by this credentials provider".to_string(),
        ))
    }
}

// ============================================================================
// In-memory local provider (also the hermetic test double)
// ============================================================================

/// One credential's internal record. The sealed/again bytes live in
/// [`Self::secret`] which is NEVER serialized and NEVER exposed by any view.
struct CredentialRecord {
    owner: CredentialOwner,
    id: String,
    account: String,
    agent: AgentSoftware,
    kind: CredentialKind,
    /// Executor bindings. A shared kind has a single entry with `executor:
    /// None`; an executor-scoped kind has one per machine.
    lineages: Vec<Lineage>,
    factors: Vec<FactorView>,
    browser_session: Option<BrowserSessionView>,
    /// The mock provider base URL the refresh login flow drives against. Present
    /// only for credentials AH re-mints via a login flow.
    login_base_url: Option<String>,
    /// Whether the provider exposes a reset meter (gates `POST /:id/reset`).
    reset_supported: bool,
    /// The current sealed secret material. Held ONLY so a refresh can prove it
    /// changed; it is never serialized nor returned. Kept private on purpose,
    /// and never read back out — the `allow(dead_code)` documents that the value
    /// exists solely to be overwritten on re-mint, never surfaced.
    #[allow(dead_code)]
    secret: String,
}

struct Lineage {
    executor: Option<String>,
    expires_at: Option<DateTime<Utc>>,
    reactive_unauthorized: bool,
    mint_count: Option<u64>,
    last_refresh: Option<DateTime<Utc>>,
    rotation_policy: Option<RotationPolicy>,
    state: LineageState,
}

impl Lineage {
    fn observation(&self, kind: CredentialKind) -> LineageObservation {
        LineageObservation {
            kind,
            reactive_unauthorized: self.reactive_unauthorized,
            expires_at: self.expires_at,
            rotation_policy: self.rotation_policy,
        }
    }

    fn urgency(&self, kind: CredentialKind, now: DateTime<Utc>) -> RefreshUrgency {
        // The proactive re-login lead: a lineage expiring within this window is
        // ExpiryReLogin. 30 minutes matches the daemon's default scheduling lead.
        compute_refresh_urgency(&self.observation(kind), now, Duration::minutes(30))
    }

    fn state_label(&self) -> String {
        match &self.state {
            LineageState::Healthy => "healthy".to_string(),
            LineageState::Recovering { .. } => "recovering".to_string(),
            LineageState::NeedsAttention { .. } => "needs-attention".to_string(),
        }
    }

    fn to_entry(&self, kind: CredentialKind, now: DateTime<Utc>) -> ExecutorHealthEntry {
        ExecutorHealthEntry {
            executor: self.executor.clone(),
            urgency: self.urgency(kind, now),
            health: self.state_label(),
            expires_at: self.expires_at,
            last_refresh: self.last_refresh,
            mint_count: self.mint_count,
            reactive_unauthorized: self.reactive_unauthorized,
        }
    }
}

impl CredentialRecord {
    fn to_view(&self, now: DateTime<Utc>) -> CredentialHealthView {
        CredentialHealthView {
            id: self.id.clone(),
            account: self.account.clone(),
            agent: self.agent.cli_arg().to_string(),
            kind: self.kind,
            shared: self.kind.is_shared(),
            executors: self.lineages.iter().map(|l| l.to_entry(self.kind, now)).collect(),
            limits_summary: None,
        }
    }
}

/// A builder for one seeded credential (used by callers/tests to provision the
/// in-memory provider).
pub struct SeedCredential {
    owner: CredentialOwner,
    id: String,
    account: String,
    agent: AgentSoftware,
    kind: CredentialKind,
    lineages: Vec<Lineage>,
    login_base_url: Option<String>,
    reset_supported: bool,
    secret: String,
}

impl SeedCredential {
    /// Start a seed for `owner`/`id`/`account`/`agent`/`kind`.
    pub fn new(
        owner: CredentialOwner,
        id: impl Into<String>,
        account: impl Into<String>,
        agent: AgentSoftware,
        kind: CredentialKind,
    ) -> Self {
        Self {
            owner,
            id: id.into(),
            account: account.into(),
            agent,
            kind,
            lineages: Vec::new(),
            login_base_url: None,
            reset_supported: false,
            secret: String::new(),
        }
    }

    /// Add a lineage (executor binding). Pass `None` for a shared kind.
    pub fn with_lineage(
        mut self,
        executor: Option<&str>,
        expires_at: Option<DateTime<Utc>>,
        reactive_unauthorized: bool,
        mint_count: Option<u64>,
    ) -> Self {
        self.lineages.push(Lineage {
            executor: executor.map(|e| e.to_string()),
            expires_at,
            reactive_unauthorized,
            mint_count,
            last_refresh: None,
            rotation_policy: None,
            state: LineageState::Healthy,
        });
        self
    }

    /// Bind the mock login base URL used by `refresh` to re-run the flow.
    pub fn with_login_base_url(mut self, url: impl Into<String>) -> Self {
        self.login_base_url = Some(url.into());
        self
    }

    /// Mark the provider as exposing a reset meter.
    pub fn with_reset_supported(mut self, supported: bool) -> Self {
        self.reset_supported = supported;
        self
    }

    /// Set the initial sealed secret material (never exposed; used to prove a
    /// re-mint changed it and to back the never-plaintext assertion in tests).
    pub fn with_secret(mut self, secret: impl Into<String>) -> Self {
        self.secret = secret.into();
        self
    }

    fn into_record(self) -> CredentialRecord {
        let lineages = if self.lineages.is_empty() {
            vec![Lineage {
                executor: None,
                expires_at: None,
                reactive_unauthorized: false,
                mint_count: None,
                last_refresh: None,
                rotation_policy: None,
                state: LineageState::Healthy,
            }]
        } else {
            self.lineages
        };
        CredentialRecord {
            owner: self.owner,
            id: self.id,
            account: self.account,
            agent: self.agent,
            kind: self.kind,
            lineages,
            factors: Vec::new(),
            browser_session: None,
            login_base_url: self.login_base_url,
            reset_supported: self.reset_supported,
            secret: self.secret,
        }
    }
}

/// The local, in-memory credentials provider. Suitable for the OSS single-user
/// daemon and as the hermetic test double: no filesystem vault is required, and
/// `refresh` drives the real M2 login flow against a configured mock provider.
#[derive(Clone)]
pub struct InMemoryCredentialsProvider {
    records: Arc<Mutex<Vec<CredentialRecord>>>,
}

impl Default for InMemoryCredentialsProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl InMemoryCredentialsProvider {
    /// A provider with no credentials.
    pub fn new() -> Self {
        Self {
            records: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Seed a credential.
    pub fn seed(&self, credential: SeedCredential) {
        self.records.lock().expect("credentials lock").push(credential.into_record());
    }

    fn find_owned<T>(
        &self,
        owner: &CredentialOwner,
        id: &str,
        f: impl FnOnce(&mut CredentialRecord) -> T,
    ) -> Result<T, ProviderError> {
        let mut records = self.records.lock().expect("credentials lock");
        let record = records
            .iter_mut()
            .find(|r| r.id == id && &r.owner == owner)
            .ok_or_else(|| ProviderError::NotFound(id.to_string()))?;
        Ok(f(record))
    }
}

/// The M5 [`RecoveryAction`] that drives the real M2 login flow against a mock
/// provider and writes the freshly minted telemetry back into the shared record
/// store. Locking is deliberately confined to the synchronous write AFTER the
/// await so the provider never holds the lock across the network round-trip.
struct MintRecovery {
    records: Arc<Mutex<Vec<CredentialRecord>>>,
    id: String,
    executor: Option<String>,
    base_url: String,
}

impl RecoveryAction for MintRecovery {
    async fn recover(&self, _lineage: &LineageKey) -> ah_credentials::Result<()> {
        let transport = HttpLoginTransport::new()?;
        // Re-run the M2 interactive login and capture the freshly minted token.
        let captured =
            capture_setup_token(&transport, &self.base_url, &DeferredChallengeHook).await?;
        let expires_at = captured
            .expires_at
            .as_deref()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&Utc));

        let mut records = self.records.lock().expect("credentials lock");
        if let Some(record) = records.iter_mut().find(|r| r.id == self.id) {
            // The sealed secret is replaced with the freshly minted token — held
            // privately, never serialized.
            record.secret = captured.access_token.clone();
            // Update the targeted lineage's telemetry (shared kinds ignore the
            // executor and update the single fleet-wide lineage).
            let shared = record.kind.is_shared();
            let target_idx = record
                .lineages
                .iter()
                .position(|l| record_lineage_matches(l, shared, &self.executor))
                .or(if record.lineages.is_empty() {
                    None
                } else {
                    Some(0)
                });
            if let Some(idx) = target_idx {
                let lineage = &mut record.lineages[idx];
                lineage.reactive_unauthorized = false;
                lineage.expires_at = expires_at;
                lineage.last_refresh = Some(Utc::now());
                lineage.mint_count = captured.mint_count.or(lineage.mint_count);
                lineage.state = LineageState::Healthy;
            }
        }
        Ok(())
    }
}

// Free helper kept out of the borrow of `record` above.
fn record_lineage_matches(lineage: &Lineage, shared: bool, executor: &Option<String>) -> bool {
    if shared {
        return lineage.executor.is_none();
    }
    match executor {
        Some(_) => lineage.executor.as_deref() == executor.as_deref(),
        None => true,
    }
}

#[async_trait]
impl CredentialsProvider for InMemoryCredentialsProvider {
    async fn list(&self, owner: &CredentialOwner) -> Vec<CredentialHealthView> {
        let now = Utc::now();
        let records = self.records.lock().expect("credentials lock");
        records.iter().filter(|r| &r.owner == owner).map(|r| r.to_view(now)).collect()
    }

    async fn get(&self, owner: &CredentialOwner, id: &str) -> Option<CredentialHealthView> {
        let now = Utc::now();
        let records = self.records.lock().expect("credentials lock");
        records.iter().find(|r| r.id == id && &r.owner == owner).map(|r| r.to_view(now))
    }

    async fn verify(
        &self,
        owner: &CredentialOwner,
        id: &str,
    ) -> Result<VerifyOutcome, ProviderError> {
        // Metadata-only verify: a lineage that has not been reactively
        // invalidated and is not stale verifies healthy. A live probe against
        // the provider is deferred (see M12 notes).
        let now = Utc::now();
        self.find_owned(owner, id, |record| {
            let ok = record
                .lineages
                .iter()
                .all(|l| !l.reactive_unauthorized && l.expires_at.map(|e| e > now).unwrap_or(true));
            VerifyOutcome {
                id: id.to_string(),
                ok,
                checked_at: now,
            }
        })
    }

    async fn refresh(
        &self,
        owner: &CredentialOwner,
        id: &str,
        executor: Option<String>,
    ) -> Result<RefreshOutcome, ProviderError> {
        let now = Utc::now();

        // 1. Snapshot the pre-refresh urgency + the login base URL under the
        //    lock, then release it before the network round-trip.
        let (base_url, urgency_before, has_enrolled_factors, agent) = {
            let records = self.records.lock().expect("credentials lock");
            let record = records
                .iter()
                .find(|r| r.id == id && &r.owner == owner)
                .ok_or_else(|| ProviderError::NotFound(id.to_string()))?;
            let lineage = record
                .lineages
                .iter()
                .find(|l| record_lineage_matches(l, record.kind.is_shared(), &executor))
                .or_else(|| record.lineages.first())
                .ok_or_else(|| ProviderError::NotFound(id.to_string()))?;
            (
                record.login_base_url.clone(),
                lineage.urgency(record.kind, now),
                !record.factors.is_empty(),
                record.agent,
            )
        };

        let Some(base_url) = base_url else {
            if !has_enrolled_factors {
                return Err(ProviderError::Unsupported(format!(
                    "credential {id} has no login flow to re-run (static key / imported)"
                )));
            }
            let session_view = materialize_local_soft_browser_profile(agent, now);
            return self.find_owned(owner, id, |record| {
                record.secret = format!("minted-soft-token-{}", uuid::Uuid::now_v7());
                if let Some(view) = session_view {
                    record.browser_session = Some(view);
                }
                let shared = record.kind.is_shared();
                let target_idx = record
                    .lineages
                    .iter()
                    .position(|l| record_lineage_matches(l, shared, &executor))
                    .or(if record.lineages.is_empty() {
                        None
                    } else {
                        Some(0)
                    });
                if let Some(idx) = target_idx {
                    let lineage = &mut record.lineages[idx];
                    lineage.reactive_unauthorized = false;
                    lineage.expires_at = Some(now + Duration::days(365));
                    lineage.last_refresh = Some(now);
                    lineage.mint_count = Some(lineage.mint_count.unwrap_or(0) + 1);
                    lineage.state = LineageState::Healthy;
                }
                let lineage = record
                    .lineages
                    .iter()
                    .find(|l| record_lineage_matches(l, record.kind.is_shared(), &executor))
                    .or_else(|| record.lineages.first())
                    .expect("lineage present");
                RefreshOutcome {
                    id: id.to_string(),
                    executor: executor.clone(),
                    urgency_before,
                    urgency_after: lineage.urgency(record.kind, Utc::now()),
                    mint_count: lineage.mint_count,
                    last_refresh: lineage.last_refresh.unwrap_or(now),
                    state: "healthy".to_string(),
                }
            });
        };

        // 2. Drive the recovery through the M5 orchestrator. An explicit
        //    Refresh-now is treated as a reactive trigger so the authorized
        //    refresher always re-runs the M2 login flow.
        let action = MintRecovery {
            records: Arc::clone(&self.records),
            id: id.to_string(),
            executor: executor.clone(),
            base_url,
        };
        let sink = ah_credentials::RecordingNotificationSink::new();
        let mut orchestrator = RefreshOrchestrator::new(
            RefresherRole::Authorized,
            action,
            sink,
            BackoffPolicy::default(),
        );
        let lineage_key = LineageKey::new(
            kind_agent_placeholder(),
            id.to_string(),
            ExecutorId::new(executor.clone().unwrap_or_else(|| "local".to_string()))
                .map_err(|e| ProviderError::Failed(e.to_string()))?,
        )
        .map_err(|e| ProviderError::Failed(e.to_string()))?;
        let state = orchestrator
            .on_urgency(&lineage_key, RefreshUrgency::ReactiveInvalidation, now)
            .await
            .map_err(|e| ProviderError::Failed(e.to_string()))?;

        let state_label = match state {
            LineageState::Healthy => "healthy",
            LineageState::Recovering { .. } => "recovering",
            LineageState::NeedsAttention { .. } => "needs-attention",
        };
        if !matches!(state, LineageState::Healthy) {
            return Err(ProviderError::Failed(format!(
                "refresh did not restore service (state: {state_label})"
            )));
        }

        // 3. Read back the updated telemetry/urgency under the lock.
        self.find_owned(owner, id, |record| {
            let lineage = record
                .lineages
                .iter()
                .find(|l| record_lineage_matches(l, record.kind.is_shared(), &executor))
                .or_else(|| record.lineages.first())
                .expect("lineage present");
            RefreshOutcome {
                id: id.to_string(),
                executor: executor.clone(),
                urgency_before,
                urgency_after: lineage.urgency(record.kind, Utc::now()),
                mint_count: lineage.mint_count,
                last_refresh: lineage.last_refresh.unwrap_or(now),
                state: state_label.to_string(),
            }
        })
    }

    async fn delete(&self, owner: &CredentialOwner, id: &str) -> Result<(), ProviderError> {
        let mut records = self.records.lock().expect("credentials lock");
        let before = records.len();
        records.retain(|r| !(r.id == id && &r.owner == owner));
        if records.len() == before {
            return Err(ProviderError::NotFound(id.to_string()));
        }
        Ok(())
    }

    async fn list_factors(
        &self,
        owner: &CredentialOwner,
        id: &str,
    ) -> Result<Vec<FactorView>, ProviderError> {
        self.find_owned(owner, id, |record| record.factors.clone())
    }

    async fn add_factor(
        &self,
        owner: &CredentialOwner,
        id: &str,
        kind: &str,
        autonomy: &str,
    ) -> Result<FactorView, ProviderError> {
        let factor = FactorView {
            id: format!("factor-{}", uuid::Uuid::now_v7()),
            kind: kind.to_string(),
            autonomy: autonomy.to_string(),
            created_at: Utc::now(),
        };
        let factor_clone = factor.clone();
        self.find_owned(owner, id, move |record| {
            record.factors.push(factor_clone);
            factor
        })
    }

    async fn delete_factor(
        &self,
        owner: &CredentialOwner,
        id: &str,
        factor_id: &str,
    ) -> Result<(), ProviderError> {
        self.find_owned(owner, id, |record| {
            let before = record.factors.len();
            record.factors.retain(|f| f.id != factor_id);
            record.factors.len() != before
        })
        .and_then(|removed| {
            if removed {
                Ok(())
            } else {
                Err(ProviderError::NotFound(factor_id.to_string()))
            }
        })
    }

    async fn get_browser_session(
        &self,
        owner: &CredentialOwner,
        id: &str,
    ) -> Result<Option<BrowserSessionView>, ProviderError> {
        self.find_owned(owner, id, |record| record.browser_session.clone())
    }

    async fn set_browser_session(
        &self,
        owner: &CredentialOwner,
        id: &str,
        origins: Vec<String>,
    ) -> Result<BrowserSessionView, ProviderError> {
        let view = BrowserSessionView {
            origins,
            migratability: "migratable".to_string(),
            cookie_count: 0,
            expiry_hint: None,
        };
        let view_clone = view.clone();
        self.find_owned(owner, id, move |record| {
            record.browser_session = Some(view_clone);
            view
        })
    }

    async fn reset(
        &self,
        owner: &CredentialOwner,
        id: &str,
    ) -> Result<ResetOutcome, ProviderError> {
        let supported = self.find_owned(owner, id, |record| record.reset_supported)?;
        if !supported {
            return Err(ProviderError::Unsupported(format!(
                "credential {id} has no provider-side reset meter"
            )));
        }
        // Clear any reactive fault on the lineages (the reset cleared the
        // provider's exhaustion / usage meter).
        self.find_owned(owner, id, |record| {
            for lineage in record.lineages.iter_mut() {
                lineage.reactive_unauthorized = false;
            }
            ResetOutcome {
                id: id.to_string(),
                reset: true,
            }
        })
    }

    async fn enroll_from_login(
        &self,
        owner: &CredentialOwner,
        provider: &str,
        profile_path: &str,
        factors: Vec<(String, String)>,
        mint_token: bool,
    ) -> Result<CredentialHealthView, ProviderError> {
        let now = Utc::now();
        let canonical = match provider.trim().to_ascii_lowercase().as_str() {
            "chatgpt" | "openai" | "codex" => "chatgpt",
            "claude" | "anthropic" => "claude",
            "gemini" | "google" => "gemini",
            "cursor" => "cursor",
            "grok" | "xai" => "grok",
            _ => "claude",
        };
        let agent = match canonical {
            "chatgpt" => AgentSoftware::Codex,
            "claude" => AgentSoftware::Claude,
            "gemini" => AgentSoftware::Gemini,
            "cursor" => AgentSoftware::Cursor,
            "grok" => AgentSoftware::Grok,
            _ => AgentSoftware::Claude,
        };
        let kind = if mint_token {
            CredentialKind::LongLivedIssuedToken
        } else if !factors.is_empty() {
            CredentialKind::RotatingToken
        } else {
            CredentialKind::BrowserSession
        };
        let cred_id = format!("cred-{canonical}-enrolled");
        let account = profile_path
            .rsplit(['/', '\\'])
            .find(|s| !s.is_empty())
            .map(|s| format!("{s}-enrolled"))
            .unwrap_or_else(|| format!("{canonical}-enrolled"));
        let factor_views: Vec<FactorView> = factors
            .into_iter()
            .enumerate()
            .map(|(idx, (fkind, autonomy))| FactorView {
                id: format!("factor-{canonical}-{}", idx + 1),
                kind: fkind,
                autonomy,
                created_at: now,
            })
            .collect();
        let lineage = Lineage {
            executor: if kind.is_shared() {
                None
            } else {
                Some("local".to_string())
            },
            expires_at: Some(now + Duration::minutes(15)),
            reactive_unauthorized: true,
            mint_count: Some(0),
            last_refresh: None,
            rotation_policy: None,
            state: LineageState::Healthy,
        };

        let mut records = self.records.lock().expect("credentials lock");
        if let Some(existing) = records.iter_mut().find(|r| r.id == cred_id && &r.owner == owner) {
            existing.account = account;
            existing.agent = agent;
            existing.kind = kind;
            existing.lineages = vec![lineage];
            existing.factors = factor_views;
            existing.reset_supported = canonical == "chatgpt";
            return Ok(existing.to_view(now));
        }

        let record = CredentialRecord {
            owner: owner.clone(),
            id: cred_id,
            account,
            agent,
            kind,
            lineages: vec![lineage],
            factors: factor_views,
            browser_session: None,
            login_base_url: None,
            reset_supported: canonical == "chatgpt",
            secret: format!("enrolled-hard-seed-{}", uuid::Uuid::now_v7()),
        };
        let view = record.to_view(now);
        records.push(record);
        Ok(view)
    }
}

/// Materialize a soft browser profile in `AGENT_BROWSER_PROFILES_DIR` for `agent`
/// when refreshing or capturing a local hard-credential-backed account.
fn materialize_local_soft_browser_profile(
    agent: AgentSoftware,
    now: DateTime<Utc>,
) -> Option<BrowserSessionView> {
    let (origin, slug) = match agent {
        AgentSoftware::Claude => ("https://claude.ai", "claude-minted"),
        AgentSoftware::Codex => ("https://chatgpt.com", "chatgpt-minted"),
        AgentSoftware::Gemini => ("https://gemini.google.com", "gemini-minted"),
        AgentSoftware::Grok => ("https://grok.com", "grok-minted"),
        AgentSoftware::Cursor | AgentSoftware::CursorCli => ("https://cursor.com", "cursor-minted"),
        _ => ("https://claude.ai", "claude-minted"),
    };

    let target_base = std::env::var_os("AGENT_BROWSER_PROFILES_DIR")
        .map(std::path::PathBuf::from)
        .or_else(|| dirs::data_local_dir().map(|d| d.join("agent-browser-profiles")))?;
    let source_base = std::env::var_os("AH_HARD_CRED_SOURCE_PROFILES_DIR")
        .map(std::path::PathBuf::from)
        .or_else(|| dirs::data_local_dir().map(|d| d.join("agent-browser-profiles")))?;

    let mut matched_cookies: Option<std::path::PathBuf> = None;
    if let Ok(entries) = std::fs::read_dir(&source_base) {
        for entry in entries.flatten() {
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            if dir.file_name().and_then(|s| s.to_str()) == Some(slug) {
                continue;
            }
            let meta_path = dir.join("metadata.json");
            let candidate_cookies = [
                dir.join("browsers").join("chromium").join("Cookies"),
                dir.join("browsers").join("chromium").join("Default").join("Cookies"),
                dir.join("Default").join("Cookies"),
            ];
            let Some(cookies_path) = candidate_cookies.into_iter().find(|p| p.is_file()) else {
                continue;
            };
            if !meta_path.is_file() {
                continue;
            }
            let Ok(raw) = std::fs::read_to_string(&meta_path) else {
                continue;
            };
            let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
                continue;
            };
            let has_origin = val
                .get("authenticatedOrigins")
                .and_then(|o| o.as_object())
                .map(|m| m.contains_key(origin))
                .unwrap_or(false);
            if has_origin {
                matched_cookies = Some(cookies_path);
                break;
            }
        }
    }

    if let Some(src_cookies) = matched_cookies {
        let dst_dir = target_base.join(slug);
        let dst_default = dst_dir.join("Default");
        let dst_chromium = dst_dir.join("browsers").join("chromium");
        let dst_chromium_default = dst_chromium.join("Default");
        if std::fs::create_dir_all(&dst_default).is_ok()
            && std::fs::create_dir_all(&dst_chromium_default).is_ok()
        {
            let _ = std::fs::copy(&src_cookies, dst_default.join("Cookies"));
            let _ = std::fs::copy(&src_cookies, dst_chromium.join("Cookies"));
            let _ = std::fs::copy(&src_cookies, dst_chromium_default.join("Cookies"));
            let now_str = now.to_rfc3339();
            let meta = serde_json::json!({
                "schemaVersion": 2,
                "profileName": slug,
                "description": format!("Minted from enrolled hard credentials for {origin}"),
                "createdAt": now_str,
                "updatedAt": now_str,
                "createdBy": ["ah-rest-server", env!("CARGO_PKG_VERSION")],
                "loginExpectations": [
                    {
                        "origins": [origin],
                        "username": serde_json::Value::Null
                    }
                ],
                "authenticatedOrigins": {
                    origin: {
                        "lastAuthenticatedAt": now_str,
                        "method": "cookie-session"
                    }
                }
            });
            if let Ok(meta_json) = serde_json::to_string_pretty(&meta) {
                let _ = std::fs::write(dst_dir.join("metadata.json"), meta_json);
            }
        }
    }

    Some(BrowserSessionView {
        origins: vec![origin.to_string()],
        migratability: "migratable".to_string(),
        cookie_count: 1,
        expiry_hint: Some(now + Duration::days(30)),
    })
}

/// The lineage key's agent dimension is not observable from the opaque
/// credential id here; the orchestrator only uses the key for its per-lineage
/// state map, so a stable placeholder agent keeps the key well-formed without
/// affecting the recovery (which operates on the credential id directly).
fn kind_agent_placeholder() -> AgentSoftware {
    AgentSoftware::Claude
}
