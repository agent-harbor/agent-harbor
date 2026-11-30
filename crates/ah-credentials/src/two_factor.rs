// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unattended-authentication factors + the autonomy dial (Credential-Automation
//! **M3**).
//!
//! This module wires the already-built [`ah_authenticator`] primitives (RFC 6238
//! TOTP, the ES256 soft-token WebAuthn signer, the mandatory 2FA-secret
//! decryption audit, and policy-driven provider selection) into the M2
//! login-driver, and adds the two pieces the authenticator crate deliberately
//! left out:
//!
//! 1. A **vault-backed, cross-executor factor store** ([`VaultTwoFactorStore`]).
//!    The authenticator crate's [`ah_authenticator::TwoFactorSeedStore`] is
//!    in-memory; here the sealed factor lives on disk as a **shared** vault
//!    object (one fleet-wide path, identical for every executor — exactly the
//!    property `store_shared_setup_token` gives the setup-token), sealed with
//!    AES-256-GCM at rest, so a factor enrolled on executor A decrypts and solves
//!    a challenge unattended on executor B. Every decryption emits an
//!    [`ah_authenticator::AuditEvent`] through the existing audit-sink seam.
//!
//! 2. An **autonomy policy** ([`AutonomyPolicy`]) — per-account and fleet-wide —
//!    that refuses to use a factor above the account's granted level and instead
//!    raises a durable [`LoginRequest`] (human fallback).
//!
//! The AH-managed **login passkey** centerpiece is minted with the existing
//! [`ah_authenticator::SoftTokenCredential`]: the private key is sealed here
//! ([`VaultTwoFactorStore::enroll_passkey`]) and the public key is registered on
//! the provider; the driven browser then satisfies the provider's WebAuthn login
//! unattended via a CDP virtual authenticator (see the M3 Playwright spec).
//!
//! The soft-passkey PRIVATE key is only ever held in memory inside a
//! [`zeroize::Zeroizing`] buffer and sealed ciphertext on disk — never logged and
//! never written in cleartext.

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use zeroize::Zeroizing;

use ah_authenticator::{
    AuditEvent, AuditSink, AuthenticatorRegistry, AuthenticatorService, FactorChallenge,
    FactorKind, FactorProvenance, FactorResponse, NullAuditSink, SoftTokenAssertionSigner,
    SoftTokenCredential, TotpParams, TotpVaultAuthenticator, TrustLevel, TwoFactorSeedStore,
    WebAuthnVaultAuthenticator,
};
use ah_vault_crypto::SymmetricKey;

/// Re-exported so downstream crates (e.g. the CLI) can mint an AH-managed login
/// passkey without taking a direct dependency on `ah-authenticator`.
pub use ah_authenticator::SoftTokenCredential as ManagedPasskeyCredential;

use crate::config::CredentialsConfig;
use crate::crypto::{decrypt_credential_data, encrypt_credential_data};
use crate::error::{Error, Result};
use crate::login_driver::{ChallengeHook, LoginChallenge};

// ---------------------------------------------------------------------------
// Autonomy dial
// ---------------------------------------------------------------------------

/// How unattended an account's logins may be — the "autonomy dial" the user (or
/// org) sets per account or fleet-wide, trading convenience for granted trust
/// (`specs/Credential-Automation.md` § "the autonomy dial").
///
/// Serialized kebab-case; the snake_case spelling of the REST contract's
/// `LoginAutonomy` (`stored_factors`) is accepted on input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AutonomyLevel {
    /// Satisfy nothing unattended — raise a `LoginRequest` for every factor.
    #[serde(alias = "human_always")]
    HumanAlways,
    /// AH may use stored factors: a TOTP seed or a WebAuthn soft-passkey.
    #[serde(alias = "stored_factors")]
    StoredFactors,
    /// Additionally, AH may consume a scoped email OTP / magic link (M4).
    #[serde(alias = "plus_email")]
    PlusEmail,
    /// Additionally, AH may consume an SMS OTP on an AH-controlled number.
    #[serde(alias = "plus_sms")]
    PlusSms,
}

impl AutonomyLevel {
    /// The minimum autonomy level an account must be at for AH to satisfy a
    /// factor of `kind` unattended.
    pub fn required_for(kind: FactorKind) -> AutonomyLevel {
        match kind {
            // Stored software factors (seed / soft-passkey / backup code).
            FactorKind::Totp | FactorKind::WebAuthn | FactorKind::RecoveryCode => {
                AutonomyLevel::StoredFactors
            }
            // Out-of-band factors climb the dial.
            FactorKind::Sms => AutonomyLevel::PlusSms,
            FactorKind::PushApproval => AutonomyLevel::PlusSms,
        }
    }
}

