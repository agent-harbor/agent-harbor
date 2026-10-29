// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **sync policy by credential tier** of `ah credentials push` / `pull`
//! (Credential-Automation M21).
//!
//! The authoritative tables are
//! [`specs/Credential-Minting-and-Sync.md`](../../../../specs/Credential-Minting-and-Sync.md)
//! § "Sync Policy by Credential Tier" and
//! [`specs/Hard-Credential-Enrollment-and-Transfer.md`](../../../../specs/Hard-Credential-Enrollment-and-Transfer.md)
//! § 2.2. In short:
//!
//! | Tier | Push / pull behaviour |
//! | ---- | --------------------- |
//! | long-lived issued token, static key | synced by default |
//! | `Migratable` browser session | synced by default |
//! | enrolled hard factor (TOTP seed, soft passkey) | synced by default; a `local_only` factor never |
//! | `RotatingToken` (every single-holder login) | never sealed for every device (kept on the device, or handed over to the LLM proxy host by `--include-rotating`); never materialized from a pulled copy |
//! | `DeviceBound` (DBSC) browser session | refused unconditionally, with a recorded [`DroppedReason`] |
//!
//! This module holds the pieces that policy needs and that are not specific to
//! one object family:
//!
//! - the **per-credential outcome** types every push / pull report carries, so
//!   an operator sees for each credential whether it was synced, skipped (with
//!   the reason) or refused (with the dropped items);
//! - the **device-bound classifier** applied to a managed browser profile's
//!   cookies (before sealing on push, and again before materializing on pull,
//!   so an object a relay or an older device delivers is held to the same rule);
//! - the **hard-factor object family**: the `ah-factor-credential/v1` envelope
//!   under which an enrolled TOTP seed or soft passkey crosses the blind relay.
//!
//! Nothing here prints or logs a secret: outcomes carry labels, tiers and
//! reasons; dropped items carry cookie *names* and hosts, never values.

use ah_credentials::CredentialsConfig;
use ah_credentials::two_factor::{SyncableFactor, VaultTwoFactorStore};
use ah_vault::{LocalObject, Vault, object_id};
use anyhow::{Context, Result};
use browser_credentials_migration::session::{
    DeviceBoundPolicy, Migratability, SessionCookie, detect_migratability,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zeroize::Zeroize;

use crate::credentials::vault_bridge::BridgeReport;

// =============================================================================
// Per-credential outcomes
// =============================================================================

/// The tier a managed browser profile (a `Migratable` cookie session) is reported
/// under.
pub const SESSION_TIER: &str = "browser-session";

/// What one push / pull pass did with one credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum OutcomeStatus {
    /// Sealed into the vault by this push (it is uploaded with the pass).
    Synced,
    /// The vault already held exactly this content; nothing changed.
    Unchanged,
    /// Written into the local registry / profile / factor store by a pull.
    Materialized,
    /// A pulled copy was not applied because the local entry is newer.
    KeptLocal,
    /// A pull removed the local entry because another device deleted the
    /// account (a deletion tombstone, Self-Hosted-Fleet G9c).
    Removed,
    /// Not synced, for the reason given (opt-in missing, unreadable, ...).
    Skipped,
    /// Structurally refused by policy (device-bound session); never synced,
    /// not even with an opt-in flag. The dropped items say why.
    Refused,
}

/// One thing a refusal dropped, mirroring
/// [`browser_credentials_migration::session::DroppedItem`] with `PartialEq` so
/// reports can be compared in tests. Carries a cookie *name* or origin, never a
/// value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DroppedReason {
    /// What was dropped (`cookie`, `origin`, ...).
    pub kind: String,
    /// The dropped identifier (cookie name, origin).
    pub what: String,
    /// Why it was dropped.
    pub reason: String,
}

