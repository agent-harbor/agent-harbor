// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-executor refresh orchestration, warm alternates, and the serving/lineage
//! hot-swap split (M5).
//!
//! This module is the scheduling/decision brain that sits on top of the M1
//! taxonomy ([`crate::kind`]/[`crate::storage`]), the M1 lineage key
//! ([`crate::lineage`]), and the M2 login driver ([`crate::login_driver`]). It
//! adds four things, all hermetically testable:
//!
//! 1. [`compute_refresh_urgency`] — the per-`(agent, account, executor)`
//!    [`RefreshUrgency`], **reactive 401/403 first**, then identity-session /
//!    refresh-token expiry, then static-key rotation policy
//!    (`specs/Credential-Automation.md §Refresh urgency`).
//! 2. [`RefreshOrchestrator`] — on urgency it re-runs the login flow through a
//!    caller-supplied [`RecoveryAction`] (in production, M2
//!    [`crate::login_driver::relogin_recover`]); it backs off on repeated
//!    failure and moves a persistently failing lineage to
//!    [`LineageState::NeedsAttention`] with a durable notification. An
//!    **observer** (non-authorized-refresher) never pushes a shared credential.
//! 3. [`AlternatePool`] — the warm-alternate scheduler: it tracks each hot-swap
//!    target's `expires_at`/urgency, tells the caller which alternates are due
//!    for a proactive verify/refresh/re-mint, and produces a **freshness
//!    ranking** so the proxy picks a known-good alternate first. A spare it
//!    cannot keep warm is flagged rather than injected blindly.
//! 4. [`hot_swap_to_alternate`] — the serving/lineage split. The swap changes
//!    only the *serving* credential, chosen by the per-agent
//!    [`CredentialSwitchingCapability`], and **never** the account's lineage
//!    credential in its managed home.
//!
//! The security crux (deliverable 4 / `test_hot_swap_never_writes_lineage_credential`)
//! is enforced structurally: [`hot_swap_to_alternate`] is only ever handed the
//! *serving* path ([`serving_token_path`]) and the proxy-injection channel, never
//! the lineage projection ([`lineage_credential_path`]); the two paths are
//! distinct by construction and a `debug_assert` pins that they never collide.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::kind::CredentialKind;
use crate::lineage::LineageKey;
use crate::types::AgentSoftware;

pub use ah_domain_types::{CredentialSwitchStrategy, CredentialSwitchingCapability};

// ============================================================================
// 1. Refresh urgency (reactive-first)
// ============================================================================

/// Why an AH-driven refresh action is (or is not) needed for one lineage.
///
/// The routine access-token refresh is the *agent's own job*; `RefreshUrgency`
/// means "this executor's lineage needs an AH-driven action the agent cannot
/// perform itself." Ordered from least to most urgent so the derived `Ord` and
/// [`RefreshUrgency::is_actionable`] read naturally.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RefreshUrgency {
    /// No AH action needed; the agent (or an unexpired credential) is fine.
    None,
    /// A static-key rotation policy says the shared key is due for rotation
    /// (optional, lowest-priority trigger).
    RotationDue,
    /// The identity session / refresh token is at or near expiry and a full
    /// re-login (possibly with 2FA) is required — the proactive-scheduling case.
    ExpiryReLogin,
    /// The proxy observed a 401/403 for this lineage (reuse-detection / hard
    /// invalidation). The dominant real trigger; highest priority.
    ReactiveInvalidation,
}

impl RefreshUrgency {
    /// Whether this urgency calls for an AH-driven recovery action.
    pub fn is_actionable(self) -> bool {
        !matches!(self, RefreshUrgency::None)
    }
}

/// The static-key rotation policy input for [`compute_refresh_urgency`].
///
/// Rotation of a shared static key is optional and the lowest-priority trigger;
/// a key older than `max_age` (relative to `issued_at`) is due.
#[derive(Debug, Clone, Copy)]
pub struct RotationPolicy {
    /// When the current static key was issued.
    pub issued_at: DateTime<Utc>,
    /// The maximum age before the key is considered due for rotation.
    pub max_age: Duration,
}

impl RotationPolicy {
    /// Whether the key is due for rotation at `now`.
    pub fn is_due(&self, now: DateTime<Utc>) -> bool {
        now - self.issued_at >= self.max_age
    }
}

/// A snapshot of one lineage the urgency computation reasons over.
#[derive(Debug, Clone)]
pub struct LineageObservation {
    /// The credential kind stored for this lineage (drives which triggers apply).
    pub kind: CredentialKind,
    /// `true` when the proxy has observed a 401/403 for this lineage since the
    /// last successful recovery. The dominant, reactive-first trigger.
    pub reactive_unauthorized: bool,
    /// The credential/identity-session expiry, when known.
    pub expires_at: Option<DateTime<Utc>>,
    /// Optional static-key rotation policy (only meaningful for a static key).
    pub rotation_policy: Option<RotationPolicy>,
}

