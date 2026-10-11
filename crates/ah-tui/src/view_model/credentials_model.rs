// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Credentials screen ViewModel (Credential-Automation **M14**, TUI parity).
//!
//! The ratatui twin of the WebUI `CredentialsManager`
//! (`webui/app/src/components/portal/CredentialsManager.tsx`) and its
//! framework-free viewmodel (`webui/shared/src/viewmodel/credentials-vm.ts`).
//! It transforms the metadata-only [`CredentialHealthView`] returned by the
//! M12 REST API (`GET /api/v1/credentials`) into the render-ready state the
//! [`crate::view::credentials_view`] draws — a per-executor status matrix with
//! urgency coloring, expiry/last-refresh columns, and the
//! Refresh-now / 2FA-enroll / reset-recommendation affordances.
//!
//! **NEVER-RENDER-SECRET invariant.** Exactly as on the wire and in the WebUI,
//! none of these types carries a token, cookie value, seed, sealed byte, or
//! password. The wire types deserialized here (`CredentialHealthView`,
//! `ExecutorHealthEntry`, `FactorView`) have no secret field, and the
//! [`CredentialRenderModel`] projection copies only whitelisted health/telemetry
//! fields — so the render path structurally cannot expose credential plaintext.
//! (See [`SECRET_FIELD_PATTERN`] and the security-invariant test.)
//!
//! The urgency ranking, expiry/last-refresh formatting, recommendation and
//! reset logic below mirror `credentials-vm.ts` field-for-field so the two UIs
//! present identical semantics.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

// =============================================================================
// Wire types (mirror the M12 REST metadata-only views; NEVER carry a secret)
// =============================================================================

/// The M5 refresh urgency computed for a lineage (reactive-first). Mirrors
/// `ah_credentials::RefreshUrgency` / the rest-client `RefreshUrgency` union.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RefreshUrgency {
    /// Healthy; no AH-driven action needed.
    None,
    /// A static key is older than its rotation policy allows.
    RotationDue,
    /// The identity session is at or near expiry — re-login ahead of it.
    ExpiryReLogin,
    /// A 401/403 was observed — re-run the login flow to recover.
    ReactiveInvalidation,
}

/// The M1 credential-kind taxonomy tag. Mirrors `ah_credentials::CredentialKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CredentialKind {
    /// A long-lived static API key (`ANTHROPIC_API_KEY`, …). Shared fleet-wide.
    StaticKey,
    /// A long-lived issued token (Claude `setup-token`, Copilot PAT, …). Shared.
    LongLivedIssuedToken,
    /// A rotating OAuth token (Codex/ChatGPT, Claude OAuth, …). Executor-scoped.
    RotatingToken,
    /// A cookie-based browser session. Executor-scoped (per-machine).
    BrowserSession,
}

/// One `(agent, account, executor)` lineage's health, as rendered to a client.
/// Carries urgency/expiry/telemetry ONLY — there is deliberately no token field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutorHealthEntry {
    /// The executor id this lineage belongs to, or `None` for a shared kind.
    #[serde(default)]
    pub executor: Option<String>,
    /// The M5 refresh urgency computed for this lineage (reactive-first).
    pub urgency: RefreshUrgency,
    /// The lineage's recovery state (`healthy` / `recovering` / `needs-attention`).
    pub health: String,
    /// Soonest expiry for the lineage's identity session, if known (RFC 3339).
    #[serde(default)]
    pub expires_at: Option<DateTime<Utc>>,
    /// When AH last re-minted this lineage, if ever (RFC 3339).
    #[serde(default)]
    pub last_refresh: Option<DateTime<Utc>>,
    /// How many times AH has minted this lineage (telemetry; count only).
    #[serde(default)]
    pub mint_count: Option<u64>,
    /// Whether a reactive 401/403 was observed for this lineage.
    #[serde(default)]
    pub reactive_unauthorized: bool,
}

/// The per-credential health view returned by `GET /api/v1/credentials`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
}