/// The outcome of one credential in a push / pull pass.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CredentialOutcome {
    /// `name/agent` for a registry login, `<profile>/browser-profile` for a
    /// managed browser profile, `<account>/2fa:<label>` for a hard factor.
    pub label: String,
    /// The tier the policy applied: the registry `credential_kind`
    /// (`long-lived-issued-token`, `rotating-token`, ...), `browser-session`,
    /// or `hard-factor:<kind>`; `unclassified` for an account with no recorded
    /// kind.
    pub tier: String,
    /// What happened.
    pub status: OutcomeStatus,
    /// Why, for everything but a plain success.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The recorded dropped items of a refusal.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dropped: Vec<DroppedReason>,
}

impl BridgeReport {
    /// Record one outcome, without touching the legacy per-bucket lists.
    pub fn note(
        &mut self,
        label: impl Into<String>,
        tier: impl Into<String>,
        status: OutcomeStatus,
        reason: Option<String>,
    ) {
        self.outcomes.push(CredentialOutcome {
            label: label.into(),
            tier: tier.into(),
            status,
            reason,
            dropped: Vec::new(),
        });
    }

    /// Record a structural refusal: the credential is listed under `refused`
    /// (not under `skipped`, which makes a push exit non-zero) together with
    /// its dropped items.
    pub fn refuse(
        &mut self,
        label: impl Into<String>,
        tier: impl Into<String>,
        reason: impl Into<String>,
        dropped: Vec<DroppedReason>,
    ) {
        let label = label.into();
        let reason = reason.into();
        self.refused.push(format!("{label}: {reason}"));
        self.outcomes.push(CredentialOutcome {
            label,
            tier: tier.into(),
            status: OutcomeStatus::Refused,
            reason: Some(reason),
            dropped,
        });
    }

    /// Derive an outcome for every entry of the legacy buckets (`sealed`,
    /// `unchanged`, `materialized`, `kept_local`, `skipped`) of a per-item
    /// report, labelled with `tier`. Meant for a report covering ONE credential
    /// so the tier is exact; entries the caller already recorded through
    /// [`BridgeReport::note`] / [`BridgeReport::refuse`] are not duplicated.
    pub fn derive_outcomes(&mut self, tier: &str) {
        let recorded: Vec<String> = self.outcomes.iter().map(|o| o.label.clone()).collect();
        let mut derived = Vec::new();
        for (status, items) in [
            (OutcomeStatus::Synced, &self.sealed),
            (OutcomeStatus::Unchanged, &self.unchanged),
            (OutcomeStatus::Materialized, &self.materialized),
            (OutcomeStatus::Removed, &self.removed),
            (OutcomeStatus::KeptLocal, &self.kept_local),
        ] {
            for label in items {
                if !recorded.contains(label) {
                    derived.push((label.clone(), status, None));
                }
            }
        }
        for skipped in &self.skipped {
            let (label, reason) = match skipped.split_once(": ") {
                Some((label, reason)) => (label.to_string(), Some(reason.to_string())),
                None => (skipped.clone(), None),
            };
            if !recorded.contains(&label) {
                derived.push((label, OutcomeStatus::Skipped, reason));
            }
        }
        for (label, status, reason) in derived {
            self.note(label, tier, status, reason);
        }
    }
}

// =============================================================================
// Device-bound (DBSC) classification
// =============================================================================

/// Upper bound on dropped items recorded for one refusal; the rest are counted.
const MAX_DROPPED_RECORDED: usize = 20;