impl LineageObservation {
    /// A healthy observation for `kind` with no reactive fault and no expiry.
    pub fn healthy(kind: CredentialKind) -> Self {
        Self {
            kind,
            reactive_unauthorized: false,
            expires_at: None,
            rotation_policy: None,
        }
    }
}

/// Compute the [`RefreshUrgency`] for one lineage, reactive-first.
///
/// Priority order matches `specs/Credential-Automation.md §Refresh urgency`:
///
/// 1. **Reactive invalidation** — any observed 401/403 wins outright, regardless
///    of expiry or rotation state. This is the reuse-detection event and the
///    dominant real trigger.
/// 2. **Identity-session / refresh-token expiry** — for a credential that AH
///    re-mints via a login flow ([`CredentialKind::RotatingToken`] /
///    [`CredentialKind::LongLivedIssuedToken`]), an expiry at or within
///    `lead_time` of `now` calls for a proactive re-login.
/// 3. **Static-key rotation policy** — an optional, lowest-priority trigger for
///    a [`CredentialKind::StaticKey`] older than its policy `max_age`.
pub fn compute_refresh_urgency(
    obs: &LineageObservation,
    now: DateTime<Utc>,
    lead_time: Duration,
) -> RefreshUrgency {
    // 1. Reactive invalidation is always highest priority.
    if obs.reactive_unauthorized {
        return RefreshUrgency::ReactiveInvalidation;
    }

    // 2. Expiry-driven re-login, for kinds AH re-mints via a login flow.
    let re_login_kind = matches!(
        obs.kind,
        CredentialKind::RotatingToken | CredentialKind::LongLivedIssuedToken
    );
    if re_login_kind {
        if let Some(expires_at) = obs.expires_at {
            if expires_at <= now + lead_time {
                return RefreshUrgency::ExpiryReLogin;
            }
        }
    }

    // 3. Static-key rotation policy (optional, lowest priority).
    if obs.kind == CredentialKind::StaticKey {
        if let Some(policy) = obs.rotation_policy {
            if policy.is_due(now) {
                return RefreshUrgency::RotationDue;
            }
        }
    }

    RefreshUrgency::None
}

// ============================================================================
// 2. Orchestration: recovery, backoff, NeedsAttention, notifications
// ============================================================================

/// Whether this AH instance is authorized to *refresh and re-seal* a shared
/// credential for a lineage, or merely observes it.
///
/// The authorized-refresher rule (spec's M7 hook) means only one instance
/// re-signs and re-seals a SHARED credential; every other instance is an
/// **observer** that may compute urgency and raise notifications but must NEVER
/// push a shared credential. [`RefreshOrchestrator::on_urgency`] enforces this:
/// an [`RefresherRole::Observer`] never invokes the [`RecoveryAction`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefresherRole {
    /// The authorized refresher: may run the recovery action and re-seal shared
    /// credentials.
    Authorized,
    /// A non-refresher: computes urgency and notifies, but never pushes a shared
    /// credential.
    Observer,
}

/// The action that recovers a lineage — in production, re-running the M2 login
/// flow ([`crate::login_driver::relogin_recover`]) locally or on the bound
/// executor and re-sealing the shared credential.
///
/// It is a trait so the orchestrator's scheduling/backoff logic is exercised
/// hermetically while the concrete recovery drives the real M0 mock through the
/// M2 driver.
pub trait RecoveryAction {
    /// Attempt to recover `lineage`. `Ok(())` restores service; `Err` counts as
    /// a recovery failure that the orchestrator backs off on.
    fn recover(&self, lineage: &LineageKey)
    -> impl std::future::Future<Output = Result<()>> + Send;
}

/// Exponential backoff schedule for repeated recovery failures.
#[derive(Debug, Clone, Copy)]
pub struct BackoffPolicy {
    /// Delay after the first failure.
    pub base: Duration,
    /// Multiplier applied per additional consecutive failure.
    pub factor: u32,
    /// Cap on the computed delay.
    pub max: Duration,
    /// After this many consecutive failed attempts, the lineage moves to
    /// [`LineageState::NeedsAttention`].
    pub max_attempts: u32,
}

impl Default for BackoffPolicy {
    fn default() -> Self {
        Self {
            base: Duration::seconds(1),
            factor: 2,
            max: Duration::minutes(15),
            max_attempts: 5,
        }
    }
}

