// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Post-login hard-credential **enrollment drivers** (Credential-Automation
//! **M17**).
//!
//! The WebUI "Add account" flow persists an enrollment **intent** — the user's
//! chosen purpose, autonomy level, and the set of hard credentials to establish —
//! as a request-scoped sidecar next to the in-flight login. When the login
//! completes (the REST server transitions the task to `completed`) the completion
//! hook consumes that sidecar and runs the driver in this module, which
//! *establishes* the chosen hard credential(s):
//!
//! | intent                         | driver                                                            | verification                     |
//! | ------------------------------ | ----------------------------------------------------------------- | -------------------------------- |
//! | `enroll: totp`                 | seal a captured TOTP seed via [`VaultTwoFactorStore::enroll_totp`] | hermetic (mock `verify_totp`)    |
//! | `enroll: passkey`              | mint + seal a [`SoftTokenCredential`], register the public half    | hermetic (mock `WebAuthnRp`)     |
//! | `enroll: email_channel`        | mint a scoped [`InboundAddress`]                                   | hermetic (in-crate)              |
//! | `purpose: mint_issued_token`   | mint + store a setup-token via [`login_and_store`]                 | hermetic (mock transport)        |
//!
//! ## Live seams
//!
//! Two legs of the real flow cannot run inside a hermetic Rust unit test and are
//! therefore expressed as **traits** the production wiring implements against the
//! real world and the tests implement against the M0 mock:
//!
//! * [`PasskeyRegistrar`] — the browser-side `navigator.credentials.create`
//!   registration ceremony (driven in production via a CDP virtual authenticator
//!   in the Playwright cred-harness). The crypto + vault-sealing half is **real**
//!   here; only the browser-drive leg is behind the seam.
//! * [`SetupTokenMinter`] — the provider's real setup-token mint. The concrete
//!   [`LoginDriverMinter`] wraps the M2 [`login_and_store`] driver over any
//!   [`LoginTransport`]; the real-provider mint is the live half, exercised in
//!   tests against the hermetic mock transport.
//!
//! Everything else (seed sealing, passkey keypair generation + sealing, email
//! address minting, setup-token storage) is genuine and verified end-to-end
//! against the hermetic mock in `tests/enrollment_m17.rs`.

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::config::CredentialsConfig;
use crate::email_link::InboundAddress;
use crate::error::{Error, Result};
use crate::inbound_address::{AddressTemplate, UserSlug};
use crate::login_driver::{CapturedCredential, ChallengeHook, LoginTransport, login_and_store};
use crate::two_factor::{AutonomyLevel, ManagedPasskeyCredential, VaultTwoFactorStore};

/// What the user is establishing with this login — the `purpose` field of the
/// WebUI Add-account sidecar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnrollPurpose {
    /// Keep the live login for this session only; establish no durable credential.
    SessionOnly,
    /// Persist the account (durable identity) so hard factors can be enrolled.
    PersistentAccount,
    /// Mint a long-lived issued token (Claude `setup-token`) from this login.
    MintIssuedToken,
}

/// One hard credential to establish — the `enroll` list of the sidecar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnrollFactor {
    /// An AH-managed WebAuthn soft-passkey (register public half on the provider).
    Passkey,
    /// A TOTP authenticator seed sealed in the fleet vault.
    Totp,
    /// A scoped inbound email address for magic-link / OTP capture.
    EmailChannel,
}

/// The enrollment intent the WebUI Add-account flow persists as a request-scoped
/// sidecar and the completion hook consumes. Deserializes directly from that
/// sidecar JSON, e.g.:
///
/// ```json
/// {
///   "request_id": "018f...",
///   "provider": "claude",
///   "account": "claude-subscription",
///   "purpose": "mint_issued_token",
///   "autonomy": "stored-factors",
///   "enroll": ["passkey", "totp", "email_channel"]
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrollmentIntent {
    /// Correlates the sidecar with the login request / task.
    pub request_id: String,
    /// The provider/agent the account is for (`claude`, ...).
    pub provider: String,
    /// The account name the credential is established under.
    pub account: String,
    /// What the login establishes.
    pub purpose: EnrollPurpose,
    /// The autonomy level the account is granted (gates later unattended use;
    /// see [`crate::two_factor::AutonomyPolicy`]).
    pub autonomy: AutonomyLevel,
    /// The hard credentials to establish on completion.
    #[serde(default)]
    pub enroll: Vec<EnrollFactor>,
}