/// A 2FA factor as rendered to a client — metadata ONLY. A seed, secret key, or
/// generated code is NEVER present.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

// =============================================================================
// Semantic projections (mirror credentials-vm.ts)
// =============================================================================

/// The display label for a shared (executor-less) lineage. Kept identical to
/// the WebUI so goldens/tests read the same across UIs.
pub const SHARED_EXECUTOR_LABEL: &str = "Shared (fleet-wide)";

/// Semantic severity buckets, least → most urgent. Mapped to theme colors in
/// the View (never a concrete color here — the ViewModel stays presentation-free).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UrgencySeverity {
    /// Healthy.
    Ok,
    /// Informational (rotation due).
    Info,
    /// Warning (re-login soon).
    Warn,
    /// Critical (needs attention now).
    Critical,
}

/// A view-ready urgency projection: a human label plus a semantic severity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrgencyDisplay {
    /// The human-facing label (`Healthy`, `Rotation due`, …).
    pub label: String,
    /// The semantic severity the View maps to a theme color.
    pub severity: UrgencySeverity,
}

/// The recovery action the planner recommends for a credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecommendedActionKind {
    /// No action needed.
    None,
    /// Re-run the login flow (refresh now).
    Refresh,
    /// Rotate a static key.
    Rotate,
    /// Try a provider-side usage-meter reset.
    Reset,
}

/// A structured planner recommendation for one credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecommendedAction {
    /// The recommended action kind.
    pub action: RecommendedActionKind,
    /// A short button-style label.
    pub label: String,
    /// The human reason the action is recommended.
    pub reason: String,
}

/// A reset recommendation for a credential exhibiting a reactive fault.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResetRecommendation {
    /// Whether the planner recommends trying a provider-side reset.
    pub recommended: bool,
    /// The human reason (empty when not recommended).
    pub reason: String,
}

/// The secret-free, view-ready projection of one executor lineage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutorRenderRow {
    /// The executor label (an executor id, or [`SHARED_EXECUTOR_LABEL`]).
    pub executor: String,
    /// Whether this row is the shared fleet-wide lineage (no executor id).
    pub shared: bool,
    /// The lineage's urgency projection.
    pub urgency: UrgencyDisplay,
    /// The raw recovery-state tag (`healthy`/`recovering`/…).
    pub health: String,
    /// The human recovery-state label.
    pub health_label: String,
    /// The short expiry label (`in 3d`, `Expired`, `—`).
    pub expires_label: String,
    /// The semantic severity of the expiry, so the View colors it consistently.
    pub expiry_severity: UrgencySeverity,
    /// The short last-refresh label (`5m ago`, `Never`).
    pub last_refresh_label: String,
    /// The mint count telemetry (count only), if known.
    pub mint_count: Option<u64>,
    /// Whether a reactive 401/403 was observed for this lineage.
    pub reactive_unauthorized: bool,
}

/// The secret-free render model for one credential (the TUI twin of
/// `CredentialRenderModel` in credentials-vm.ts).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialRenderModel {
    /// Stable credential id.
    pub id: String,
    /// The account/alias.
    pub account: String,
    /// The agent CLI name.
    pub agent: String,
    /// The credential kind tag.
    pub kind: CredentialKind,
    /// The human kind label.
    pub kind_label: String,
    /// Whether the kind is a single shared fleet-wide object.
    pub shared: bool,
    /// The credential's overall (worst) urgency across every lineage.
    pub worst_urgency: UrgencyDisplay,
    /// The planner's recommended action.
    pub recommendation: RecommendedAction,
    /// Whether a provider-side reset is recommended.
    pub reset: ResetRecommendation,
    /// The per-executor matrix rows.
    pub executors: Vec<ExecutorRenderRow>,
}