impl BackoffPolicy {
    /// The backoff delay before the `attempt`-th retry (1-based). Saturates at
    /// [`Self::max`]. `attempt == 0` and `attempt == 1` both return [`Self::base`].
    pub fn delay_for_attempt(&self, attempt: u32) -> Duration {
        let steps = attempt.saturating_sub(1);
        let mut delay = self.base;
        for _ in 0..steps {
            delay = delay * self.factor as i32;
            if delay >= self.max {
                return self.max;
            }
        }
        if delay > self.max { self.max } else { delay }
    }
}

/// The orchestrator's view of one lineage's recovery state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LineageState {
    /// Service is fine; no recovery in flight.
    Healthy,
    /// A recovery has failed `attempts` times; the next retry waits `next_backoff`.
    Recovering {
        /// Consecutive failed recovery attempts so far.
        attempts: u32,
        /// The backoff delay before the next retry.
        next_backoff: Duration,
    },
    /// Recovery failed persistently; a human (or higher escalation) is needed.
    NeedsAttention {
        /// Secret-free reason string.
        reason: String,
    },
}

/// A durable, secret-free notification raised when a lineage needs attention.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notification {
    /// The agent CLI name for the affected lineage.
    pub agent: String,
    /// The affected account name.
    pub account: String,
    /// The affected executor id.
    pub executor: String,
    /// A secret-free description of what happened.
    pub message: String,
    /// When the notification was raised (RFC 3339).
    pub at: DateTime<Utc>,
}

impl Notification {
    fn for_lineage(lineage: &LineageKey, message: impl Into<String>, at: DateTime<Utc>) -> Self {
        Self {
            agent: lineage.agent.cli_arg().to_string(),
            account: lineage.account.clone(),
            executor: lineage.executor.as_str().to_string(),
            message: message.into(),
            at,
        }
    }
}

/// A sink the orchestrator hands durable notifications to.
pub trait NotificationSink {
    /// Persist/deliver one notification.
    fn notify(&self, notification: &Notification) -> Result<()>;
}

/// A [`NotificationSink`] that appends notifications as JSON lines to a file —
/// the durable channel a daemon uses.
#[derive(Debug, Clone)]
pub struct FileNotificationSink {
    path: PathBuf,
}

impl FileNotificationSink {
    /// A sink that appends to `path` (JSON Lines).
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// The notifications file path.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl NotificationSink for FileNotificationSink {
    fn notify(&self, notification: &Notification) -> Result<()> {
        use std::io::Write as _;
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut line = serde_json::to_string(notification)?;
        line.push('\n');
        let mut file = std::fs::OpenOptions::new().create(true).append(true).open(&self.path)?;
        file.write_all(line.as_bytes())?;
        Ok(())
    }
}

/// An in-memory [`NotificationSink`] for tests: records every notification.
#[derive(Debug, Clone, Default)]
pub struct RecordingNotificationSink {
    records: std::sync::Arc<std::sync::Mutex<Vec<Notification>>>,
}

impl RecordingNotificationSink {
    /// A fresh recording sink.
    pub fn new() -> Self {
        Self::default()
    }

    /// A snapshot of the notifications recorded so far.
    pub fn notifications(&self) -> Vec<Notification> {
        self.records.lock().expect("notification sink lock").clone()
    }
}

impl NotificationSink for RecordingNotificationSink {
    fn notify(&self, notification: &Notification) -> Result<()> {
        self.records.lock().expect("notification sink lock").push(notification.clone());
        Ok(())
    }
}

/// The per-executor refresh orchestrator.
///
/// It owns the recovery state for every lineage it manages and drives recovery
/// through a [`RecoveryAction`], backing off on repeated failure and escalating
/// to [`LineageState::NeedsAttention`] with a durable notification. An
/// [`RefresherRole::Observer`] never runs the recovery action, so it can never
/// push a shared credential.
pub struct RefreshOrchestrator<A: RecoveryAction, S: NotificationSink> {
    role: RefresherRole,
    action: A,
    sink: S,
    backoff: BackoffPolicy,
    states: HashMap<LineageKey, LineageState>,
}

impl<A: RecoveryAction, S: NotificationSink> RefreshOrchestrator<A, S> {
    /// Build an orchestrator with `role`, a `action`, a notification `sink`, and
    /// a backoff policy.
    pub fn new(role: RefresherRole, action: A, sink: S, backoff: BackoffPolicy) -> Self {
        Self {
            role,
            action,
            sink,
            backoff,
            states: HashMap::new(),
        }
    }

    /// The current recovery state for `lineage` (defaults to healthy).
    pub fn state(&self, lineage: &LineageKey) -> LineageState {
        self.states.get(lineage).cloned().unwrap_or(LineageState::Healthy)
    }

    /// Whether this orchestrator ran a recovery action at all — an observer never
    /// does. Exposed so callers/tests can assert the non-refresher invariant.
    pub fn is_authorized_refresher(&self) -> bool {
        self.role == RefresherRole::Authorized
    }