impl EnrollmentIntent {
    /// Parse an intent from the sidecar JSON bytes the REST server wrote.
    pub fn from_slice(bytes: &[u8]) -> Result<Self> {
        serde_json::from_slice(bytes).map_err(Error::from)
    }
}

/// Browser-side passkey-registration seam (live in production, mock in tests).
///
/// In production this drives the provider's `navigator.credentials.create`
/// ceremony through a CDP virtual authenticator (Playwright cred-harness),
/// registering the AH-managed passkey's **public** half on the provider account.
/// The private key is already sealed in the vault by the time this is called.
#[async_trait]
pub trait PasskeyRegistrar: Send + Sync {
    /// Register the public half of a freshly minted passkey on the provider.
    async fn register(&self, registration: PasskeyRegistration<'_>) -> Result<()>;
}

/// The non-secret material a [`PasskeyRegistrar`] registers on the provider.
#[derive(Debug, Clone)]
pub struct PasskeyRegistration<'a> {
    /// The account the passkey is being registered for.
    pub account: &'a str,
    /// The opaque credential id, base64url (no padding).
    pub credential_id_b64: &'a str,
    /// The SEC1-uncompressed public key, base64url (no padding).
    pub public_key_sec1_b64: &'a str,
    /// The relying-party id the assertion will bind to.
    pub rp_id: &'a str,
    /// The origin bound into `clientDataJSON`.
    pub origin: &'a str,
}

/// Setup-token mint seam (live provider mint in production, mock in tests).
#[async_trait]
pub trait SetupTokenMinter: Send + Sync {
    /// Mint a fresh issued token for `account` and store it as the shared
    /// fleet-wide long-lived credential, returning what was captured.
    async fn mint_and_store(
        &self,
        config: &CredentialsConfig,
        account: &str,
        passphrase: &str,
    ) -> Result<CapturedCredential>;
}

/// A [`SetupTokenMinter`] that drives the M2 [`login_and_store`] flow over any
/// [`LoginTransport`] + [`ChallengeHook`]. In production the transport is the
/// GUI-browser cred-harness; in tests it is the in-process `HttpLoginTransport`
/// against the hermetic mock.
pub struct LoginDriverMinter<T, H> {
    transport: T,
    base_url: String,
    hook: H,
}

impl<T, H> LoginDriverMinter<T, H> {
    /// Wrap `transport` + `hook` driving the provider at `base_url`.
    pub fn new(transport: T, base_url: impl Into<String>, hook: H) -> Self {
        Self {
            transport,
            base_url: base_url.into(),
            hook,
        }
    }
}

#[async_trait]
impl<T, H> SetupTokenMinter for LoginDriverMinter<T, H>
where
    T: LoginTransport + Sync + Send,
    H: ChallengeHook + Sync + Send,
{
    async fn mint_and_store(
        &self,
        config: &CredentialsConfig,
        account: &str,
        passphrase: &str,
    ) -> Result<CapturedCredential> {
        let (_path, captured) = login_and_store(
            &self.transport,
            &self.base_url,
            &self.hook,
            config,
            account,
            passphrase,
        )
        .await?;
        Ok(captured)
    }
}

/// Per-factor inputs the drivers need that are NOT carried in the intent
/// (captured seeds, passkey parameters, the inbound address template and user
/// slug, and the two live seams). A field left `None` disables the
/// corresponding driver with a clear error if the intent requests it.
#[derive(Default)]
pub struct EnrollmentInputs {
    /// The fleet vault passphrase used to seal sealed-at-rest material.
    pub passphrase: String,
    /// A captured TOTP seed (Base32) to seal for the `totp` factor.
    pub totp_seed_base32: Option<String>,
    /// The vault label for the enrolled TOTP factor (default `"totp"`).
    pub totp_label: Option<String>,
    /// Passkey enrollment parameters for the `passkey` factor.
    pub passkey: Option<PasskeyInputs>,
    /// The live browser-side passkey-registration seam.
    pub passkey_registrar: Option<Arc<dyn PasskeyRegistrar>>,
    /// The deployment's inbound address template (from the `[inbound-email]`
    /// configuration section, [`AddressTemplate::from_config`]); required for
    /// the `email_channel` factor.
    pub inbound_address_template: Option<AddressTemplate>,
    /// The enrolling user's slug, embedded in the minted address. Required when
    /// the template has a `{slug}` placeholder; ignored by a slug-less template.
    pub user_slug: Option<UserSlug>,
    /// The live setup-token mint seam (required for `purpose: mint_issued_token`).
    pub token_minter: Option<Arc<dyn SetupTokenMinter>>,
}