/// A durable request for a human to complete an interactive login step AH is not
/// permitted (or able) to do unattended — the human-fallback record the autonomy
/// policy raises.
///
/// This is the in-crate durable record; binding it to the platform's
/// `LoginRequest` REST resource / `audit_events` table is a later-milestone
/// concern (the platform submodule is out of scope for M3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginRequest {
    /// Unique id for correlation.
    pub id: Uuid,
    /// The account the login is for.
    pub account: String,
    /// The factor kind that triggered the escalation.
    pub factor: FactorKind,
    /// A non-secret, human-readable reason.
    pub reason: String,
    /// When it was raised.
    pub at: DateTime<Utc>,
}

impl LoginRequest {
    /// Build a request escalating `kind` for `account` with `reason`.
    pub fn new(account: impl Into<String>, factor: FactorKind, reason: impl Into<String>) -> Self {
        Self {
            id: Uuid::now_v7(),
            account: account.into(),
            factor,
            reason: reason.into(),
            at: Utc::now(),
        }
    }
}

/// Sink durable [`LoginRequest`]s are raised to. Production routes these through
/// the Interactive-Login-Requests surface; tests use [`RecordingLoginRequestSink`].
pub trait LoginRequestSink: Send + Sync {
    /// Raise one durable login request.
    fn raise(&self, request: LoginRequest);
}

/// An in-memory recording sink for tests.
#[derive(Debug, Default)]
pub struct RecordingLoginRequestSink {
    requests: std::sync::Mutex<Vec<LoginRequest>>,
}

impl RecordingLoginRequestSink {
    /// A fresh empty sink.
    pub fn new() -> Self {
        Self::default()
    }

    /// Snapshot of the raised requests, in order.
    pub fn requests(&self) -> Vec<LoginRequest> {
        self.requests.lock().expect("login-request sink poisoned").clone()
    }

    /// How many requests have been raised.
    pub fn len(&self) -> usize {
        self.requests.lock().expect("login-request sink poisoned").len()
    }

    /// Whether no requests have been raised.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl LoginRequestSink for RecordingLoginRequestSink {
    fn raise(&self, request: LoginRequest) {
        self.requests.lock().expect("login-request sink poisoned").push(request);
    }
}

/// The per-account + fleet-wide autonomy policy.
#[derive(Debug, Clone)]
pub struct AutonomyPolicy {
    fleet_default: AutonomyLevel,
    per_account: std::collections::HashMap<String, AutonomyLevel>,
}

impl AutonomyPolicy {
    /// A policy whose fleet-wide default is `fleet_default`.
    pub fn new(fleet_default: AutonomyLevel) -> Self {
        Self {
            fleet_default,
            per_account: std::collections::HashMap::new(),
        }
    }

    /// Set a per-account override.
    pub fn set_account(&mut self, account: impl Into<String>, level: AutonomyLevel) -> &mut Self {
        self.per_account.insert(account.into(), level);
        self
    }

    /// The effective level for `account` (its override, else the fleet default).
    pub fn level_for(&self, account: &str) -> AutonomyLevel {
        self.per_account.get(account).copied().unwrap_or(self.fleet_default)
    }

    /// Whether AH may satisfy a factor of `kind` for `account` unattended.
    pub fn permits(&self, account: &str, kind: FactorKind) -> bool {
        let level = self.level_for(account);
        level != AutonomyLevel::HumanAlways && level >= AutonomyLevel::required_for(kind)
    }
}

impl Default for AutonomyPolicy {
    /// The safe default: stored factors are allowed fleet-wide (the "high
    /// durability" row); out-of-band factors still escalate.
    fn default() -> Self {
        Self::new(AutonomyLevel::StoredFactors)
    }
}

// ---------------------------------------------------------------------------
// Vault-backed factor store (SecretTier::TwoFactor, shared across executors)
// ---------------------------------------------------------------------------

/// Non-secret metadata about an enrolled factor, stored in a sidecar next to the
/// sealed secret so `list` never decrypts a seed and `add-passkey` can print the
/// public key.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FactorMetadata {
    /// The factor kind (`"totp"` / `"passkey"`).
    pub kind: String,
    /// The enrollment label (also the file stem).
    pub label: String,
    /// When it was enrolled.
    pub enrolled_at: DateTime<Utc>,
    /// For a passkey: the credential id (base64url) registered on the provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_id: Option<String>,
    /// For a passkey: the SEC1 public key (base64url) the user registers on the
    /// provider account. Non-secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_key_sec1: Option<String>,
    /// For a passkey: the relying-party id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rp_id: Option<String>,
    /// For a passkey: the origin bound into clientDataJSON.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    /// Whether the factor stays on this machine: a sync, export or transfer
    /// of the account's factors must skip it (the IMAP app password of the
    /// IMAP-read fallback, operator decision 8 of
    /// `specs/Email-Login-Link-Forwarding.md` § 6).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub local_only: bool,
    /// When the channel the factor serves passed its verification (the
    /// IMAP-read fallback's positive probe); `None` until then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_at: Option<DateTime<Utc>>,
}