    /// Handle one lineage given its computed `urgency`.
    ///
    /// * Non-actionable urgency leaves a healthy lineage untouched and runs no
    ///   recovery (the "a healthy lineage is left untouched" property).
    /// * An [`RefresherRole::Observer`] never runs recovery — it can only raise
    ///   a notification — so it never pushes a shared credential.
    /// * On an actionable urgency, the authorized refresher runs exactly one
    ///   recovery attempt. Success returns to [`LineageState::Healthy`]. Failure
    ///   advances the backoff; once `max_attempts` consecutive failures accrue,
    ///   the lineage moves to [`LineageState::NeedsAttention`] and one durable
    ///   notification is raised.
    ///
    /// Returns the resulting [`LineageState`].
    pub async fn on_urgency(
        &mut self,
        lineage: &LineageKey,
        urgency: RefreshUrgency,
        now: DateTime<Utc>,
    ) -> Result<LineageState> {
        if !urgency.is_actionable() {
            // Nothing to do; do NOT touch the lineage.
            let state = self.state(lineage);
            return Ok(state);
        }

        // Once escalated, stay escalated until an external reset — never keep
        // hammering a dead lineage.
        if let LineageState::NeedsAttention { .. } = self.state(lineage) {
            return Ok(self.state(lineage));
        }

        if self.role == RefresherRole::Observer {
            // A non-refresher NEVER pushes a shared credential; it only raises a
            // durable notification so the authorized refresher / a human acts.
            let notification = Notification::for_lineage(
                lineage,
                format!(
                    "observer detected {:?} urgency but is not the authorized refresher; not \
                     pushing a shared credential",
                    urgency
                ),
                now,
            );
            self.sink.notify(&notification)?;
            return Ok(self.state(lineage));
        }

        // Authorized refresher: run exactly one recovery attempt.
        match self.action.recover(lineage).await {
            Ok(()) => {
                self.states.insert(lineage.clone(), LineageState::Healthy);
                Ok(LineageState::Healthy)
            }
            Err(_) => {
                let attempts = match self.state(lineage) {
                    LineageState::Recovering { attempts, .. } => attempts + 1,
                    _ => 1,
                };
                if attempts >= self.backoff.max_attempts {
                    let reason = format!(
                        "recovery failed {attempts} consecutive times; escalating for attention"
                    );
                    let state = LineageState::NeedsAttention {
                        reason: reason.clone(),
                    };
                    self.states.insert(lineage.clone(), state.clone());
                    let notification = Notification::for_lineage(lineage, reason, now);
                    self.sink.notify(&notification)?;
                    Ok(state)
                } else {
                    let next_backoff = self.backoff.delay_for_attempt(attempts);
                    let state = LineageState::Recovering {
                        attempts,
                        next_backoff,
                    };
                    self.states.insert(lineage.clone(), state.clone());
                    Ok(state)
                }
            }
        }
    }
}

// ============================================================================
// 3. Warm-alternate scheduler + freshness ranking
// ============================================================================

/// A hot-swap-eligible alternate account the scheduler keeps warm.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WarmAlternate {
    /// The alternate account name.
    pub account: String,
    /// The alternate's credential kind (drives the staleness window).
    pub kind: CredentialKind,
    /// The alternate's known expiry, when any.
    pub expires_at: Option<DateTime<Utc>>,
    /// Whether AH can actually keep this spare warm/monitored. When `false`, the
    /// spare must not be pre-minted or injected blindly (mint-on-demand / route
    /// instead) — the "no un-monitored spare" rule.
    pub can_keep_warm: bool,
}

impl WarmAlternate {
    /// Remaining validity at `now`; `None` when the alternate has no expiry
    /// (treated as effectively unbounded — a long-lived issued token).
    pub fn remaining(&self, now: DateTime<Utc>) -> Option<Duration> {
        self.expires_at.map(|e| e - now)
    }

    /// Whether this alternate is stale (expired) at `now`.
    pub fn is_stale(&self, now: DateTime<Utc>) -> bool {
        matches!(self.remaining(now), Some(remaining) if remaining <= Duration::zero())
    }

    /// Whether the alternate is due for a proactive verify/refresh/re-mint: it is
    /// within `refresh_lead` of expiry (or already stale). An alternate with no
    /// expiry is never due on time alone.
    pub fn is_refresh_due(&self, now: DateTime<Utc>, refresh_lead: Duration) -> bool {
        matches!(self.remaining(now), Some(remaining) if remaining <= refresh_lead)
    }
}

/// The pool of warm alternates the scheduler manages for one primary lineage.
#[derive(Debug, Clone, Default)]
pub struct AlternatePool {
    alternates: Vec<WarmAlternate>,
}