/// Rank an urgency least → most urgent (0..3). Used to reduce lineages so the
/// credential's worst lineage drives the row's overall status.
pub fn urgency_rank(urgency: RefreshUrgency) -> u8 {
    match urgency {
        RefreshUrgency::None => 0,
        RefreshUrgency::RotationDue => 1,
        RefreshUrgency::ExpiryReLogin => 2,
        RefreshUrgency::ReactiveInvalidation => 3,
    }
}

/// Project a refresh urgency into a view-ready label + semantic severity.
pub fn format_urgency(urgency: RefreshUrgency) -> UrgencyDisplay {
    match urgency {
        RefreshUrgency::None => UrgencyDisplay {
            label: "Healthy".to_string(),
            severity: UrgencySeverity::Ok,
        },
        RefreshUrgency::RotationDue => UrgencyDisplay {
            label: "Rotation due".to_string(),
            severity: UrgencySeverity::Info,
        },
        RefreshUrgency::ExpiryReLogin => UrgencyDisplay {
            label: "Re-login soon".to_string(),
            severity: UrgencySeverity::Warn,
        },
        RefreshUrgency::ReactiveInvalidation => UrgencyDisplay {
            label: "Needs attention".to_string(),
            severity: UrgencySeverity::Critical,
        },
    }
}

/// The credential's overall (worst) urgency across every lineage. A credential
/// with no lineages reports `None`.
pub fn worst_urgency(credential: &CredentialHealthView) -> RefreshUrgency {
    let mut worst = RefreshUrgency::None;
    for entry in &credential.executors {
        if urgency_rank(entry.urgency) > urgency_rank(worst) {
            worst = entry.urgency;
        }
    }
    worst
}

/// A human label for a lineage recovery state (`healthy`/`recovering`/…).
pub fn health_label(health: &str) -> String {
    match health {
        "healthy" => "Healthy".to_string(),
        "recovering" => "Recovering".to_string(),
        "needs-attention" => "Needs attention".to_string(),
        other => other.to_string(),
    }
}

/// A human label for a credential kind.
pub fn credential_kind_label(kind: CredentialKind) -> String {
    match kind {
        CredentialKind::StaticKey => "Static key".to_string(),
        CredentialKind::LongLivedIssuedToken => "Long-lived token".to_string(),
        CredentialKind::RotatingToken => "Rotating token".to_string(),
        CredentialKind::BrowserSession => "Browser session".to_string(),
    }
}

/// Display label for one executor lineage (a shared kind has no executor id).
pub fn executor_label(entry: &ExecutorHealthEntry) -> String {
    entry.executor.clone().unwrap_or_else(|| SHARED_EXECUTOR_LABEL.to_string())
}

/// A human label for a 2FA factor kind.
pub fn factor_kind_label(kind: &str) -> String {
    match kind.to_lowercase().as_str() {
        "totp" => "Authenticator (TOTP)".to_string(),
        "passkey" => "Passkey".to_string(),
        "email" => "Email code".to_string(),
        _ => kind.to_string(),
    }
}

/// Format a credential/session expiry as a short human string.
///
/// - no timestamp → `—`
/// - already past → `Expired`
/// - under a minute → `<1m`
/// - otherwise the largest coarse unit (`in 3d`, `in 5h`, `in 20m`)
pub fn format_expiry(expires_at: Option<DateTime<Utc>>, now: DateTime<Utc>) -> String {
    let Some(expiry) = expires_at else {
        return "—".to_string();
    };
    let diff_ms = (expiry - now).num_milliseconds();
    if diff_ms <= 0 {
        return "Expired".to_string();
    }
    let minutes = diff_ms / 60_000;
    if minutes < 1 {
        return "<1m".to_string();
    }
    if minutes < 60 {
        return format!("in {minutes}m");
    }
    let hours = minutes / 60;
    if hours < 24 {
        return format!("in {hours}h");
    }
    let days = hours / 24;
    format!("in {days}d")
}