/// Parameters for enrolling an AH-managed login passkey.
#[derive(Debug, Clone)]
pub struct PasskeyInputs {
    /// The vault label for the sealed passkey (file stem).
    pub label: String,
    /// The relying-party id the assertion binds to.
    pub rp_id: String,
    /// The origin bound into `clientDataJSON`.
    pub origin: String,
    /// The opaque credential id bytes; a random id is minted when empty.
    pub credential_id: Vec<u8>,
}

/// What `perform_enrollment` established — one entry per enrolled factor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "factor", rename_all = "snake_case")]
pub enum EnrolledFactor {
    /// A TOTP seed was sealed as a shared vault object.
    Totp {
        /// The vault label.
        label: String,
        /// The sealed-object path.
        sealed_path: PathBuf,
    },
    /// A soft-passkey was minted, sealed, and registered on the provider.
    Passkey {
        /// The vault label.
        label: String,
        /// The credential id (base64url) registered on the provider.
        credential_id_b64: String,
        /// The SEC1 public key (base64url) registered on the provider.
        public_key_sec1_b64: String,
        /// The sealed-object path (holds the sealed private key).
        sealed_path: PathBuf,
    },
    /// A scoped inbound email address was minted.
    EmailChannel {
        /// The full minted address (`{slug}.login-<token>@{mail-domain}` under
        /// the default template).
        address: String,
    },
    /// A long-lived issued token (setup-token) was minted and stored.
    ///
    /// The token itself is never recorded here — only non-secret observability.
    IssuedToken {
        /// The provider's stated expiry (RFC 3339), when present.
        expires_at: Option<String>,
        /// The mock's monotonic mint count (observability), when present.
        mint_count: Option<u64>,
    },
}

/// The record of a completed enrollment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrollmentOutcome {
    /// Echoes the intent's request id for correlation.
    pub request_id: String,
    /// The account credentials were established for.
    pub account: String,
    /// The provider/agent.
    pub provider: String,
    /// The autonomy level recorded for the account.
    pub autonomy: AutonomyLevel,
    /// One entry per established factor, in dispatch order.
    pub enrolled: Vec<EnrolledFactor>,
}

/// Run every driver the `intent` calls for and return what was established.
///
/// Dispatch:
/// * each [`EnrollFactor`] in `intent.enroll` runs its driver, in order; then
/// * [`EnrollPurpose::MintIssuedToken`] additionally mints + stores a setup-token.
///
/// A requested driver whose required input/seam is absent is a hard error (the
/// enrollment is not silently partial). The autonomy level is recorded on the
/// outcome; it gates later *unattended use* of the factor (enforced in
/// [`crate::two_factor`]), not enrollment itself.
pub async fn perform_enrollment(
    config: &CredentialsConfig,
    intent: &EnrollmentIntent,
    inputs: &EnrollmentInputs,
) -> Result<EnrollmentOutcome> {
    let mut enrolled = Vec::new();

    for factor in &intent.enroll {
        match factor {
            EnrollFactor::Totp => {
                enrolled.push(enroll_totp(config, intent, inputs).await?);
            }
            EnrollFactor::Passkey => {
                enrolled.push(enroll_passkey(config, intent, inputs).await?);
            }
            EnrollFactor::EmailChannel => {
                enrolled.push(enroll_email_channel(intent, inputs)?);
            }
        }
    }

    if intent.purpose == EnrollPurpose::MintIssuedToken {
        enrolled.push(mint_issued_token(config, intent, inputs).await?);
    }

    Ok(EnrollmentOutcome {
        request_id: intent.request_id.clone(),
        account: intent.account.clone(),
        provider: intent.provider.clone(),
        autonomy: intent.autonomy,
        enrolled,
    })
}

async fn enroll_totp(
    config: &CredentialsConfig,
    intent: &EnrollmentIntent,
    inputs: &EnrollmentInputs,
) -> Result<EnrolledFactor> {
    let seed = inputs.totp_seed_base32.as_deref().ok_or_else(|| {
        Error::Validation("totp enrollment requested but no TOTP seed was provided".to_string())
    })?;
    let label = inputs.totp_label.as_deref().unwrap_or("totp").to_string();
    let store = VaultTwoFactorStore::new(config.clone(), inputs.passphrase.clone());
    let sealed_path = store.enroll_totp(&intent.account, &label, seed).await?;
    Ok(EnrolledFactor::Totp { label, sealed_path })
}