/// One enrolled factor in the form that crosses a sync: its non-secret
/// metadata plus the decrypted secret payload (a TOTP seed or a passkey private
/// key). Only ever held in memory between decryption and sealing; the `Debug`
/// output omits the secret.
#[derive(Clone, Serialize, Deserialize)]
pub struct SyncableFactor {
    /// The sidecar metadata (kind, label, public parts).
    pub metadata: FactorMetadata,
    /// The decrypted factor payload (`{"factor": "totp", "seed_base32": ..}` or
    /// the passkey document).
    pub secret: Value,
}

impl std::fmt::Debug for SyncableFactor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SyncableFactor")
            .field("metadata", &self.metadata)
            .field("secret", &"[REDACTED]")
            .finish()
    }
}

/// An [`AuditSink`] that writes each event to the `ah_audit` tracing target, the
/// same stream the server's authentication audit uses. The CLI has no database
/// to append to, so this is its production sink: a 2FA decryption is never
/// silent.
#[derive(Debug, Default, Clone, Copy)]
pub struct TracingAuditSink;

impl AuditSink for TracingAuditSink {
    fn record(&self, event: AuditEvent) {
        tracing::info!(
            target: "ah_audit",
            event = %event.action,
            provider = %event.provider,
            kind = ?event.kind,
            account = %event.account,
            response_id = %event.response_id,
            "two-factor secret decrypted"
        );
    }
}

/// A vault-backed store of 2FA factors sealed under `SecretTier::TwoFactor`.
///
/// Each factor is a **shared** vault object at
/// `keys/{account}/two-factor/{label}.enc` — the same path for every executor, so
/// an account enrolled once solves unattended on any executor (the sync
/// property). The bytes are genuine AES-256-GCM ciphertext under the fleet
/// passphrase; a `.meta.json` sidecar holds only non-secret metadata.
pub struct VaultTwoFactorStore {
    config: CredentialsConfig,
    passphrase: String,
}

impl VaultTwoFactorStore {
    /// Open the store for a fleet vault sealed under `passphrase`.
    pub fn new(config: CredentialsConfig, passphrase: impl Into<String>) -> Self {
        Self {
            config,
            passphrase: passphrase.into(),
        }
    }

    fn factor_dir(&self, account: &str) -> Result<PathBuf> {
        crate::validation::validate_account_name(account)?;
        Ok(self.config.keys_dir()?.join(account).join("two-factor"))
    }

    fn sealed_path(&self, account: &str, label: &str) -> Result<PathBuf> {
        validate_label(label)?;
        Ok(self.factor_dir(account)?.join(format!("{label}.enc")))
    }

    fn meta_path(&self, account: &str, label: &str) -> Result<PathBuf> {
        validate_label(label)?;
        Ok(self.factor_dir(account)?.join(format!("{label}.meta.json")))
    }