/// The dropped items that make a cookie jar **device-bound**, or an empty list
/// when it is `Migratable` (or has no cookies at all: nothing to refuse).
///
/// This is the same rule the scan, the import planner and `plan_migration`
/// apply ([`detect_migratability`] with the default [`DeviceBoundPolicy`]:
/// Google and the Microsoft login origin are DBSC default-on, plus any cookie
/// carrying a DBSC / device-bound marker), applied to the cookies of a managed
/// browser profile. A jar is refused as a whole: a bound session cannot
/// authenticate on another host, and shipping the rest of the jar would let the
/// target browser fail in confusing ways instead of asking for a sign-in.
///
/// The cookie values are never copied: the classifier sees empty values.
pub fn device_bound_refusal(
    cookies: impl IntoIterator<Item = (String, String)>,
) -> Vec<DroppedReason> {
    let probe: Vec<SessionCookie> = cookies
        .into_iter()
        .map(|(domain, name)| SessionCookie {
            name,
            value: String::new(),
            domain,
            path: "/".to_string(),
            expires: -1.0,
            secure: true,
            http_only: false,
            same_site: "Lax".to_string(),
        })
        .collect();
    let (verdict, dropped) = detect_migratability(&probe, &[], &DeviceBoundPolicy::default());
    if verdict != Migratability::DeviceBound {
        return Vec::new();
    }
    let total = dropped.len();
    let mut reasons: Vec<DroppedReason> = dropped
        .into_iter()
        .take(MAX_DROPPED_RECORDED)
        .map(|item| DroppedReason {
            kind: item.kind,
            what: item.what,
            reason: item.reason,
        })
        .collect();
    if total > MAX_DROPPED_RECORDED {
        reasons.push(DroppedReason {
            kind: "summary".to_string(),
            what: format!("{} more", total - MAX_DROPPED_RECORDED),
            reason: "further device-bound items omitted from the report".to_string(),
        });
    }
    reasons
}

/// [`device_bound_refusal`] for a registry credential whose payload carries a
/// top-level `cookies` array (a `browser-session` account): reads only each
/// cookie's `domain` and `name`.
pub fn registry_session_refusal(credential: &Value) -> Vec<DroppedReason> {
    let Some(cookies) = credential.get("cookies").and_then(Value::as_array) else {
        return Vec::new();
    };
    device_bound_refusal(cookies.iter().filter_map(|cookie| {
        Some((
            cookie.get("domain")?.as_str()?.to_string(),
            cookie.get("name")?.as_str()?.to_string(),
        ))
    }))
}

/// The one-line reason shown for a device-bound refusal.
pub fn device_bound_reason(dropped: &[DroppedReason]) -> String {
    let first = dropped.first().map(|d| d.what.as_str()).unwrap_or("session");
    format!(
        "device-bound (DBSC) session ({first} and {} more item(s)); it cannot authenticate on \
         another host, so it is never synced. The whole profile is held back even if only one \
         login in it is bound (e.g. an account signed in through Google): sign in again on \
         the target, or use a provider-issued token (`ah credentials mint`)",
        dropped.len().saturating_sub(1)
    )
}

// =============================================================================
// Hard factors: the `ah-factor-credential/v1` object family
// =============================================================================

/// The `format` tag of a sealed hard-factor envelope.
pub const FACTOR_VAULT_PAYLOAD_FORMAT: &str = "ah-factor-credential/v1";

/// The sealed plaintext of an enrolled hard factor (TOTP seed or soft passkey).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FactorVaultPayload {
    /// Always [`FACTOR_VAULT_PAYLOAD_FORMAT`].
    pub format: String,
    /// The account the factor belongs to.
    pub account: String,
    /// The factor, with its decrypted secret.
    pub factor: SyncableFactor,
    /// Freshness mirror read by the sync conflict resolver (`enrolled_at`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_refresh: Option<String>,
}