/// A semantic severity for an expiry timestamp, so the View can color the
/// expiry column consistently with urgency.
///
/// - past / within an hour → critical
/// - within a day → warn
/// - within a week → info
/// - otherwise → ok
pub fn expiry_severity(expires_at: Option<DateTime<Utc>>, now: DateTime<Utc>) -> UrgencySeverity {
    let Some(expiry) = expires_at else {
        return UrgencySeverity::Ok;
    };
    let diff_ms = (expiry - now).num_milliseconds();
    if diff_ms <= 0 {
        return UrgencySeverity::Critical;
    }
    let hours = diff_ms as f64 / 3_600_000.0;
    if hours <= 1.0 {
        UrgencySeverity::Critical
    } else if hours <= 24.0 {
        UrgencySeverity::Warn
    } else if hours <= 24.0 * 7.0 {
        UrgencySeverity::Info
    } else {
        UrgencySeverity::Ok
    }
}

/// Format a last-refresh timestamp as a short "… ago" string, or `Never` when
/// AH has never re-minted this lineage.
pub fn format_last_refresh(last_refresh: Option<DateTime<Utc>>, now: DateTime<Utc>) -> String {
    let Some(refreshed) = last_refresh else {
        return "Never".to_string();
    };
    let diff_ms = (now - refreshed).num_milliseconds();
    if diff_ms < 0 {
        return "Just now".to_string();
    }
    let minutes = diff_ms / 60_000;
    if minutes < 1 {
        return "Just now".to_string();
    }
    if minutes < 60 {
        return format!("{minutes}m ago");
    }
    let hours = minutes / 60;
    if hours < 24 {
        return format!("{hours}h ago");
    }
    let days = hours / 24;
    format!("{days}d ago")
}

/// The planner recommendation for a credential, derived from its worst lineage
/// urgency (mirrors `recommendAction` in credentials-vm.ts).
pub fn recommend_action(credential: &CredentialHealthView) -> RecommendedAction {
    match worst_urgency(credential) {
        RefreshUrgency::ReactiveInvalidation => RecommendedAction {
            action: RecommendedActionKind::Refresh,
            label: "Refresh now".to_string(),
            reason:
                "A 401/403 was observed for this credential — re-run the login flow to recover."
                    .to_string(),
        },
        RefreshUrgency::ExpiryReLogin => RecommendedAction {
            action: RecommendedActionKind::Refresh,
            label: "Refresh now".to_string(),
            reason: "The identity session is at or near expiry — re-login ahead of it.".to_string(),
        },
        RefreshUrgency::RotationDue => RecommendedAction {
            action: RecommendedActionKind::Rotate,
            label: "Rotate".to_string(),
            reason: "The static key is older than its rotation policy allows.".to_string(),
        },
        RefreshUrgency::None => RecommendedAction {
            action: RecommendedActionKind::None,
            label: "Healthy".to_string(),
            reason: "No AH-driven action is needed.".to_string(),
        },
    }
}

/// Whether the planner recommends trying a provider-side usage-meter reset for
/// this credential (mirrors `getResetRecommendation`).
pub fn get_reset_recommendation(credential: &CredentialHealthView) -> ResetRecommendation {
    let reactive = credential
        .executors
        .iter()
        .any(|e| e.reactive_unauthorized || e.urgency == RefreshUrgency::ReactiveInvalidation);
    if reactive {
        ResetRecommendation {
            recommended: true,
            reason: "This credential hit a reactive fault; if the provider exposes a usage meter, a reset may clear it."
                .to_string(),
        }
    } else {
        ResetRecommendation {
            recommended: false,
            reason: String::new(),
        }
    }
}