    async fn write_private(path: &std::path::Path, bytes: &[u8]) -> Result<()> {
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
            set_dir_permissions(parent).await?;
        }
        tokio::fs::write(path, bytes).await?;
        set_file_permissions(path).await?;
        Ok(())
    }

    /// Enroll a TOTP seed (Base32) for `account` under `label`, sealing it as a
    /// shared vault object. The seed is validated by a trial RFC 6238 decode.
    pub async fn enroll_totp(
        &self,
        account: &str,
        label: &str,
        seed_base32: &str,
    ) -> Result<PathBuf> {
        // Validate the seed by attempting an in-memory enroll (Base32 decode).
        let probe = TwoFactorSeedStore::new(SymmetricKey::generate());
        probe
            .enroll_base32("probe", seed_base32)
            .map_err(|e| Error::LoginFlow(format!("invalid TOTP seed: {e}")))?;

        let sealed = encrypt_credential_data(
            &json!({ "factor": "totp", "seed_base32": seed_base32 }),
            &self.passphrase,
            None,
        )?;
        let path = self.sealed_path(account, label)?;
        Self::write_private(&path, &sealed).await?;

        let meta = FactorMetadata {
            kind: "totp".to_string(),
            label: label.to_string(),
            enrolled_at: Utc::now(),
            credential_id: None,
            public_key_sec1: None,
            rp_id: None,
            origin: None,
            local_only: false,
            verified_at: None,
        };
        self.write_metadata(account, label, &meta).await?;
        Ok(path)
    }

    /// Enroll a soft-passkey for `account` under `label`: seal the PRIVATE key and
    /// record the (non-secret) public key + credential id in metadata for
    /// provider registration. The private key never touches disk in cleartext.
    pub async fn enroll_passkey(
        &self,
        account: &str,
        label: &str,
        credential: &SoftTokenCredential,
        credential_id: &[u8],
        rp_id: &str,
        origin: &str,
    ) -> Result<PathBuf> {
        let private_b64 = data_encoding::BASE64URL_NOPAD.encode(&credential.private_key_pkcs8_der);
        let public_b64 = data_encoding::BASE64URL_NOPAD.encode(&credential.public_key_sec1);
        let credential_id_b64 = data_encoding::BASE64URL_NOPAD.encode(credential_id);

        let sealed = encrypt_credential_data(
            &json!({
                "factor": "passkey",
                "private_key_pkcs8": private_b64,
                "public_key_sec1": public_b64,
                "credential_id": credential_id_b64,
                "rp_id": rp_id,
                "origin": origin,
            }),
            &self.passphrase,
            None,
        )?;
        let path = self.sealed_path(account, label)?;
        Self::write_private(&path, &sealed).await?;

        let meta = FactorMetadata {
            kind: "passkey".to_string(),
            label: label.to_string(),
            enrolled_at: Utc::now(),
            credential_id: Some(credential_id_b64),
            public_key_sec1: Some(public_b64),
            rp_id: Some(rp_id.to_string()),
            origin: Some(origin.to_string()),
            local_only: false,
            verified_at: None,
        };
        self.write_metadata(account, label, &meta).await?;
        Ok(path)
    }

    async fn write_metadata(
        &self,
        account: &str,
        label: &str,
        meta: &FactorMetadata,
    ) -> Result<()> {
        let path = self.meta_path(account, label)?;
        let bytes = serde_json::to_vec_pretty(meta)?;
        Self::write_private(&path, &bytes).await
    }

    /// List the enrolled factors' non-secret metadata for `account` (no secret is
    /// decrypted).
    pub async fn list(&self, account: &str) -> Result<Vec<FactorMetadata>> {
        let dir = self.factor_dir(account)?;
        let mut out = Vec::new();
        let mut rd = match tokio::fs::read_dir(&dir).await {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(Error::Io(e)),
        };
        while let Some(entry) = rd.next_entry().await? {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if let Some(stem) = name.strip_suffix(".meta.json") {
                let bytes = tokio::fs::read(entry.path()).await?;
                if let Ok(meta) = serde_json::from_slice::<FactorMetadata>(&bytes) {
                    out.push(meta);
                } else {
                    // Corrupt sidecar: surface the label without trusting fields.
                    out.push(FactorMetadata {
                        kind: "unknown".to_string(),
                        label: stem.to_string(),
                        enrolled_at: Utc::now(),
                        credential_id: None,
                        public_key_sec1: None,
                        rp_id: None,
                        origin: None,
                        local_only: false,
                        verified_at: None,
                    });
                }
            }
        }
        out.sort_by(|a, b| a.label.cmp(&b.label));
        Ok(out)
    }

    /// Remove an enrolled factor (both the sealed secret and its sidecar).
    ///
    /// Report success only after unlinking the sealed capability. If revocation
    /// fails, preserve its metadata and return the error so callers never claim
    /// that a still-usable factor has been removed. A missing factor is harmless.
    pub async fn remove(&self, account: &str, label: &str) -> Result<bool> {
        let sealed = self.sealed_path(account, label)?;
        let meta = self.meta_path(account, label)?;
        let removed = match tokio::fs::remove_file(&sealed).await {
            Ok(()) => true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => return Err(Error::Io(error)),
        };
        match tokio::fs::remove_file(&meta).await {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(Error::Io(error)),
        }
        Ok(removed)
    }

    /// Seal `payload` as a **local-only** factor of `account` under `label`
    /// (kind `kind`): stored like the other factors, under the passphrase,
    /// with `local_only` set in its metadata so nothing that moves an
    /// account's factors to another machine carries it. Replaces a factor
    /// with the same label; a re-enrollment is unverified again.
    pub async fn enroll_local_secret(
        &self,
        account: &str,
        label: &str,
        kind: &str,
        payload: &Value,
    ) -> Result<PathBuf> {
        let sealed = encrypt_credential_data(payload, &self.passphrase, None)?;
        let path = self.sealed_path(account, label)?;
        Self::write_private(&path, &sealed).await?;
        let meta = FactorMetadata {
            kind: kind.to_string(),
            label: label.to_string(),
            enrolled_at: Utc::now(),
            credential_id: None,
            public_key_sec1: None,
            rp_id: None,
            origin: None,
            local_only: true,
            verified_at: None,
        };
        self.write_metadata(account, label, &meta).await?;
        Ok(path)
    }

    /// The metadata of `account`'s factor `label`, or `None` when none is
    /// enrolled (no secret is decrypted).
    pub async fn metadata(&self, account: &str, label: &str) -> Result<Option<FactorMetadata>> {
        let path = self.meta_path(account, label)?;
        match tokio::fs::read(&path).await {
            Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(Error::Io(e)),
        }
    }

    /// Record that the channel `account`'s factor `label` serves passed its
    /// verification at `at`. Refused when no such factor is enrolled.
    pub async fn mark_verified(&self, account: &str, label: &str, at: DateTime<Utc>) -> Result<()> {
        let mut meta = self.metadata(account, label).await?.ok_or_else(|| {
            Error::AccountNotFound(format!(
                "no factor {label:?} enrolled for account {account:?}"
            ))
        })?;
        meta.verified_at = Some(at);
        self.write_metadata(account, label, &meta).await
    }

    /// Decrypt `account`'s factor `label` for a caller that uses it itself
    /// (the IMAP-read fallback's app password). The caller audits the use
    /// and wipes what it keeps.
    pub async fn open_secret(&self, account: &str, label: &str) -> Result<Value> {
        self.decrypt_payload(account, label).await
    }

    /// Read + decrypt the sealed factor payload. THE single decryption point for a
    /// stored factor.
    async fn decrypt_payload(&self, account: &str, label: &str) -> Result<Value> {
        let path = self.sealed_path(account, label)?;
        // A vault passphrase change interrupted by a process is finished or
        // rolled back before a factor is opened (CRED-AREQ12).
        crate::passphrase_change::recover_interrupted_change(&self.config)?;
        let bytes = match tokio::fs::read(&path).await {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(Error::AccountNotFound(format!(
                    "no 2FA factor {label:?} enrolled for account {account:?}"
                )));
            }
            Err(e) => return Err(Error::Io(e)),
        };
        decrypt_credential_data(&bytes, &self.passphrase)
    }

    /// The accounts that have at least one enrolled factor directory, sorted.
    ///
    /// Lets a sync pass discover factors without a registry entry (a factor can
    /// be enrolled for an account whose credential lives elsewhere). Directory
    /// names that are not valid account names are ignored, never followed.
    pub async fn accounts_with_factors(&self) -> Result<Vec<String>> {
        let keys = self.config.keys_dir()?;
        let mut rd = match tokio::fs::read_dir(&keys).await {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(Error::Io(e)),
        };
        let mut accounts = Vec::new();
        while let Some(entry) = rd.next_entry().await? {
            let name = entry.file_name().to_string_lossy().into_owned();
            if crate::validation::validate_account_name(&name).is_ok()
                && entry.path().join("two-factor").is_dir()
            {
                accounts.push(name);
            }
        }
        accounts.sort();
        Ok(accounts)
    }

    /// Decrypt every **syncable** factor of `account` for sealing into the
    /// vault (`ah credentials push`).
    ///
    /// A `local_only` factor (the IMAP app password) is never returned, and a
    /// factor that cannot be read is reported in the second element of the
    /// result (label plus reason, no secret) instead of being sent. Each
    /// decryption is audited through [`TracingAuditSink`], the mandatory
    /// 2FA-secret-decryption audit
    /// (`specs/Hard-Credential-Enrollment-and-Transfer.md` section 2.6).
    pub async fn export_for_sync(
        &self,
        account: &str,
    ) -> Result<(Vec<SyncableFactor>, Vec<(String, String)>)> {
        let mut factors = Vec::new();
        let mut unreadable = Vec::new();
        for meta in self.list(account).await? {
            if meta.local_only {
                continue;
            }
            if meta.kind == "unknown" {
                unreadable.push((meta.label, "its metadata sidecar is unreadable".to_string()));
                continue;
            }
            let secret = match self.decrypt_payload(account, &meta.label).await {
                Ok(secret) => secret,
                Err(e) => {
                    unreadable.push((meta.label, format!("cannot decrypt it ({e})")));
                    continue;
                }
            };
            let kind = match meta.kind.as_str() {
                "passkey" => FactorKind::WebAuthn,
                _ => FactorKind::Totp,
            };
            TracingAuditSink.record(AuditEvent::secret_decrypted(
                "vault-two-factor-sync",
                kind,
                account,
                Uuid::now_v7(),
            ));
            factors.push(SyncableFactor {
                metadata: meta,
                secret,
            });
        }
        Ok((factors, unreadable))
    }

    /// Store a factor that arrived through vault sync as `account`'s factor
    /// `factor.metadata.label`, re-encrypted under this device's passphrase.
    ///
    /// The factor is never `local_only` (such factors are not exported), and an
    /// existing factor with the same label is replaced.
    pub async fn import_synced(&self, account: &str, factor: &SyncableFactor) -> Result<()> {
        let label = &factor.metadata.label;
        let sealed = encrypt_credential_data(&factor.secret, &self.passphrase, None)?;
        let path = self.sealed_path(account, label)?;
        Self::write_private(&path, &sealed).await?;
        let mut meta = factor.metadata.clone();
        meta.local_only = false;
        self.write_metadata(account, label, &meta).await
    }

    /// Build a policy-checked, audited authenticator that solves the enrolled
    /// factor `label` for `account`, routing the decryption audit through
    /// `audit`. The returned provider reads + decrypts the sealed factor at
    /// `satisfy` time (auditing the read) and reuses the [`ah_authenticator`]
    /// crypto to produce the response.
    pub fn authenticator(
        &self,
        account: &str,
        label: &str,
        audit: Arc<dyn AuditSink>,
    ) -> VaultFactorAuthenticator {
        VaultFactorAuthenticator {
            config: self.config.clone(),
            passphrase: self.passphrase.clone(),
            account: account.to_string(),
            label: label.to_string(),
            audit,
            capabilities: vec![FactorKind::Totp, FactorKind::WebAuthn],
        }
    }
}