async fn enroll_passkey(
    config: &CredentialsConfig,
    intent: &EnrollmentIntent,
    inputs: &EnrollmentInputs,
) -> Result<EnrolledFactor> {
    let params = inputs.passkey.as_ref().ok_or_else(|| {
        Error::Validation(
            "passkey enrollment requested but no passkey parameters were provided".to_string(),
        )
    })?;
    let registrar = inputs.passkey_registrar.as_ref().ok_or_else(|| {
        Error::Validation(
            "passkey enrollment requested but no passkey registrar seam was provided".to_string(),
        )
    })?;

    // Real crypto: mint a soft-passkey keypair.
    let credential = ManagedPasskeyCredential::generate()
        .map_err(|e| Error::LoginFlow(format!("failed to mint soft-passkey: {e}")))?;
    let credential_id = if params.credential_id.is_empty() {
        random_credential_id()
    } else {
        params.credential_id.clone()
    };
    let credential_id_b64 = data_encoding::BASE64URL_NOPAD.encode(&credential_id);
    let public_key_sec1_b64 = data_encoding::BASE64URL_NOPAD.encode(&credential.public_key_sec1);

    // Real storage: seal the PRIVATE key as a shared vault object.
    let store = VaultTwoFactorStore::new(config.clone(), inputs.passphrase.clone());
    let sealed_path = store
        .enroll_passkey(
            &intent.account,
            &params.label,
            &credential,
            &credential_id,
            &params.rp_id,
            &params.origin,
        )
        .await?;

    // Live seam: register the PUBLIC half on the provider (browser ceremony).
    registrar
        .register(PasskeyRegistration {
            account: &intent.account,
            credential_id_b64: &credential_id_b64,
            public_key_sec1_b64: &public_key_sec1_b64,
            rp_id: &params.rp_id,
            origin: &params.origin,
        })
        .await?;

    Ok(EnrolledFactor::Passkey {
        label: params.label.clone(),
        credential_id_b64,
        public_key_sec1_b64,
        sealed_path,
    })
}

fn enroll_email_channel(
    intent: &EnrollmentIntent,
    inputs: &EnrollmentInputs,
) -> Result<EnrolledFactor> {
    let template = inputs.inbound_address_template.as_ref().ok_or_else(|| {
        Error::Validation(
            "email_channel factor requested but no inbound address template is configured \
             (set inbound-email.mail-domain or inbound-email.address-template)"
                .to_string(),
        )
    })?;
    let address = InboundAddress::mint(intent.account.clone(), inputs.user_slug.clone(), template)?;
    Ok(EnrolledFactor::EmailChannel {
        address: address.address().to_string(),
    })
}

async fn mint_issued_token(
    config: &CredentialsConfig,
    intent: &EnrollmentIntent,
    inputs: &EnrollmentInputs,
) -> Result<EnrolledFactor> {
    let minter = inputs.token_minter.as_ref().ok_or_else(|| {
        Error::Validation(
            "mint_issued_token purpose requested but no setup-token minter seam was provided"
                .to_string(),
        )
    })?;
    let captured = minter.mint_and_store(config, &intent.account, &inputs.passphrase).await?;
    Ok(EnrolledFactor::IssuedToken {
        expires_at: captured.expires_at,
        mint_count: captured.mint_count,
    })
}

fn random_credential_id() -> Vec<u8> {
    use rand::RngCore;
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes.to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intent_deserializes_from_sidecar_json() {
        let json = br#"{
            "request_id": "req-1",
            "provider": "claude",
            "account": "claude-subscription",
            "purpose": "mint_issued_token",
            "autonomy": "stored-factors",
            "enroll": ["passkey", "totp", "email_channel"]
        }"#;
        let intent = EnrollmentIntent::from_slice(json).expect("parse sidecar");
        assert_eq!(intent.request_id, "req-1");
        assert_eq!(intent.provider, "claude");
        assert_eq!(intent.purpose, EnrollPurpose::MintIssuedToken);
        assert_eq!(intent.autonomy, AutonomyLevel::StoredFactors);
        assert_eq!(
            intent.enroll,
            vec![
                EnrollFactor::Passkey,
                EnrollFactor::Totp,
                EnrollFactor::EmailChannel
            ]
        );
    }

    #[test]
    fn intent_enroll_defaults_to_empty() {
        let json = br#"{
            "request_id": "req-2",
            "provider": "claude",
            "account": "acct",
            "purpose": "session_only",
            "autonomy": "human-always"
        }"#;
        let intent = EnrollmentIntent::from_slice(json).expect("parse");
        assert!(intent.enroll.is_empty());
        assert_eq!(intent.purpose, EnrollPurpose::SessionOnly);
        assert_eq!(intent.autonomy, AutonomyLevel::HumanAlways);
    }
}