impl FactorVaultPayload {
    /// Build the envelope for `factor` of `account`.
    pub fn new(account: &str, factor: SyncableFactor) -> Self {
        let last_refresh =
            Some(factor.metadata.enrolled_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
        Self {
            format: FACTOR_VAULT_PAYLOAD_FORMAT.to_string(),
            account: account.to_string(),
            factor,
            last_refresh,
        }
    }

    /// Parse sealed plaintext as a factor envelope; `None` for anything else.
    pub fn parse(plaintext: &[u8]) -> Option<Self> {
        let payload: Self = serde_json::from_slice(plaintext).ok()?;
        (payload.format == FACTOR_VAULT_PAYLOAD_FORMAT).then_some(payload)
    }

    /// Serialize to the bytes that get sealed.
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(self)?)
    }

    /// Same account, label, kind and secret. Verification time and the
    /// freshness mirror are excluded so a re-materialized factor does not look
    /// changed and bump the object version for nothing.
    pub fn same_content(&self, other: &Self) -> bool {
        self.account == other.account
            && self.factor.metadata.label == other.factor.metadata.label
            && self.factor.metadata.kind == other.factor.metadata.kind
            && self.factor.secret == other.factor.secret
    }

    /// The label shown in reports: `<account>/2fa:<label>`.
    pub fn report_label(&self) -> String {
        factor_label(&self.account, &self.factor.metadata.label)
    }

    /// The tier shown in reports: `hard-factor:<kind>`.
    pub fn tier(&self) -> String {
        factor_tier(&self.factor.metadata.kind)
    }
}

/// Factor labels are `[A-Za-z0-9_-]{1,64}`, the rule `VaultTwoFactorStore`
/// enforces before it builds any path.
fn valid_factor_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 64
        && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// The report label of a factor: `<account>/2fa:<label>`.
pub fn factor_label(account: &str, label: &str) -> String {
    format!("{account}/2fa:{label}")
}

/// The report tier of a factor of kind `kind`.
pub fn factor_tier(kind: &str) -> String {
    format!("hard-factor:{kind}")
}

/// The vault object id an enrolled factor is sealed under:
/// `acct/<account>/2fa-<label>` (sanitized like every `acct_` id). Factor labels
/// are `[A-Za-z0-9_-]`, so the id cannot collide with an agent name.
pub fn factor_object_id(account: &str, label: &str) -> String {
    object_id(account, &format!("2fa-{label}"))
}

/// Open the personal object `id` as a factor envelope; `Ok(None)` when it is
/// absent, shared, or another object family.
pub fn open_factor_payload(vault: &mut Vault, id: &str) -> Result<Option<FactorVaultPayload>> {
    let Some(LocalObject::Personal(object)) = vault.read_object(id)? else {
        return Ok(None);
    };
    let plaintext = vault.open_sealed_object(&object).with_context(|| {
        format!("open vault object {id} (is this device enrolled in the same vault?)")
    })?;
    Ok(FactorVaultPayload::parse(&plaintext))
}

/// Seal every syncable enrolled factor into the (unlocked) vault, before a push.
///
/// Hard factors sync by default (`specs/Hard-Credential-Enrollment-and-Transfer.md`
/// section 2.2). Each factor of the device lands in exactly one outcome:
///
/// - sealed or unchanged -- it is (now) in the vault;
/// - skipped -- a `local_only` factor (stays on this device by design), an
///   unreadable factor, or any factor when no `passphrase` is available: the
///   factor store is encrypted under the passphrase itself, so an OS-keystore
///   unlock cannot open it.
pub async fn reconcile_factors_into_vault(
    vault: &mut Vault,
    config: &CredentialsConfig,
    passphrase: Option<&str>,
) -> Result<BridgeReport> {
    let mut report = BridgeReport::default();
    let store = VaultTwoFactorStore::new(config.clone(), passphrase.unwrap_or_default());
    for account in store.accounts_with_factors().await.context("list accounts with factors")? {
        let listed = store.list(&account).await.context("list enrolled factors")?;
        let Some(passphrase) = passphrase else {
            for meta in listed {
                let reason = if meta.local_only {
                    "local-only factor; it stays on this device"
                } else {
                    "the factor store is encrypted under the passphrase and none is available \
                     (pass --passphrase or set AH_VAULT_PASSPHRASE)"
                };
                let label = factor_label(&account, &meta.label);
                report.skipped.push(format!("{label}: {reason}"));
                report.note(
                    label,
                    factor_tier(&meta.kind),
                    OutcomeStatus::Skipped,
                    Some(reason.to_string()),
                );
            }
            continue;
        };
        let store = VaultTwoFactorStore::new(config.clone(), passphrase);
        for meta in listed.iter().filter(|meta| meta.local_only) {
            let label = factor_label(&account, &meta.label);
            let reason = "local-only factor; it stays on this device".to_string();
            report.note(
                label,
                factor_tier(&meta.kind),
                OutcomeStatus::Skipped,
                Some(reason),
            );
        }
        let (factors, unreadable) = store
            .export_for_sync(&account)
            .await
            .with_context(|| format!("read the enrolled factors of {account}"))?;
        for (label, reason) in unreadable {
            let label = factor_label(&account, &label);
            report.skipped.push(format!("{label}: {reason}"));
            report.note(label, "hard-factor", OutcomeStatus::Skipped, Some(reason));
        }
        for factor in factors {
            let payload = FactorVaultPayload::new(&account, factor);
            let (label, tier) = (payload.report_label(), payload.tier());
            let id = factor_object_id(&account, &payload.factor.metadata.label);
            if let Some(existing) = open_factor_payload(vault, &id)? {
                if existing.same_content(&payload) {
                    report.unchanged.push(label.clone());
                    report.note(label, tier, OutcomeStatus::Unchanged, None);
                    continue;
                }
            }
            // The plaintext envelope is wiped as soon as it is sealed.
            let mut plaintext = payload.to_bytes()?;
            let sealed = vault.seal_registry_credential(
                &account,
                &format!("2fa-{}", payload.factor.metadata.label),
                &plaintext,
            );
            plaintext.zeroize();
            sealed.context("seal an enrolled factor into the vault")?;
            report.sealed.push(label.clone());
            report.note(label, tier, OutcomeStatus::Synced, None);
        }
    }
    Ok(report)
}