impl AlternatePool {
    /// An empty pool.
    pub fn new() -> Self {
        Self::default()
    }

    /// Build a pool from a set of alternates.
    pub fn from_alternates(alternates: Vec<WarmAlternate>) -> Self {
        Self { alternates }
    }

    /// Add an alternate to the pool.
    pub fn push(&mut self, alternate: WarmAlternate) {
        self.alternates.push(alternate);
    }

    /// All alternates due for a proactive verify/refresh/re-mint at `now` — the
    /// scheduler's work list so no monitored spare goes stale unnoticed.
    pub fn refresh_due(&self, now: DateTime<Utc>, refresh_lead: Duration) -> Vec<&WarmAlternate> {
        self.alternates
            .iter()
            .filter(|a| a.can_keep_warm && a.is_refresh_due(now, refresh_lead))
            .collect()
    }

    /// Alternates AH cannot keep warm/monitored — these must be flagged
    /// NeedsAttention rather than pre-minted, per the "no un-monitored spare"
    /// rule; the caller mints-on-demand or routes instead.
    pub fn unmonitorable(&self) -> Vec<&WarmAlternate> {
        self.alternates.iter().filter(|a| !a.can_keep_warm).collect()
    }

    /// The freshness ranking fed to the proxy: only known-good (monitorable,
    /// non-stale) alternates, most-fresh first, so the first alternate picked is
    /// known-good rather than a stale entry that faults at swap time.
    ///
    /// A long-lived issued token (no expiry) is preferred as a spare and ranks
    /// ahead of any dated token, matching the "prefer long-lived issued tokens as
    /// spares" rule.
    pub fn freshness_ranking(&self, now: DateTime<Utc>) -> Vec<&WarmAlternate> {
        let mut ranked: Vec<&WarmAlternate> =
            self.alternates.iter().filter(|a| a.can_keep_warm && !a.is_stale(now)).collect();
        ranked.sort_by(|a, b| {
            // `None` remaining (long-lived, no expiry) is the freshest; otherwise
            // more remaining validity is fresher. Sort descending by remaining.
            let rank = |x: &WarmAlternate| match x.remaining(now) {
                None => i64::MAX,
                Some(d) => d.num_seconds(),
            };
            rank(b).cmp(&rank(a))
        });
        ranked
    }

    /// The best known-good alternate to swap to, if any.
    pub fn best_alternate(&self, now: DateTime<Utc>) -> Option<&WarmAlternate> {
        self.freshness_ranking(now).into_iter().next()
    }
}

// ============================================================================
// 4. Hot-swap: the serving/lineage split
// ============================================================================

/// The lineage credential projection path in a managed agent home — the file
/// that holds the account's OWN (rotating) credential and must NEVER be touched
/// by a hot-swap.
///
/// For Claude this is `<home>/.claude/.credentials.json`; other agents fall back
/// to `<home>/.<agent>/.credentials.json`. This is the byte-unchanged invariant
/// target asserted by `test_hot_swap_never_writes_lineage_credential`.
pub fn lineage_credential_path(home: &Path, agent: &AgentSoftware) -> PathBuf {
    let dir = match agent {
        AgentSoftware::Claude => ".claude".to_string(),
        other => format!(".{}", other.cli_arg()),
    };
    home.join(dir).join(".credentials.json")
}

/// The *serving* token path in a managed agent home — a file DISTINCT from the
/// lineage projection where a dynamic-HOME-switch agent (Claude Code) reads the
/// swapped-in serving token.
///
/// This is the "serving token, distinct from the lineage projection" the spec
/// describes (the role the withdrawn `apiKeyHelper` backing file played). It
/// lives beside, but is never equal to, [`lineage_credential_path`].
pub fn serving_token_path(home: &Path, agent: &AgentSoftware) -> PathBuf {
    let dir = match agent {
        AgentSoftware::Claude => ".claude".to_string(),
        other => format!(".{}", other.cli_arg()),
    };
    home.join(dir).join(".ah-serving-token.json")
}

/// A serving credential injected/served during a hot-swap. Per spec this must be
/// a stateless / long-lived token (never a rotating token maintained from
/// another account's home).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServingCredential {
    /// The alternate account this serving credential belongs to.
    pub account: String,
    /// The serving bearer/token value.
    pub token: String,
    /// The serving credential's kind — must be a shared/stateless kind.
    pub kind: CredentialKind,
    /// The serving credential's expiry, when any.
    pub expires_at: Option<DateTime<Utc>>,
}