/// An [`AuthenticatorService`] backed by a single enrolled [`VaultTwoFactorStore`]
/// factor. On `satisfy` it decrypts the sealed factor (auditing the read), then
/// reuses the `ah_authenticator` primitives (RFC 6238 TOTP or the ES256
/// soft-token signer) to produce the response — never reimplementing crypto.
pub struct VaultFactorAuthenticator {
    config: CredentialsConfig,
    passphrase: String,
    account: String,
    label: String,
    audit: Arc<dyn AuditSink>,
    capabilities: Vec<FactorKind>,
}

impl VaultFactorAuthenticator {
    async fn payload(&self, requested_kind: FactorKind, response_id: Uuid) -> Result<Value> {
        let store = VaultTwoFactorStore::new(self.config.clone(), self.passphrase.clone());
        let payload = store.decrypt_payload(&self.account, &self.label).await?;
        // Audit the read before any fallible payload processing: a type mismatch
        // or malformed key still exposed the plaintext to this process. Use the
        // sealed factor's kind so a mismatched request cannot mislabel the read.
        let kind = match payload["factor"].as_str() {
            Some("totp") => FactorKind::Totp,
            Some("passkey") => FactorKind::WebAuthn,
            _ => requested_kind,
        };
        self.emit_audit(kind, response_id);
        Ok(payload)
    }