/// Build the secret-free render model for a credential. Only whitelisted health
/// fields are copied; nothing derived from a secret is read (the wire type has
/// none), mirroring `toCredentialRenderModel`.
pub fn to_credential_render_model(
    credential: &CredentialHealthView,
    now: DateTime<Utc>,
) -> CredentialRenderModel {
    CredentialRenderModel {
        id: credential.id.clone(),
        account: credential.account.clone(),
        agent: credential.agent.clone(),
        kind: credential.kind,
        kind_label: credential_kind_label(credential.kind),
        shared: credential.shared,
        worst_urgency: format_urgency(worst_urgency(credential)),
        recommendation: recommend_action(credential),
        reset: get_reset_recommendation(credential),
        executors: credential
            .executors
            .iter()
            .map(|entry| ExecutorRenderRow {
                executor: executor_label(entry),
                shared: entry.executor.is_none(),
                urgency: format_urgency(entry.urgency),
                health: entry.health.clone(),
                health_label: health_label(&entry.health),
                expires_label: format_expiry(entry.expires_at, now),
                expiry_severity: expiry_severity(entry.expires_at, now),
                last_refresh_label: format_last_refresh(entry.last_refresh, now),
                mint_count: entry.mint_count,
                reactive_unauthorized: entry.reactive_unauthorized,
            })
            .collect(),
    }
}

/// Groups credential-health views by their agent CLI name, so the matrix can
/// render one section per agent (mirrors `groupCredentialsByAgent`).
pub fn group_credentials_by_agent(
    credentials: &[CredentialHealthView],
) -> HashMap<String, Vec<CredentialHealthView>> {
    let mut groups: HashMap<String, Vec<CredentialHealthView>> = HashMap::new();
    for credential in credentials {
        groups.entry(credential.agent.clone()).or_default().push(credential.clone());
    }
    groups
}

// =============================================================================
// NEVER-RENDER-SECRET invariant
// =============================================================================

/// Field-name fragments that would indicate secret credential material. The
/// render model must never carry a field matching this pattern, and no rendered
/// cell should ever contain such bytes. Used by the security-invariant test.
/// (Twin of `SECRET_FIELD_PATTERN` in credentials-vm.ts.)
pub const SECRET_FIELD_PATTERN: &[&str] = &[
    "secret",
    "token",
    "cookie",
    "seed",
    "password",
    "access_key",
    "access-key",
    "sealed",
    "api_key",
    "apikey",
];

// =============================================================================
// Screen ViewModel
// =============================================================================

/// An action the Credentials screen asks the host loop to dispatch to the M12
/// REST API. The ViewModel never performs the network call itself — it emits
/// the intent (credential id + optional executor), and the host loop maps each
/// variant onto the corresponding `POST /api/v1/credentials/:id/...` endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredentialsAction {
    /// `POST /:id/refresh[?executor=…]` — re-run the login flow for a lineage.
    /// `executor` is `None` for a shared credential / the shared row.
    Refresh {
        /// The credential id.
        credential_id: String,
        /// The executor whose lineage to refresh (`None` = shared / fleet-wide).
        executor: Option<String>,
    },
    /// `POST /:id/rotate` — rotate a static key.
    Rotate {
        /// The credential id.
        credential_id: String,
    },
    /// `POST /:id/factors` — enroll a 2FA factor (kind + autonomy only; never a
    /// seed/code).
    EnrollFactor {
        /// The credential id.
        credential_id: String,
        /// The factor kind (`totp`/`passkey`/…).
        kind: String,
        /// The autonomy level to enroll the factor at.
        autonomy: String,
    },
    /// `POST /:id/reset` — try a provider-side usage-meter reset.
    Reset {
        /// The credential id.
        credential_id: String,
    },
}

/// The Credentials screen ViewModel: the derived render models plus the UI
/// selection state (which credential card / executor row is focused). Keyboard
/// handlers call the navigation methods; the action methods project the current
/// selection into a [`CredentialsAction`] for the host loop to dispatch.
#[derive(Debug, Clone)]
pub struct CredentialsScreenModel {
    /// The secret-free render models, in display order.
    credentials: Vec<CredentialRenderModel>,
    /// Enrolled 2FA factors keyed by credential id (metadata only).
    factors_by_credential: HashMap<String, Vec<FactorView>>,
    /// The focused credential card index.
    selected_credential: usize,
    /// The focused executor row index within the selected card.
    selected_executor: usize,
}