/// Materialize the pulled factor object `id` into this device's factor store.
///
/// The envelope must belong under the id it was delivered as (a relay cannot
/// plant one account's factor under another's id). An existing local factor
/// with the same label and different content is replaced only when the pulled
/// copy was enrolled later (last writer wins; a tie keeps the local copy). Without a `passphrase` nothing
/// is written (the store is encrypted under it).
pub async fn materialize_factor(
    config: &CredentialsConfig,
    id: &str,
    remote: &FactorVaultPayload,
    passphrase: Option<&str>,
) -> Result<BridgeReport> {
    let mut report = BridgeReport::default();
    let label = remote.report_label();
    let tier = remote.tier();
    let skip = |report: &mut BridgeReport, reason: String| {
        report.skipped.push(format!("{label}: {reason}"));
        report.note(
            label.clone(),
            tier.clone(),
            OutcomeStatus::Skipped,
            Some(reason),
        );
    };
    if factor_object_id(&remote.account, &remote.factor.metadata.label) != id {
        skip(
            &mut report,
            format!("envelope does not map to object id {id}"),
        );
        return Ok(report);
    }
    if let Err(e) = ah_credentials::validation::validate_account_name(&remote.account) {
        skip(&mut report, format!("invalid account name ({e})"));
        return Ok(report);
    }
    // The label and kind come from a relayed object: hold them to the rules
    // enrollment applies before any path is built from them, and skip (never
    // abort the whole pull) on a violation.
    if !valid_factor_label(&remote.factor.metadata.label) {
        skip(&mut report, "invalid factor label".to_string());
        return Ok(report);
    }
    if !matches!(remote.factor.metadata.kind.as_str(), "totp" | "passkey") {
        skip(&mut report, "unknown factor kind".to_string());
        return Ok(report);
    }
    let Some(passphrase) = passphrase else {
        skip(
            &mut report,
            "the factor store is encrypted under the passphrase and none is available".to_string(),
        );
        return Ok(report);
    };
    let store = VaultTwoFactorStore::new(config.clone(), passphrase);
    let local_meta = match store.metadata(&remote.account, &remote.factor.metadata.label).await {
        Ok(meta) => meta,
        Err(_) => {
            skip(
                &mut report,
                "the local factor metadata is unreadable; not replaced".to_string(),
            );
            return Ok(report);
        }
    };
    if let Some(local_meta) = local_meta {
        if local_meta.local_only {
            skip(
                &mut report,
                "a local-only factor with this label exists; not replaced".to_string(),
            );
            return Ok(report);
        }
        // An existing factor that cannot be opened (wrong passphrase, damaged
        // file) is never silently overwritten.
        let Ok(secret) = store.open_secret(&remote.account, &remote.factor.metadata.label).await
        else {
            skip(
                &mut report,
                "the local factor cannot be opened with this passphrase; not replaced".to_string(),
            );
            return Ok(report);
        };
        if secret == remote.factor.secret {
            report.unchanged.push(label.clone());
            report.note(label, tier, OutcomeStatus::Unchanged, None);
            return Ok(report);
        }
        // Last writer wins by enrollment time; a tie keeps the local copy.
        if local_meta.enrolled_at >= remote.factor.metadata.enrolled_at {
            report.kept_local.push(label.clone());
            report.note(label, tier, OutcomeStatus::KeptLocal, None);
            return Ok(report);
        }
    }
    store
        .import_synced(&remote.account, &remote.factor)
        .await
        .with_context(|| format!("store the pulled factor {label}"))?;
    report.materialized.push(label.clone());
    report.note(label, tier, OutcomeStatus::Materialized, None);
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn jar(cookies: &[(&str, &str)]) -> Vec<(String, String)> {
        cookies.iter().map(|(d, n)| (d.to_string(), n.to_string())).collect()
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_provider_only_jar_is_not_device_bound() {
        assert!(device_bound_refusal(jar(&[(".claude.ai", "sessionKey")])).is_empty());
        assert!(device_bound_refusal(Vec::new()).is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn google_and_microsoft_hosts_are_device_bound() {
        for domain in [
            ".google.com",
            "accounts.google.com",
            "login.microsoftonline.com",
        ] {
            let dropped = device_bound_refusal(jar(&[(domain, "session")]));
            assert!(!dropped.is_empty(), "{domain} must be refused");
            assert!(dropped.iter().all(|d| d.reason.contains("device-bound")));
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_dbsc_marker_cookie_makes_any_host_device_bound() {
        let dropped = device_bound_refusal(jar(&[
            (".example.test", "sid"),
            (".example.test", "__Secure-1PSIDTS-DBSC"),
        ]));
        assert_eq!(dropped.len(), 1);
        assert_eq!(dropped[0].what, "__Secure-1PSIDTS-DBSC");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_huge_refusal_is_capped_with_a_summary() {
        let cookies: Vec<(String, String)> =
            (0..50).map(|i| (".google.com".to_string(), format!("c{i}"))).collect();
        let dropped = device_bound_refusal(cookies);
        assert_eq!(dropped.len(), MAX_DROPPED_RECORDED + 1);
        assert_eq!(dropped.last().map(|d| d.kind.as_str()), Some("summary"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn registry_session_refusal_reads_only_domain_and_name() {
        let credential = serde_json::json!({
            "cookies": [{"domain": ".google.com", "name": "SID", "value": "fixture-not-a-secret"}]
        });
        let dropped = registry_session_refusal(&credential);
        assert!(!dropped.is_empty());
        assert!(
            !serde_json::to_string(&dropped).unwrap().contains("fixture-not-a-secret"),
            "a dropped item must never carry a cookie value"
        );
        assert!(registry_session_refusal(&serde_json::json!({"token": "x"})).is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn derive_outcomes_covers_every_bucket_once() {
        let mut report = BridgeReport::default();
        report.sealed.push("a/claude".to_string());
        report.unchanged.push("b/claude".to_string());
        report
            .skipped
            .push("c/codex: rotating OAuth credential not yet opted into sync".to_string());
        report.refuse(
            "d/browser-profile",
            "browser-session",
            "device-bound",
            Vec::new(),
        );
        report.derive_outcomes("long-lived-issued-token");
        let by_label: BTreeMap<_, _> =
            report.outcomes.iter().map(|o| (o.label.clone(), o.status)).collect();
        assert_eq!(by_label["a/claude"], OutcomeStatus::Synced);
        assert_eq!(by_label["b/claude"], OutcomeStatus::Unchanged);
        assert_eq!(by_label["c/codex"], OutcomeStatus::Skipped);
        assert_eq!(by_label["d/browser-profile"], OutcomeStatus::Refused);
        assert_eq!(report.outcomes.len(), 4, "a refusal is not derived twice");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_factor_envelope_round_trips_and_ignores_other_objects() {
        let factor = SyncableFactor {
            metadata: ah_credentials::two_factor::FactorMetadata {
                kind: "totp".to_string(),
                label: "main".to_string(),
                enrolled_at: chrono::Utc::now(),
                credential_id: None,
                public_key_sec1: None,
                rp_id: None,
                origin: None,
                local_only: false,
                verified_at: None,
            },
            secret: serde_json::json!({"factor": "totp", "seed_base32": "JBSWY3DPEHPK3PXP"}),
        };
        let payload = FactorVaultPayload::new("alice", factor);
        let parsed = FactorVaultPayload::parse(&payload.to_bytes().unwrap()).expect("parse");
        assert!(parsed.same_content(&payload));
        assert!(FactorVaultPayload::parse(br#"{"format":"ah-registry-credential/v1"}"#).is_none());
        assert_eq!(factor_object_id("alice", "main"), "acct_alice_2fa-main");
        assert!(!format!("{payload:?}").contains("JBSWY3DPEHPK3PXP"));
    }

    // ---- pull-side factor safety (hostile / conflicting objects) -------------
    //
    // No mocks: a real VaultTwoFactorStore on a temp directory; the envelopes
    // are invented, as a hostile relay or an older device could deliver them.

    fn totp_factor(label: &str, seed: &str, age_secs: i64) -> SyncableFactor {
        SyncableFactor {
            metadata: ah_credentials::two_factor::FactorMetadata {
                kind: "totp".to_string(),
                label: label.to_string(),
                enrolled_at: chrono::Utc::now() - chrono::Duration::seconds(age_secs),
                credential_id: None,
                public_key_sec1: None,
                rp_id: None,
                origin: None,
                local_only: false,
                verified_at: None,
            },
            secret: serde_json::json!({"factor": "totp", "seed_base32": seed}),
        }
    }

    fn temp_config() -> (tempfile::TempDir, CredentialsConfig) {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = CredentialsConfig {
            storage_path: Some(dir.path().to_path_buf()),
            ..CredentialsConfig::default()
        };
        (dir, config)
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_hostile_label_or_account_is_skipped_and_writes_nothing() {
        let (dir, config) = temp_config();
        for (account, label) in [("alice", "../../evil"), ("alice", "a/b"), ("../x", "main")] {
            let payload = FactorVaultPayload::new(account, totp_factor(label, "AAAA", 0));
            // Deliver it under the id the envelope maps to, so only the label /
            // account validation can stop it.
            let id = factor_object_id(account, label);
            let report = materialize_factor(&config, &id, &payload, Some("pw")).await.unwrap();
            assert_eq!(report.outcomes.len(), 1, "{account}/{label}");
            assert_eq!(
                report.outcomes[0].status,
                OutcomeStatus::Skipped,
                "{account}/{label}"
            );
            assert!(report.materialized.is_empty());
        }
        let written: Vec<_> = walk(dir.path());
        assert!(written.is_empty(), "nothing may be written: {written:?}");
    }

    fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
        let mut out = Vec::new();
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                out.extend(walk(&path));
            } else {
                out.push(path);
            }
        }
        out
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_envelope_under_the_wrong_object_id_is_skipped() {
        let (_dir, config) = temp_config();
        let payload = FactorVaultPayload::new("alice", totp_factor("main", "AAAA", 0));
        let report = materialize_factor(&config, "acct_bob_2fa-main", &payload, Some("pw"))
            .await
            .unwrap();
        assert_eq!(report.outcomes[0].status, OutcomeStatus::Skipped);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_pulled_factor_never_silently_replaces_a_local_one() {
        let (_dir, config) = temp_config();
        let store = VaultTwoFactorStore::new(config.clone(), "pw");
        store.enroll_totp("alice", "main", "JBSWY3DPEHPK3PXP").await.unwrap();
        store
            .enroll_local_secret(
                "alice",
                "imap",
                "imap-app-password",
                &serde_json::json!({"p": "x"}),
            )
            .await
            .unwrap();
        let id = factor_object_id("alice", "main");

        // Older remote copy with a different seed: the local one is kept.
        let older = FactorVaultPayload::new("alice", totp_factor("main", "OLDSEEDOLDSEED22", 3600));
        let report = materialize_factor(&config, &id, &older, Some("pw")).await.unwrap();
        assert_eq!(report.outcomes[0].status, OutcomeStatus::KeptLocal);
        assert_eq!(
            store.open_secret("alice", "main").await.unwrap()["seed_base32"],
            "JBSWY3DPEHPK3PXP"
        );

        // Identical content is idempotent.
        let same = FactorVaultPayload::new("alice", totp_factor("main", "JBSWY3DPEHPK3PXP", -60));
        let report = materialize_factor(&config, &id, &same, Some("pw")).await.unwrap();
        assert_eq!(report.outcomes[0].status, OutcomeStatus::Unchanged);

        // A wrong passphrase cannot open the local factor: it is not overwritten.
        let newer = FactorVaultPayload::new("alice", totp_factor("main", "NEWSEEDNEWSEED22", -60));
        let report = materialize_factor(&config, &id, &newer, Some("other")).await.unwrap();
        assert_eq!(report.outcomes[0].status, OutcomeStatus::Skipped);
        assert_eq!(
            store.open_secret("alice", "main").await.unwrap()["seed_base32"],
            "JBSWY3DPEHPK3PXP"
        );

        // A local-only factor with the same label is never replaced.
        let imap = FactorVaultPayload::new("alice", totp_factor("imap", "NEWSEEDNEWSEED22", -60));
        let report = materialize_factor(
            &config,
            &factor_object_id("alice", "imap"),
            &imap,
            Some("pw"),
        )
        .await
        .unwrap();
        assert_eq!(report.outcomes[0].status, OutcomeStatus::Skipped);
        assert_eq!(store.open_secret("alice", "imap").await.unwrap()["p"], "x");

        // A genuinely newer copy replaces it, and without a passphrase nothing is written.
        let report = materialize_factor(&config, &id, &newer, None).await.unwrap();
        assert_eq!(report.outcomes[0].status, OutcomeStatus::Skipped);
        let report = materialize_factor(&config, &id, &newer, Some("pw")).await.unwrap();
        assert_eq!(report.outcomes[0].status, OutcomeStatus::Materialized);
        assert_eq!(
            store.open_secret("alice", "main").await.unwrap()["seed_base32"],
            "NEWSEEDNEWSEED22"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn push_side_export_leaves_local_only_out_and_reports_carry_no_secret() {
        let (_dir, config) = temp_config();
        let store = VaultTwoFactorStore::new(config.clone(), "pw");
        store.enroll_totp("alice", "main", "JBSWY3DPEHPK3PXP").await.unwrap();
        store
            .enroll_local_secret(
                "alice",
                "imap",
                "imap-app-password",
                &serde_json::json!({"p": "x"}),
            )
            .await
            .unwrap();
        let (factors, unreadable) = store.export_for_sync("alice").await.unwrap();
        assert!(unreadable.is_empty());
        assert_eq!(factors.len(), 1);
        assert_eq!(factors[0].metadata.label, "main");
        assert!(!format!("{factors:?}").contains("JBSWY3DPEHPK3PXP"));
    }
}