    fn emit_audit(&self, kind: FactorKind, response_id: Uuid) {
        // THE mandatory audit for a 2FA-secret decryption, via the existing seam.
        self.audit.record(AuditEvent::secret_decrypted(
            "vault-two-factor",
            kind,
            &self.account,
            response_id,
        ));
    }

    async fn satisfy_totp(&self, challenge: &FactorChallenge) -> Result<FactorResponse> {
        let response_id = Uuid::now_v7();
        let payload = self.payload(FactorKind::Totp, response_id).await?;
        let seed = payload["seed_base32"]
            .as_str()
            .ok_or_else(|| Error::LoginFlow("stored factor is not a TOTP seed".to_string()))?;

        // Reuse the RFC 6238 implementation from ah-authenticator (NullAuditSink:
        // we already emitted the single audit at the vault-decrypt point above).
        let mem = TwoFactorSeedStore::new(SymmetricKey::generate());
        mem.enroll_base32(&self.account, seed)
            .map_err(|e| Error::LoginFlow(format!("enroll seed for solve: {e}")))?;
        let auth = TotpVaultAuthenticator::new(mem, TotpParams::default(), NullAuditSink);
        let inner = auth
            .satisfy(&FactorChallenge::totp(&challenge.account))
            .await
            .map_err(|e| Error::LoginFlow(format!("TOTP solve failed: {e}")))?;
        let code = inner
            .take_value()
            .ok_or_else(|| Error::LoginFlow("TOTP code already consumed".to_string()))?;
        let valid_until = inner.provenance().valid_until;

        Ok(FactorResponse::new(
            code,
            FactorProvenance {
                provider: "vault-two-factor".to_string(),
                kind: FactorKind::Totp,
                response_id,
                issued_at: Utc::now(),
                valid_until,
            },
        ))
    }