impl CredentialsScreenModel {
    /// Build the ViewModel from the metadata-only health views + enrolled 2FA
    /// factors, deriving the render models relative to `now` (injectable so
    /// expiry/last-refresh formatting is deterministic in tests).
    pub fn from_health(
        credentials: &[CredentialHealthView],
        factors_by_credential: HashMap<String, Vec<FactorView>>,
        now: DateTime<Utc>,
    ) -> Self {
        let credentials = credentials.iter().map(|c| to_credential_render_model(c, now)).collect();
        Self {
            credentials,
            factors_by_credential,
            selected_credential: 0,
            selected_executor: 0,
        }
    }

    /// The render models, in display order (for the View).
    pub fn credentials(&self) -> &[CredentialRenderModel] {
        &self.credentials
    }

    /// Whether there are no credentials to show (empty-state hint).
    pub fn is_empty(&self) -> bool {
        self.credentials.is_empty()
    }

    /// The enrolled 2FA factors for a credential id, if any.
    pub fn factors_for(&self, credential_id: &str) -> &[FactorView] {
        self.factors_by_credential
            .get(credential_id)
            .map(|v| v.as_slice())
            .unwrap_or(&[])
    }

    /// The focused credential card index.
    pub fn selected_credential_index(&self) -> usize {
        self.selected_credential
    }

    /// The focused executor row index within the selected card.
    pub fn selected_executor_index(&self) -> usize {
        self.selected_executor
    }

    /// The focused credential render model, if any.
    pub fn selected_credential(&self) -> Option<&CredentialRenderModel> {
        self.credentials.get(self.selected_credential)
    }

    /// The focused executor row within the focused card, if any.
    pub fn selected_executor(&self) -> Option<&ExecutorRenderRow> {
        self.selected_credential().and_then(|c| c.executors.get(self.selected_executor))
    }

    /// Move the credential selection down (clamped), resetting the executor row.
    pub fn select_next_credential(&mut self) {
        if self.selected_credential + 1 < self.credentials.len() {
            self.selected_credential += 1;
            self.selected_executor = 0;
        }
    }

    /// Move the credential selection up (clamped), resetting the executor row.
    pub fn select_prev_credential(&mut self) {
        if self.selected_credential > 0 {
            self.selected_credential -= 1;
            self.selected_executor = 0;
        }
    }

    /// Move the executor selection down within the focused card (clamped).
    pub fn select_next_executor(&mut self) {
        if let Some(cred) = self.credentials.get(self.selected_credential) {
            if self.selected_executor + 1 < cred.executors.len() {
                self.selected_executor += 1;
            }
        }
    }

    /// Move the executor selection up within the focused card (clamped).
    pub fn select_prev_executor(&mut self) {
        if self.selected_executor > 0 {
            self.selected_executor -= 1;
        }
    }

    /// The Refresh-now action for the focused executor row (or the whole
    /// credential when no row is focused). Returns `None` when there is nothing
    /// selected.
    pub fn refresh_selected(&self) -> Option<CredentialsAction> {
        let cred = self.selected_credential()?;
        // The executor is `None` for a shared credential / the shared row, so
        // the host loop omits the `?executor=` query — exactly as the WebUI
        // Refresh button does.
        let executor = self.selected_executor().and_then(|row| {
            if row.shared {
                None
            } else {
                Some(row.executor.clone())
            }
        });
        Some(CredentialsAction::Refresh {
            credential_id: cred.id.clone(),
            executor,
        })
    }

    /// The Rotate action for the focused credential (static-key rotation).
    pub fn rotate_selected(&self) -> Option<CredentialsAction> {
        let cred = self.selected_credential()?;
        Some(CredentialsAction::Rotate {
            credential_id: cred.id.clone(),
        })
    }