/// How the alternate was served after a hot-swap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotSwapServe {
    /// A caching agent: the proxy will impersonate this serving credential on the
    /// wire for subsequent requests. No file in the running home is touched.
    ProxyInjected(ServingCredential),
    /// A re-reading agent (Claude Code): the serving token was written to a
    /// serving file DISTINCT from the lineage projection, and the agent re-reads
    /// it on the next retried request.
    ServingFile {
        /// The serving-file path that was written.
        path: PathBuf,
        /// The serving credential written there.
        credential: ServingCredential,
    },
}

/// Perform a mid-session hot-swap to `alternate` for a running `agent` whose
/// managed home is `home`, touching ONLY the serving credential.
///
/// A mid-session budget fault is a subscription-limit event, so the mechanism is
/// chosen by the agent's per-agent [`CredentialSwitchingCapability`]'s
/// `subscription_strategy` ([`CredentialSwitchStrategy`]):
///
/// * [`CredentialSwitchStrategy::DynamicCredentialHelper`] — the re-reading agent
///   (Claude Code): write the serving token to [`serving_token_path`] (NEVER
///   [`lineage_credential_path`]) and return [`HotSwapServe::ServingFile`]. The
///   agent re-reads it on the next retried request.
/// * [`CredentialSwitchStrategy::ProxySideAuth`] — the caching agent (Codex,
///   Cursor, Copilot, ...): return [`HotSwapServe::ProxyInjected`]; nothing in
///   the home is written.
/// * [`CredentialSwitchStrategy::FailClosed`] — return
///   [`Error::HotSwapFailClosed`] rather than risk a wrong impersonation.
///
/// The serving credential must be a stateless/long-lived kind: a rotating token
/// cannot be maintained from another account's home, so injecting one is
/// refused ([`Error::HotSwapFailClosed`]).
pub async fn hot_swap_to_alternate(
    agent: &AgentSoftware,
    home: &Path,
    alternate: &ServingCredential,
) -> Result<HotSwapServe> {
    // The serving credential must be stateless/long-lived; a rotating token
    // served from a foreign home would strand its lineage rotation.
    if alternate.kind.requires_executor_scope() {
        return Err(Error::HotSwapFailClosed(format!(
            "refusing to serve an executor-scoped ({}) alternate; only stateless/long-lived \
             credentials may be injected on the serving layer",
            alternate.kind.as_str()
        )));
    }

    match agent.credential_switching_capability().subscription_strategy {
        CredentialSwitchStrategy::DynamicCredentialHelper => {
            let serving = serving_token_path(home, agent);
            // Structural guarantee of the security invariant: the serving path is
            // never the lineage projection.
            debug_assert_ne!(
                serving,
                lineage_credential_path(home, agent),
                "the serving path must never equal the lineage projection"
            );
            if let Some(parent) = serving.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }
            let payload = serde_json::json!({
                "account": alternate.account,
                "serving_token": alternate.token,
                "token_kind": "serving",
                "expires_at": alternate.expires_at.map(|e| e.to_rfc3339()),
            });
            tokio::fs::write(&serving, serde_json::to_vec(&payload)?).await?;
            Ok(HotSwapServe::ServingFile {
                path: serving,
                credential: alternate.clone(),
            })
        }
        CredentialSwitchStrategy::ProxySideAuth => {
            // Purely in-memory on the proxy; nothing in the home is touched.
            Ok(HotSwapServe::ProxyInjected(alternate.clone()))
        }
        CredentialSwitchStrategy::FailClosed => Err(Error::HotSwapFailClosed(format!(
            "no proven safe hot-swap mechanism for agent {}; surfacing a typed halt",
            agent.cli_arg()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kind::ExecutorId;

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-06-01T00:00:00+00:00")
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn urgency_is_reactive_first() {
        // A reactive 401/403 wins even when nothing is expiring.
        let obs = LineageObservation {
            kind: CredentialKind::RotatingToken,
            reactive_unauthorized: true,
            expires_at: Some(now() + Duration::days(30)),
            rotation_policy: None,
        };
        assert_eq!(
            compute_refresh_urgency(&obs, now(), Duration::hours(1)),
            RefreshUrgency::ReactiveInvalidation
        );
        // ...and it dominates even a due rotation policy on a static key.
        let obs = LineageObservation {
            kind: CredentialKind::StaticKey,
            reactive_unauthorized: true,
            expires_at: None,
            rotation_policy: Some(RotationPolicy {
                issued_at: now() - Duration::days(365),
                max_age: Duration::days(90),
            }),
        };
        assert_eq!(
            compute_refresh_urgency(&obs, now(), Duration::hours(1)),
            RefreshUrgency::ReactiveInvalidation
        );
    }

    #[test]
    fn urgency_expiry_then_rotation_then_none() {
        // Expiry within lead time on a re-login kind.
        let obs = LineageObservation {
            kind: CredentialKind::LongLivedIssuedToken,
            reactive_unauthorized: false,
            expires_at: Some(now() + Duration::minutes(30)),
            rotation_policy: None,
        };
        assert_eq!(
            compute_refresh_urgency(&obs, now(), Duration::hours(1)),
            RefreshUrgency::ExpiryReLogin
        );
        // Far-future expiry => no urgency.
        let obs = LineageObservation {
            expires_at: Some(now() + Duration::days(30)),
            ..obs
        };
        assert_eq!(
            compute_refresh_urgency(&obs, now(), Duration::hours(1)),
            RefreshUrgency::None
        );
        // Static key past rotation policy => RotationDue (lowest).
        let obs = LineageObservation {
            kind: CredentialKind::StaticKey,
            reactive_unauthorized: false,
            expires_at: None,
            rotation_policy: Some(RotationPolicy {
                issued_at: now() - Duration::days(100),
                max_age: Duration::days(90),
            }),
        };
        assert_eq!(
            compute_refresh_urgency(&obs, now(), Duration::hours(1)),
            RefreshUrgency::RotationDue
        );
        // Healthy static key within policy => None.
        let obs = LineageObservation {
            rotation_policy: Some(RotationPolicy {
                issued_at: now() - Duration::days(10),
                max_age: Duration::days(90),
            }),
            ..obs
        };
        assert_eq!(
            compute_refresh_urgency(&obs, now(), Duration::hours(1)),
            RefreshUrgency::None
        );
    }

    #[test]
    fn capability_mapping_matches_spec() {
        // The subscription-limit hot-swap strategy per agent: Claude re-reads (a
        // dynamic HOME serving-file switch), Codex caches (proxy-side auth), and
        // Gemini OAuth subscription fails closed.
        assert_eq!(
            AgentSoftware::Claude.credential_switching_capability().subscription_strategy,
            CredentialSwitchStrategy::DynamicCredentialHelper
        );
        assert_eq!(
            AgentSoftware::Codex.credential_switching_capability().subscription_strategy,
            CredentialSwitchStrategy::ProxySideAuth
        );
        assert_eq!(
            AgentSoftware::Gemini.credential_switching_capability().subscription_strategy,
            CredentialSwitchStrategy::FailClosed
        );
    }

    #[test]
    fn backoff_grows_and_saturates() {
        let policy = BackoffPolicy {
            base: Duration::seconds(1),
            factor: 2,
            max: Duration::seconds(8),
            max_attempts: 5,
        };
        assert_eq!(policy.delay_for_attempt(1), Duration::seconds(1));
        assert_eq!(policy.delay_for_attempt(2), Duration::seconds(2));
        assert_eq!(policy.delay_for_attempt(3), Duration::seconds(4));
        assert_eq!(policy.delay_for_attempt(4), Duration::seconds(8));
        // Saturates at max.
        assert_eq!(policy.delay_for_attempt(5), Duration::seconds(8));
    }

    #[test]
    fn freshness_ranking_prefers_long_lived_and_drops_stale() {
        let long_lived = WarmAlternate {
            account: "long".into(),
            kind: CredentialKind::LongLivedIssuedToken,
            expires_at: None,
            can_keep_warm: true,
        };
        let fresh = WarmAlternate {
            account: "fresh".into(),
            kind: CredentialKind::RotatingToken,
            expires_at: Some(now() + Duration::hours(5)),
            can_keep_warm: true,
        };
        let soon = WarmAlternate {
            account: "soon".into(),
            kind: CredentialKind::RotatingToken,
            expires_at: Some(now() + Duration::minutes(5)),
            can_keep_warm: true,
        };
        let stale = WarmAlternate {
            account: "stale".into(),
            kind: CredentialKind::RotatingToken,
            expires_at: Some(now() - Duration::minutes(5)),
            can_keep_warm: true,
        };
        let unmonitorable = WarmAlternate {
            account: "ghost".into(),
            kind: CredentialKind::RotatingToken,
            expires_at: Some(now() + Duration::hours(10)),
            can_keep_warm: false,
        };
        let pool = AlternatePool::from_alternates(vec![
            soon.clone(),
            stale.clone(),
            long_lived.clone(),
            fresh.clone(),
            unmonitorable.clone(),
        ]);
        let ranking: Vec<&str> =
            pool.freshness_ranking(now()).iter().map(|a| a.account.as_str()).collect();
        // Long-lived first, then most remaining validity; stale and unmonitorable dropped.
        assert_eq!(ranking, vec!["long", "fresh", "soon"]);
        assert_eq!(pool.best_alternate(now()).unwrap().account, "long");
        // The unmonitorable spare is flagged, not injected.
        assert_eq!(pool.unmonitorable().len(), 1);
        assert_eq!(pool.unmonitorable()[0].account, "ghost");
    }

    #[tokio::test]
    async fn hot_swap_dynamic_writes_serving_file_not_lineage() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        // Plant a lineage projection with known bytes.
        let lineage = lineage_credential_path(home, &AgentSoftware::Claude);
        tokio::fs::create_dir_all(lineage.parent().unwrap()).await.unwrap();
        let lineage_bytes = br#"{"claudeAiOauth":{"accessToken":"LINEAGE"}}"#;
        tokio::fs::write(&lineage, lineage_bytes).await.unwrap();

        let alternate = ServingCredential {
            account: "spare".into(),
            token: "serve-me".into(),
            kind: CredentialKind::LongLivedIssuedToken,
            expires_at: Some(now() + Duration::days(200)),
        };
        let serve = hot_swap_to_alternate(&AgentSoftware::Claude, home, &alternate).await.unwrap();
        match serve {
            HotSwapServe::ServingFile { path, .. } => {
                assert_ne!(path, lineage);
                assert!(path.exists());
            }
            other => panic!("expected serving file, got {other:?}"),
        }
        // The lineage projection is byte-unchanged.
        assert_eq!(tokio::fs::read(&lineage).await.unwrap(), lineage_bytes);
    }

    #[tokio::test]
    async fn hot_swap_fails_closed_for_unproven_agent_and_rotating_serving() {
        let tmp = tempfile::tempdir().unwrap();
        // Gemini => fail-closed.
        let ll = ServingCredential {
            account: "spare".into(),
            token: "t".into(),
            kind: CredentialKind::LongLivedIssuedToken,
            expires_at: None,
        };
        assert!(matches!(
            hot_swap_to_alternate(&AgentSoftware::Gemini, tmp.path(), &ll).await,
            Err(Error::HotSwapFailClosed(_))
        ));
        // A rotating serving credential is refused even for a capable agent.
        let rotating = ServingCredential {
            kind: CredentialKind::RotatingToken,
            ..ll
        };
        assert!(matches!(
            hot_swap_to_alternate(&AgentSoftware::Claude, tmp.path(), &rotating).await,
            Err(Error::HotSwapFailClosed(_))
        ));
    }

    /// A minimal in-memory recovery action that always fails, for the backoff
    /// unit test (the integration tests drive the real M2 relogin through the
    /// mock).
    struct AlwaysFail;
    impl RecoveryAction for AlwaysFail {
        async fn recover(&self, _lineage: &LineageKey) -> Result<()> {
            Err(Error::LoginFlow("mock failure".into()))
        }
    }

    #[tokio::test]
    async fn orchestrator_escalates_after_max_attempts() {
        let sink = RecordingNotificationSink::new();
        let policy = BackoffPolicy {
            base: Duration::seconds(1),
            factor: 2,
            max: Duration::seconds(30),
            max_attempts: 3,
        };
        let mut orch =
            RefreshOrchestrator::new(RefresherRole::Authorized, AlwaysFail, sink.clone(), policy);
        let lineage = LineageKey::new(
            AgentSoftware::Claude,
            "work".to_string(),
            ExecutorId::new("exec-a").unwrap(),
        )
        .unwrap();

        let s1 = orch
            .on_urgency(&lineage, RefreshUrgency::ReactiveInvalidation, now())
            .await
            .unwrap();
        assert!(matches!(s1, LineageState::Recovering { attempts: 1, .. }));
        let s2 = orch
            .on_urgency(&lineage, RefreshUrgency::ReactiveInvalidation, now())
            .await
            .unwrap();
        assert!(matches!(s2, LineageState::Recovering { attempts: 2, .. }));
        let s3 = orch
            .on_urgency(&lineage, RefreshUrgency::ReactiveInvalidation, now())
            .await
            .unwrap();
        assert!(matches!(s3, LineageState::NeedsAttention { .. }));
        assert_eq!(sink.notifications().len(), 1);
    }

    #[tokio::test]
    async fn observer_never_recovers_only_notifies() {
        let sink = RecordingNotificationSink::new();
        let mut orch = RefreshOrchestrator::new(
            RefresherRole::Observer,
            AlwaysFail,
            sink.clone(),
            BackoffPolicy::default(),
        );
        let lineage = LineageKey::new(
            AgentSoftware::Claude,
            "work".to_string(),
            ExecutorId::new("exec-a").unwrap(),
        )
        .unwrap();
        let state = orch
            .on_urgency(&lineage, RefreshUrgency::ReactiveInvalidation, now())
            .await
            .unwrap();
        // Never entered recovery; raised exactly one notification instead.
        assert_eq!(state, LineageState::Healthy);
        assert!(!orch.is_authorized_refresher());
        assert_eq!(sink.notifications().len(), 1);
    }
}