    async fn satisfy_webauthn(&self, challenge: &FactorChallenge) -> Result<FactorResponse> {
        if challenge.webauthn_challenge.is_empty() {
            return Err(Error::LoginFlow(
                "WebAuthn challenge carried no relying-party challenge bytes".to_string(),
            ));
        }
        let response_id = Uuid::now_v7();
        let payload = self.payload(FactorKind::WebAuthn, response_id).await?;
        let private_b64 = payload["private_key_pkcs8"]
            .as_str()
            .ok_or_else(|| Error::LoginFlow("stored factor is not a passkey".to_string()))?;
        let credential_id_b64 = payload["credential_id"].as_str().unwrap_or_default();
        let rp_id = payload["rp_id"].as_str().unwrap_or("agent-harbor.com");
        let origin = payload["origin"].as_str();

        let private_key = Zeroizing::new(
            data_encoding::BASE64URL_NOPAD
                .decode(private_b64.as_bytes())
                .map_err(|e| Error::LoginFlow(format!("passkey key decode: {e}")))?,
        );
        let credential_id = data_encoding::BASE64URL_NOPAD
            .decode(credential_id_b64.as_bytes())
            .unwrap_or_default();

        // Reuse the ES256 soft-token signer over the vault-sealed private key.
        let mut signer = SoftTokenAssertionSigner::new(rp_id, credential_id.clone());
        if let Some(origin) = origin {
            signer = signer.with_origin(origin);
        }
        let mem = TwoFactorSeedStore::new(SymmetricKey::generate());
        mem.enroll_raw(&self.account, &private_key)
            .map_err(|e| Error::LoginFlow(format!("enroll passkey for solve: {e}")))?;
        let auth = WebAuthnVaultAuthenticator::new(mem, signer, NullAuditSink);
        let inner = auth
            .satisfy(&FactorChallenge::webauthn(
                &challenge.account,
                challenge.webauthn_challenge.clone(),
            ))
            .await
            .map_err(|e| Error::LoginFlow(format!("WebAuthn solve failed: {e}")))?;
        let assertion = inner
            .take_value()
            .ok_or_else(|| Error::LoginFlow("assertion already consumed".to_string()))?;

        Ok(FactorResponse::new(
            assertion,
            FactorProvenance {
                provider: "vault-two-factor".to_string(),
                kind: FactorKind::WebAuthn,
                response_id,
                issued_at: Utc::now(),
                valid_until: None,
            },
        ))
    }
}

#[async_trait]
impl AuthenticatorService for VaultFactorAuthenticator {
    fn provider_id(&self) -> &str {
        "vault-two-factor"
    }

    fn capabilities(&self) -> &[FactorKind] {
        &self.capabilities
    }

    async fn satisfy(
        &self,
        challenge: &FactorChallenge,
    ) -> std::result::Result<FactorResponse, ah_authenticator::AuthenticatorError> {
        let result = match challenge.kind {
            FactorKind::Totp => self.satisfy_totp(challenge).await,
            FactorKind::WebAuthn => self.satisfy_webauthn(challenge).await,
            other => {
                return Err(ah_authenticator::AuthenticatorError::UnsupportedFactor {
                    requested: other,
                    available: self.capabilities.clone(),
                });
            }
        };
        result.map_err(|e| {
            // Map the crate error onto the authenticator error surface without
            // leaking any secret material (our messages are secret-free).
            ah_authenticator::AuthenticatorError::WebAuthn(e.to_string())
        })
    }
}

// ---------------------------------------------------------------------------
// The wired challenge hook (replaces the fail-closed M2 DeferredChallengeHook)
// ---------------------------------------------------------------------------

/// The M3 challenge hook: on a detected 2FA challenge it builds a
/// [`FactorChallenge`], checks the [`AutonomyPolicy`], routes the challenge
/// through the [`AuthenticatorRegistry`], and returns the form fields to submit —
/// completing the login unattended. A factor above the account's autonomy level
/// (or one no provider can satisfy) is refused and raises a durable
/// [`LoginRequest`] instead of fabricating a factor.
pub struct AuthenticatorChallengeHook<'a> {
    registry: &'a AuthenticatorRegistry,
    account: String,
    policy: &'a AutonomyPolicy,
    login_requests: &'a dyn LoginRequestSink,
}

impl<'a> AuthenticatorChallengeHook<'a> {
    /// Build the hook for `account`, satisfying challenges via `registry` subject
    /// to `policy`, escalating refusals to `login_requests`.
    pub fn new(
        registry: &'a AuthenticatorRegistry,
        account: impl Into<String>,
        policy: &'a AutonomyPolicy,
        login_requests: &'a dyn LoginRequestSink,
    ) -> Self {
        Self {
            registry,
            account: account.into(),
            policy,
            login_requests,
        }
    }

    fn factor_kind(challenge: &LoginChallenge) -> Option<FactorKind> {
        match challenge.kind.as_str() {
            "totp" => Some(FactorKind::Totp),
            "webauthn" => Some(FactorKind::WebAuthn),
            "sms" => Some(FactorKind::Sms),
            "push" => Some(FactorKind::PushApproval),
            "recovery" => Some(FactorKind::RecoveryCode),
            _ => None,
        }
    }
}