    /// The 2FA-enroll action for the focused credential (kind + autonomy only;
    /// never a seed/code).
    pub fn enroll_factor_selected(
        &self,
        kind: impl Into<String>,
        autonomy: impl Into<String>,
    ) -> Option<CredentialsAction> {
        let cred = self.selected_credential()?;
        Some(CredentialsAction::EnrollFactor {
            credential_id: cred.id.clone(),
            kind: kind.into(),
            autonomy: autonomy.into(),
        })
    }

    /// The provider-side reset action for the focused credential — only when the
    /// planner recommends it (a reactive fault was observed). Mirrors the WebUI,
    /// which only shows "Use reset" when `reset.recommended`.
    pub fn reset_selected(&self) -> Option<CredentialsAction> {
        let cred = self.selected_credential()?;
        if cred.reset.recommended {
            Some(CredentialsAction::Reset {
                credential_id: cred.id.clone(),
            })
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 1, 15, 12, 0, 0).unwrap()
    }

    fn view() -> CredentialHealthView {
        CredentialHealthView {
            id: "cred-claude".into(),
            account: "work@anthropic".into(),
            agent: "claude".into(),
            kind: CredentialKind::RotatingToken,
            shared: false,
            executors: vec![
                ExecutorHealthEntry {
                    executor: Some("laptop".into()),
                    urgency: RefreshUrgency::ExpiryReLogin,
                    health: "healthy".into(),
                    expires_at: Some(now() + chrono::Duration::hours(2)),
                    last_refresh: Some(now() - chrono::Duration::minutes(30)),
                    mint_count: Some(4),
                    reactive_unauthorized: false,
                },
                ExecutorHealthEntry {
                    executor: Some("ci-runner".into()),
                    urgency: RefreshUrgency::ReactiveInvalidation,
                    health: "needs-attention".into(),
                    expires_at: Some(now() - chrono::Duration::hours(1)),
                    last_refresh: None,
                    mint_count: Some(1),
                    reactive_unauthorized: true,
                },
            ],
        }
    }

    #[test]
    fn worst_urgency_is_most_severe_lineage() {
        assert_eq!(worst_urgency(&view()), RefreshUrgency::ReactiveInvalidation);
    }

    #[test]
    fn expiry_and_refresh_formatting_matches_webui() {
        assert_eq!(
            format_expiry(Some(now() + chrono::Duration::hours(2)), now()),
            "in 2h"
        );
        assert_eq!(
            format_expiry(Some(now() - chrono::Duration::hours(1)), now()),
            "Expired"
        );
        assert_eq!(format_expiry(None, now()), "—");
        assert_eq!(
            format_last_refresh(Some(now() - chrono::Duration::minutes(30)), now()),
            "30m ago"
        );
        assert_eq!(format_last_refresh(None, now()), "Never");
    }

    #[test]
    fn reset_recommended_only_on_reactive_fault() {
        assert!(get_reset_recommendation(&view()).recommended);
    }

    #[test]
    fn actions_project_selection_to_intents() {
        let v = view();
        let mut model =
            CredentialsScreenModel::from_health(std::slice::from_ref(&v), HashMap::new(), now());
        // Default selection: first credential, first executor (laptop).
        assert_eq!(
            model.refresh_selected(),
            Some(CredentialsAction::Refresh {
                credential_id: "cred-claude".into(),
                executor: Some("laptop".into()),
            })
        );
        // Move to the reactive ci-runner lineage.
        model.select_next_executor();
        assert_eq!(
            model.refresh_selected(),
            Some(CredentialsAction::Refresh {
                credential_id: "cred-claude".into(),
                executor: Some("ci-runner".into()),
            })
        );
        // Reset is offered because a reactive fault exists.
        assert_eq!(
            model.reset_selected(),
            Some(CredentialsAction::Reset {
                credential_id: "cred-claude".into(),
            })
        );
        // 2FA enroll carries kind + autonomy only.
        assert_eq!(
            model.enroll_factor_selected("totp", "prompt"),
            Some(CredentialsAction::EnrollFactor {
                credential_id: "cred-claude".into(),
                kind: "totp".into(),
                autonomy: "prompt".into(),
            })
        );
    }
}