impl ChallengeHook for AuthenticatorChallengeHook<'_> {
    async fn on_challenge(&self, challenge: &LoginChallenge) -> Result<Vec<(String, String)>> {
        let Some(kind) = Self::factor_kind(challenge) else {
            return Err(Error::LoginFlow(format!(
                "unknown login challenge kind {:?}",
                challenge.kind
            )));
        };

        // Autonomy gate: a factor above the account's granted level is refused and
        // raises a durable LoginRequest (human fallback) rather than being used.
        if !self.policy.permits(&self.account, kind) {
            let level = self.policy.level_for(&self.account);
            self.login_requests.raise(LoginRequest::new(
                &self.account,
                kind,
                format!(
                    "factor {kind:?} requires autonomy {:?} but account is at {level:?}; human login required",
                    AutonomyLevel::required_for(kind)
                ),
            ));
            return Err(Error::LoginFlow(format!(
                "factor {kind:?} refused by autonomy policy (account at {level:?}); raised a durable LoginRequest"
            )));
        }

        // Build the challenge and route it through the registry.
        let factor_challenge = FactorChallenge::human(kind, &self.account);
        let response = match self.registry.satisfy(&factor_challenge).await {
            Ok(r) => r,
            Err(e) => {
                // No provider (or a provider failure): fall back to a human.
                self.login_requests.raise(LoginRequest::new(
                    &self.account,
                    kind,
                    format!("no unattended provider satisfied factor {kind:?}: {e}"),
                ));
                return Err(Error::LoginFlow(format!(
                    "factor {kind:?} could not be satisfied unattended ({e}); raised a durable LoginRequest"
                )));
            }
        };
        let value = response
            .take_value()
            .ok_or_else(|| Error::LoginFlow("factor response already consumed".to_string()))?;

        // Map the response onto the answer form field the mock expects.
        let field = match kind {
            FactorKind::WebAuthn => "assertion",
            _ => "code",
        };
        Ok(vec![(field.to_string(), value)])
    }
}

/// Register a vault-backed factor authenticator in a fresh
/// [`AuthenticatorRegistry`] at the appropriate trust level: a WebAuthn
/// soft-passkey is hardware-adjacent (`Hardware`), a TOTP seed is a stored secret
/// (`StoredSecret`).
pub fn registry_with_vault_factor(
    authenticator: VaultFactorAuthenticator,
    trust: TrustLevel,
) -> AuthenticatorRegistry {
    AuthenticatorRegistry::new().register(Arc::new(authenticator), trust)
}

fn validate_label(label: &str) -> Result<()> {
    if label.is_empty() || label.len() > 64 {
        return Err(Error::Validation(
            "factor label must be 1..=64 characters".to_string(),
        ));
    }
    if !label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return Err(Error::Validation(
            "factor label may contain only [A-Za-z0-9_-]".to_string(),
        ));
    }
    Ok(())
}

#[cfg(unix)]
async fn set_file_permissions(path: &std::path::Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    tokio::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).await?;
    Ok(())
}

#[cfg(unix)]
async fn set_dir_permissions(path: &std::path::Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    tokio::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).await?;
    Ok(())
}

#[cfg(not(unix))]
async fn set_file_permissions(_path: &std::path::Path) -> Result<()> {
    Ok(())
}

#[cfg(not(unix))]
async fn set_dir_permissions(_path: &std::path::Path) -> Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A local-only secret is sealed (not readable in the file), marked
    /// `local_only`, unverified until marked, opened with the passphrase
    /// only, and removed with its metadata.
    #[tokio::test]
    async fn local_only_secret_round_trip() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = CredentialsConfig {
            storage_path: Some(dir.path().to_path_buf()),
            ..CredentialsConfig::default()
        };
        let store = VaultTwoFactorStore::new(config.clone(), "fixture-passphrase");
        let payload = json!({ "password": "fixture-secret-9b2" });
        let path = store
            .enroll_local_secret("alice", "imap-app-password", "imap-app-password", &payload)
            .await
            .expect("enroll");
        let sealed = std::fs::read(&path).expect("sealed file");
        assert!(!String::from_utf8_lossy(&sealed).contains("fixture-secret-9b2"));
        let meta = store.metadata("alice", "imap-app-password").await.expect("meta").expect("some");
        assert!(meta.local_only);
        assert!(meta.verified_at.is_none());
        assert!(store.metadata("alice", "other").await.expect("meta").is_none());
        let at = Utc::now();
        store.mark_verified("alice", "imap-app-password", at).await.expect("verified");
        let meta = store.metadata("alice", "imap-app-password").await.expect("meta").expect("some");
        assert_eq!(meta.verified_at, Some(at));
        assert!(store.mark_verified("alice", "missing", at).await.is_err());
        assert_eq!(
            store.open_secret("alice", "imap-app-password").await.expect("open"),
            payload
        );
        let wrong = VaultTwoFactorStore::new(config.clone(), "wrong-passphrase");
        assert!(wrong.open_secret("alice", "imap-app-password").await.is_err());
        // Listing never decrypts, and shows the flag.
        let listed = VaultTwoFactorStore::new(config, "").list("alice").await.expect("list");
        assert_eq!(listed.len(), 1);
        assert!(listed[0].local_only);
        assert!(store.remove("alice", "imap-app-password").await.expect("remove"));
        assert!(store.metadata("alice", "imap-app-password").await.expect("meta").is_none());
    }
}
