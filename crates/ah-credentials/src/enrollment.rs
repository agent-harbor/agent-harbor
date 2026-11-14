// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Post-login hard-credential **enrollment drivers** (Credential-Automation
//! **M17**, `specs/Hard-Credential-Enrollment-and-Transfer.md` § 1.5 and
//! "M17 implementation notes").
//!
//! The WebUI "Add account" flow persists an enrollment **intent** — the
//! developer's chosen purpose, autonomy level and the hard credentials to
//! establish — as a request-scoped sidecar next to the in-flight login
//! (`login-enrollment-{request_id}.json` in the login-surface registry
//! directory; M16). This module owns that sidecar's schema
//! ([`EnrollmentIntent`], [`persist_intent`], [`load_intent`]) and the drivers
//! that consume it ([`complete_login_enrollment`], [`perform_enrollment`]):
//!
//! | intent                       | driver                                                                                                   | sealed / registered as                     |
//! | ---------------------------- | -------------------------------------------------------------------------------------------------------- | ------------------------------------------ |
//! | `enroll: passkey`            | a [`PasskeyCeremony`] creates the credential at the provider origin (production: CDP virtual authenticator, [`crate::cdp_enrollment::CdpPasskeyCeremony`]) | `SoftTokenCredential` in [`VaultTwoFactorStore`] |
//! | `enroll: totp`               | a [`TotpSetupCeremony`] reads the seed the provider's setup shows; it is sealed, then confirmed with a code from the sealed copy (production: [`crate::cdp_enrollment::CdpTotpSetup`]); or a pasted setup key is sealed | TOTP seed in [`VaultTwoFactorStore`]       |
//! | `enroll: email_channel`      | a [`LoginMailboxRegistrar`] registers the account's login mailbox on the server that receives its login mail (production: the `ah credentials email-forwarding` client, M23) | the server's `login-<token>` [`crate::email_link::InboundAddress`] |
//! | `purpose: mint_issued_token` | the [`SetupTokenMinter`] seam (`ah-cli`: the M20 CDP consent mint)                                        | shared `LongLivedIssuedToken`              |
//!
//! A requested factor whose driver input is absent, or whose ceremony fails,
//! is a hard error: an enrollment is never silently partial, and the sidecar
//! stays in place (unconsumed) so the request can be retried.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use ah_authenticator::{AuditSink, AuthenticatorService, FactorChallenge, NullAuditSink};

use crate::config::CredentialsConfig;
use crate::enrollment_progress::{
    EnrollmentFactorKind, EnrollmentProgress, load_progress, persist_progress,
};
use crate::error::{Error, Result};
use crate::login_driver::{CapturedCredential, ChallengeHook, LoginTransport, login_and_store};
use crate::two_factor::{AutonomyLevel, ManagedPasskeyCredential, VaultTwoFactorStore};

/// What the developer is establishing with this login — the `purpose` of the
/// Add-account request.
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

/// One hard credential to establish — the `enroll` list of the request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnrollFactor {
    /// An AH-managed WebAuthn soft-passkey created at the provider origin.
    Passkey,
    /// A TOTP authenticator seed sealed in the fleet vault.
    Totp,
    /// A scoped inbound email address for magic-link / OTP capture.
    EmailChannel,
}

/// The enrollment intent of one login request: the request-scoped sidecar the
/// REST server writes when the request is created and the completion driver
/// consumes. Serialized form (the REST server writes it with [`persist_intent`]):
///
/// ```json
/// {
///   "request_id": "018f...",
///   "provider": "claude",
///   "profile_path": "/home/alice/.local/share/agent-browser-profiles/claude-work",
///   "owner": "org-1",
///   "purpose": "persistent_account",
///   "autonomy": "plus-email",
///   "enroll": ["email_channel"]
/// }
/// ```
///
/// `autonomy` also accepts the snake_case spelling of the REST contract
/// (`plus_email`), which the M16 sidecars carry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrollmentIntent {
    /// Correlates the sidecar with the login request.
    pub request_id: String,
    /// The provider/agent the account is for (`claude`, ...).
    pub provider: String,
    /// The account the credentials are established under. When empty, the
    /// last component of `profile_path` names it ([`Self::account_name`]).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub account: String,
    /// The managed browser profile the login lands in.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub profile_path: String,
    /// The tenant that raised the request.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub owner: String,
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
    /// Parse an intent from sidecar JSON bytes.
    pub fn from_slice(bytes: &[u8]) -> Result<Self> {
        serde_json::from_slice(bytes).map_err(Error::from)
    }

    /// Whether this intent asks for anything beyond a plain session-only
    /// login (only such intents are persisted).
    pub fn is_actionable(&self) -> bool {
        self.purpose != EnrollPurpose::SessionOnly
            || self.autonomy != AutonomyLevel::HumanAlways
            || !self.enroll.is_empty()
    }

    /// The account the credentials are established under: `account`, else
    /// the last component of `profile_path`; validated as an account name.
    pub fn account_name(&self) -> Result<String> {
        let name = if self.account.is_empty() {
            self.profile_path
                .rsplit(['/', '\\'])
                .find(|segment| !segment.is_empty())
                .unwrap_or_default()
                .to_string()
        } else {
            self.account.clone()
        };
        crate::validation::validate_account_name(&name)?;
        Ok(name)
    }
}

// ---------------------------------------------------------------------------
// The intent sidecar
// ---------------------------------------------------------------------------

/// The directory login-request sidecars live in: the login-surface registry
/// (`AH_LOGIN_SURFACE_REGISTRY_DIR`, else `$TMPDIR/ah-login-surfaces`).
pub fn default_intent_dir() -> PathBuf {
    ah_domain_types::login_surface::registry_dir()
}

/// The sidecar path of `request_id` in `dir`. An id that could escape the
/// directory is refused.
pub fn intent_sidecar_path(dir: &Path, request_id: &str) -> Result<PathBuf> {
    if request_id.is_empty()
        || request_id == "."
        || request_id == ".."
        || request_id.chars().any(|c| c == '/' || c == '\\' || c == '\0')
    {
        return Err(Error::Validation(
            "a login request id cannot name a path".to_string(),
        ));
    }
    Ok(dir.join(format!("login-enrollment-{request_id}.json")))
}

/// Write `intent` as its request's sidecar in `dir` (owner-only, replaced
/// atomically), returning the path.
pub fn persist_intent(dir: &Path, intent: &EnrollmentIntent) -> Result<PathBuf> {
    let path = intent_sidecar_path(dir, &intent.request_id)?;
    std::fs::create_dir_all(dir)?;
    let json = serde_json::to_vec_pretty(intent)?;
    let staging = dir.join(format!(".login-enrollment-{}.json.tmp", intent.request_id));
    {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&staging)?;
        std::io::Write::write_all(&mut file, &json)?;
        file.sync_all()?;
    }
    std::fs::rename(&staging, &path)?;
    Ok(path)
}

/// Load the intent of `request_id` from `dir`: `None` when none was recorded.
/// A symlink or a non-regular file in its place is refused.
pub fn load_intent(dir: &Path, request_id: &str) -> Result<Option<EnrollmentIntent>> {
    let path = intent_sidecar_path(dir, request_id)?;
    let metadata = match std::fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(Error::Io(e)),
    };
    if !metadata.file_type().is_file() {
        return Err(Error::Validation(format!(
            "the enrollment intent of request {request_id} is not a regular file"
        )));
    }
    let intent = EnrollmentIntent::from_slice(&std::fs::read(&path)?)?;
    if intent.request_id != request_id {
        return Err(Error::Validation(format!(
            "the enrollment intent at {} names another request",
            path.display()
        )));
    }
    Ok(Some(intent))
}

/// Remove the sidecar of `request_id` (the intent is consumed). Returns
/// whether one existed.
pub fn discard_intent(dir: &Path, request_id: &str) -> Result<bool> {
    let path = intent_sidecar_path(dir, request_id)?;
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(Error::Io(e)),
    }
}

// ---------------------------------------------------------------------------
// Driver seams
// ---------------------------------------------------------------------------

/// What a passkey ceremony is asked to create.
#[derive(Debug, Clone, Copy)]
pub struct PasskeyCeremonyRequest<'a> {
    /// The account the passkey is for.
    pub account: &'a str,
    /// The relying-party id the credential must be scoped to.
    pub rp_id: &'a str,
    /// The provider origin the ceremony must run at.
    pub origin: &'a str,
}

/// A passkey a ceremony created and the provider accepted. The private key
/// lives only in [`ManagedPasskeyCredential::private_key_pkcs8_der`] (wiped on
/// drop) until the driver seals it.
pub struct CreatedPasskey {
    /// The credential id the provider registered.
    pub credential_id: Vec<u8>,
    /// The ES256 key pair.
    pub credential: ManagedPasskeyCredential,
    /// The relying-party id it is scoped to.
    pub rp_id: String,
    /// The origin its assertions carry.
    pub origin: String,
}

impl std::fmt::Debug for CreatedPasskey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreatedPasskey")
            .field("rp_id", &self.rp_id)
            .field("origin", &self.origin)
            .finish_non_exhaustive()
    }
}

/// Creates a passkey on the provider account and hands its key pair to the
/// driver, which seals it.
///
/// Production: [`crate::cdp_enrollment::CdpPasskeyCeremony`] (the provider's
/// own `navigator.credentials.create()` answered by a CDP virtual
/// authenticator). [`MintAndRegister`] adapts a provider that registers a
/// public key over an API instead.
#[async_trait]
pub trait PasskeyCeremony: Send + Sync {
    /// Run the ceremony for `request`.
    async fn create_passkey(&self, request: PasskeyCeremonyRequest<'_>) -> Result<CreatedPasskey>;
}

/// Registers a locally minted passkey's public half with the provider (an
/// API-registration provider; see [`MintAndRegister`]).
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

/// A [`PasskeyCeremony`] that mints the key pair locally and registers its
/// public half through a [`PasskeyRegistrar`].
pub struct MintAndRegister<R> {
    registrar: R,
}

impl<R> MintAndRegister<R> {
    /// Wrap `registrar`.
    pub fn new(registrar: R) -> Self {
        Self { registrar }
    }
}

#[async_trait]
impl<R: PasskeyRegistrar> PasskeyCeremony for MintAndRegister<R> {
    async fn create_passkey(&self, request: PasskeyCeremonyRequest<'_>) -> Result<CreatedPasskey> {
        let credential = ManagedPasskeyCredential::generate()
            .map_err(|e| Error::LoginFlow(format!("failed to mint soft-passkey: {e}")))?;
        let credential_id = random_credential_id();
        let credential_id_b64 = data_encoding::BASE64URL_NOPAD.encode(&credential_id);
        let public_key_sec1_b64 =
            data_encoding::BASE64URL_NOPAD.encode(&credential.public_key_sec1);
        self.registrar
            .register(PasskeyRegistration {
                account: request.account,
                credential_id_b64: &credential_id_b64,
                public_key_sec1_b64: &public_key_sec1_b64,
                rp_id: request.rp_id,
                origin: request.origin,
            })
            .await?;
        Ok(CreatedPasskey {
            credential_id,
            credential,
            rp_id: request.rp_id.to_string(),
            origin: request.origin.to_string(),
        })
    }
}

/// The provider's "set up an authenticator app" step, during sign-in.
///
/// The driver reads the seed, seals it, derives the confirmation code from
/// the *sealed* copy and only then confirms: the provider never turns TOTP on
/// for a seed Agent Harbor has not stored.
#[async_trait]
pub trait TotpSetupCeremony: Send + Sync {
    /// The Base32 seed the setup step shows.
    async fn read_seed(&self) -> Result<Zeroizing<String>>;
    /// Submit `code` to turn TOTP on; `Ok` once the provider accepted it.
    async fn confirm(&self, code: &str) -> Result<()>;
}

/// A login mailbox registered for an account.
#[derive(Clone, PartialEq, Eq)]
pub struct RegisteredLoginMailbox {
    /// The minted `login-<token>` address. Shown once, to configure
    /// forwarding; the server keeps only its token's hash.
    pub address: Zeroizing<String>,
    /// The server the mailbox lives on.
    pub server: String,
}

/// The wire form of a [`RegisteredLoginMailbox`]: the address as plain JSON
/// text (a caller serializes the outcome to show it), wiped again on input.
#[derive(Serialize)]
struct MailboxWire<'a> {
    address: &'a str,
    server: &'a str,
}

#[derive(Deserialize)]
struct MailboxWireOwned {
    address: String,
    server: String,
}

impl Serialize for RegisteredLoginMailbox {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        MailboxWire {
            address: &self.address,
            server: &self.server,
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for RegisteredLoginMailbox {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        let wire = MailboxWireOwned::deserialize(deserializer)?;
        Ok(Self {
            address: Zeroizing::new(wire.address),
            server: wire.server,
        })
    }
}

impl std::fmt::Debug for RegisteredLoginMailbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegisteredLoginMailbox")
            .field("address", &"<redacted>")
            .field("server", &self.server)
            .finish()
    }
}

/// Registers an account's login mailbox on the server that receives its
/// login mail (the M23 entry point, `POST /api/v1/login-mailboxes`). The
/// production implementation is the `ah credentials email-forwarding` client
/// in `ah-cli`.
#[async_trait]
pub trait LoginMailboxRegistrar: Send + Sync {
    /// Register `account`'s login mailbox and return its address.
    async fn register(&self, account: &str) -> Result<RegisteredLoginMailbox>;
}

/// Setup-token mint seam. The production mint is `CdpSetupTokenMinter` in
/// `ah-cli` (M20 CDP consent mint); it stores the token itself, so only the
/// non-secret metadata of the returned [`CapturedCredential`] is read (its
/// `access_token` may be empty).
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
/// [`LoginTransport`] + [`ChallengeHook`].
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

/// Per-factor inputs the drivers need that the intent does not carry. A
/// field left `None` disables the corresponding driver with a clear error if
/// the intent requests it.
#[derive(Default)]
pub struct EnrollmentInputs {
    /// The fleet vault passphrase the factors are sealed under.
    pub passphrase: Zeroizing<String>,
    /// The provider's authenticator-setup step, for the `totp` factor
    /// captured during sign-in.
    pub totp_setup: Option<Arc<dyn TotpSetupCeremony>>,
    /// A setup key the developer pasted, for the `totp` factor when no setup
    /// step is driven ("paste your setup key").
    pub totp_seed_base32: Option<Zeroizing<String>>,
    /// The vault label of the TOTP factor (default `"totp"`).
    pub totp_label: Option<String>,
    /// Where the passkey is scoped, for the `passkey` factor.
    pub passkey: Option<PasskeyInputs>,
    /// The passkey ceremony, for the `passkey` factor.
    pub passkey_ceremony: Option<Arc<dyn PasskeyCeremony>>,
    /// The login-mailbox registrar, for the `email_channel` factor.
    pub login_mailbox: Option<Arc<dyn LoginMailboxRegistrar>>,
    /// The setup-token mint, for `purpose: mint_issued_token` (the M20 seam).
    pub token_minter: Option<Arc<dyn SetupTokenMinter>>,
    /// Receives the 2FA-secret decryption audit of the TOTP confirmation
    /// (default: discarded).
    pub audit: Option<Arc<dyn AuditSink>>,
}

/// Where an AH-managed login passkey is scoped.
#[derive(Debug, Clone)]
pub struct PasskeyInputs {
    /// The vault label for the sealed passkey (file stem).
    pub label: String,
    /// The relying-party id the credential binds to.
    pub rp_id: String,
    /// The provider origin the ceremony runs at and assertions carry.
    pub origin: String,
}

/// What [`perform_enrollment`] established — one entry per factor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "factor", rename_all = "snake_case")]
pub enum EnrolledFactor {
    /// A TOTP seed was sealed (and, when captured, confirmed at the provider).
    Totp {
        /// The vault label.
        label: String,
        /// The sealed-object path.
        sealed_path: PathBuf,
        /// Whether the provider confirmed the seed (`false` for a pasted
        /// setup key nothing confirmed).
        confirmed: bool,
    },
    /// A passkey was created at the provider and sealed.
    Passkey {
        /// The vault label.
        label: String,
        /// The credential id (base64url) the provider registered.
        credential_id_b64: String,
        /// The SEC1 public key (base64url).
        public_key_sec1_b64: String,
        /// The sealed-object path (holds the sealed private key).
        sealed_path: PathBuf,
    },
    /// A login mailbox was registered.
    EmailChannel {
        /// The mailbox (its address is shown once).
        mailbox: RegisteredLoginMailbox,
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

/// Consume the recorded intent of login request `request_id`: run every
/// driver it calls for and, only when all succeeded, remove its sidecar from
/// `dir`. A request with no recorded intent is an error (nothing to consume).
///
/// Every driver input the intent needs is checked before any driver runs
/// ([`check_inputs`]), so a missing input changes nothing. When a driver
/// fails after others succeeded, the sidecar is rewritten without the
/// factors already established and kept for a retry: a retry neither
/// repeats a ceremony the provider already completed (a second passkey) nor
/// reports the intent consumed while a credential is missing.
pub async fn complete_login_enrollment(
    config: &CredentialsConfig,
    dir: &Path,
    request_id: &str,
    inputs: &EnrollmentInputs,
) -> Result<EnrollmentOutcome> {
    let intent = load_intent(dir, request_id)?.ok_or_else(|| {
        Error::Validation(format!(
            "login request {request_id} recorded no enrollment intent"
        ))
    })?;
    let account = intent.account_name()?;
    check_inputs(&intent, inputs)?;

    let mut remaining = intent.clone();
    let mut enrolled = Vec::new();
    // The metadata-only progress record the WebUI's enrollment step reads. It
    // is best-effort: a failure to write it must not turn an established
    // credential into an error.
    let mut progress = load_progress(dir, request_id)
        .ok()
        .flatten()
        .unwrap_or_else(|| EnrollmentProgress::for_intent(&intent));
    for factor in &intent.enroll {
        let kind = EnrollmentFactorKind::from(*factor);
        match enroll_factor(config, &account, *factor, inputs).await {
            Ok(established) => enrolled.push(established),
            Err(e) => {
                note_progress(dir, &mut progress, kind, false);
                return Err(e);
            }
        }
        note_progress(dir, &mut progress, kind, true);
        // Record the progress: the established factor leaves the intent.
        if let Some(position) = remaining.enroll.iter().position(|f| f == factor) {
            remaining.enroll.remove(position);
        }
        persist_intent(dir, &remaining)?;
    }
    if intent.purpose == EnrollPurpose::MintIssuedToken {
        match mint_issued_token(config, &account, inputs).await {
            Ok(established) => enrolled.push(established),
            Err(e) => {
                note_progress(dir, &mut progress, EnrollmentFactorKind::SetupToken, false);
                return Err(e);
            }
        }
        note_progress(dir, &mut progress, EnrollmentFactorKind::SetupToken, true);
    }
    discard_intent(dir, request_id)?;
    Ok(EnrollmentOutcome {
        request_id: intent.request_id.clone(),
        account,
        provider: intent.provider.clone(),
        autonomy: intent.autonomy,
        enrolled,
    })
}

/// Run every driver `intent` calls for and return what was established.
///
/// Dispatch: each [`EnrollFactor`] in `intent.enroll` runs its driver, in
/// order; then [`EnrollPurpose::MintIssuedToken`] runs the setup-token mint.
/// The autonomy level is recorded on the outcome; it gates later *unattended
/// use* of the factor (enforced in [`crate::two_factor`]), not enrollment.
/// Every input is checked first ([`check_inputs`]).
pub async fn perform_enrollment(
    config: &CredentialsConfig,
    intent: &EnrollmentIntent,
    inputs: &EnrollmentInputs,
) -> Result<EnrollmentOutcome> {
    refuse_openai_provider_drivers(intent)?;
    let account = intent.account_name()?;
    check_inputs(intent, inputs)?;
    let mut enrolled = Vec::new();

    for factor in &intent.enroll {
        enrolled.push(enroll_factor(config, &account, *factor, inputs).await?);
    }

    if intent.purpose == EnrollPurpose::MintIssuedToken {
        enrolled.push(mint_issued_token(config, &account, inputs).await?);
    }

    Ok(EnrollmentOutcome {
        request_id: intent.request_id.clone(),
        account,
        provider: intent.provider.clone(),
        autonomy: intent.autonomy,
        enrolled,
    })
}

/// Check that `inputs` carries what every driver `intent` calls for needs,
/// and that a passkey's scope is a valid provider origin and RP id
/// ([`validate_provider_scope`]), before any driver runs.
pub fn check_inputs(intent: &EnrollmentIntent, inputs: &EnrollmentInputs) -> Result<()> {
    let missing = |what: &str| Err(Error::Validation(what.to_string()));
    for factor in &intent.enroll {
        match factor {
            EnrollFactor::Totp => {
                if inputs.totp_setup.is_none() && inputs.totp_seed_base32.is_none() {
                    return missing(
                        "totp enrollment requested but neither a setup step nor a setup key was \
                         provided",
                    );
                }
            }
            EnrollFactor::Passkey => {
                let Some(params) = inputs.passkey.as_ref() else {
                    return missing(
                        "passkey enrollment requested but no passkey parameters were provided",
                    );
                };
                if inputs.passkey_ceremony.is_none() {
                    return missing(
                        "passkey enrollment requested but no passkey ceremony was provided",
                    );
                }
                validate_provider_scope(&params.rp_id, &params.origin)?;
            }
            EnrollFactor::EmailChannel => {
                if inputs.login_mailbox.is_none() {
                    return missing(
                        "email_channel factor requested but no login-mailbox server was provided",
                    );
                }
            }
        }
    }
    if intent.purpose == EnrollPurpose::MintIssuedToken && inputs.token_minter.is_none() {
        return missing(
            "mint_issued_token purpose requested but no setup-token minter seam was provided",
        );
    }
    Ok(())
}

/// Check that `origin` is a provider origin a WebAuthn credential may be
/// created at and that `rp_id` is scoped to it.
///
/// * `origin` must be a serialized origin exactly (`scheme://host[:port]`,
///   lower-case, no user info, path, query or fragment), so the exact-string
///   comparison the ceremony makes against the page's `location.origin`
///   cannot be met by a lookalike: `https://provider.example@evil.example`
///   or `https://provider.example/x` are refused here rather than compared.
/// * The scheme is `https`, or `http` only for a loopback host: WebAuthn runs
///   only in a secure context
///   ([WebAuthn §5.1.3 step 2](https://www.w3.org/TR/webauthn-3/#sctn-createCredential),
///   [Secure Contexts §3.1](https://www.w3.org/TR/secure-contexts/#is-origin-trustworthy)).
/// * `rp_id` is the origin's host or a parent domain of it (the RP-id rule of
///   [WebAuthn §5.1.3 step 8](https://www.w3.org/TR/webauthn-3/#sctn-createCredential)),
///   so `provider.example.evil.example` cannot claim `provider.example`; a
///   dot-less parent (`com`) is refused as a public suffix.
pub fn validate_provider_scope(rp_id: &str, origin: &str) -> Result<()> {
    let refuse = |why: String| Err(Error::Validation(format!("passkey scope: {why}")));
    let Ok(parsed) = url::Url::parse(origin) else {
        return refuse(format!("{origin:?} is not an origin"));
    };
    let serialized = parsed.origin().ascii_serialization();
    if serialized != origin {
        return refuse(format!(
            "{origin:?} is not a bare origin (expected {serialized:?})"
        ));
    }
    let loopback = crate::forwarding_setup::target::is_loopback_url(&parsed);
    match parsed.scheme() {
        "https" => {}
        "http" if loopback => {}
        _ => return refuse(format!("{origin:?} is not an https origin")),
    }
    let Some(url::Host::Domain(host)) = parsed.host() else {
        return refuse(format!(
            "{origin:?} has no domain name to scope an RP id to"
        ));
    };
    let rp = rp_id.to_ascii_lowercase();
    if rp.is_empty() || rp.starts_with('.') || rp.ends_with('.') {
        return refuse(format!("{rp_id:?} is not an RP id"));
    }
    let covers = host == rp || (host.ends_with(&format!(".{rp}")) && rp.contains('.'));
    if !covers {
        return refuse(format!("the RP id {rp_id:?} does not cover {origin:?}"));
    }
    Ok(())
}

async fn enroll_factor(
    config: &CredentialsConfig,
    account: &str,
    factor: EnrollFactor,
    inputs: &EnrollmentInputs,
) -> Result<EnrolledFactor> {
    match factor {
        EnrollFactor::Totp => enroll_totp(config, account, inputs).await,
        EnrollFactor::Passkey => enroll_passkey(config, account, inputs).await,
        EnrollFactor::EmailChannel => enroll_email_channel(account, inputs).await,
    }
}

async fn enroll_totp(
    config: &CredentialsConfig,
    account: &str,
    inputs: &EnrollmentInputs,
) -> Result<EnrolledFactor> {
    let label = inputs.totp_label.as_deref().unwrap_or("totp").to_string();
    let store = VaultTwoFactorStore::new(config.clone(), inputs.passphrase.as_str());
    ensure_label_free(&store, account, &label).await?;

    let Some(setup) = inputs.totp_setup.as_ref() else {
        let seed = inputs.totp_seed_base32.as_ref().ok_or_else(|| {
            Error::Validation(
                "totp enrollment requested but neither a setup step nor a setup key was provided"
                    .to_string(),
            )
        })?;
        let sealed_path = store.enroll_totp(account, &label, seed).await?;
        return Ok(EnrolledFactor::Totp {
            label,
            sealed_path,
            confirmed: false,
        });
    };

    // Seal first: if anything after this fails, the provider has not turned
    // TOTP on and the sealed copy is removed again.
    let seed = setup.read_seed().await?;
    let sealed_path = store.enroll_totp(account, &label, &seed).await?;
    drop(seed);
    let confirmed = async {
        // The confirmation code comes from the SEALED copy, through the same
        // audited authenticator unattended sign-ins use: a seed that did not
        // survive sealing cannot be confirmed.
        let audit: Arc<dyn AuditSink> =
            inputs.audit.clone().unwrap_or_else(|| Arc::new(NullAuditSink));
        let response = store
            .authenticator(account, &label, audit)
            .satisfy(&FactorChallenge::totp(account))
            .await
            .map_err(|e| {
                Error::LoginFlow(format!("cannot derive a code from the sealed seed: {e}"))
            })?;
        let code =
            Zeroizing::new(response.take_value().ok_or_else(|| {
                Error::LoginFlow("the derived code was already taken".to_string())
            })?);
        setup.confirm(&code).await
    }
    .await;
    if let Err(error) = confirmed {
        let _ = store.remove(account, &label).await;
        return Err(error);
    }
    Ok(EnrolledFactor::Totp {
        label,
        sealed_path,
        confirmed: true,
    })
}

async fn enroll_passkey(
    config: &CredentialsConfig,
    account: &str,
    inputs: &EnrollmentInputs,
) -> Result<EnrolledFactor> {
    let params = inputs.passkey.as_ref().ok_or_else(|| {
        Error::Validation(
            "passkey enrollment requested but no passkey parameters were provided".to_string(),
        )
    })?;
    let ceremony = inputs.passkey_ceremony.as_ref().ok_or_else(|| {
        Error::Validation(
            "passkey enrollment requested but no passkey ceremony was provided".to_string(),
        )
    })?;
    let store = VaultTwoFactorStore::new(config.clone(), inputs.passphrase.as_str());
    ensure_label_free(&store, account, &params.label).await?;

    let created = ceremony
        .create_passkey(PasskeyCeremonyRequest {
            account,
            rp_id: &params.rp_id,
            origin: &params.origin,
        })
        .await?;
    if created.rp_id != params.rp_id || created.origin != params.origin {
        return Err(Error::LoginFlow(format!(
            "the passkey ceremony returned a credential for {} at {}, not {} at {}",
            created.rp_id, created.origin, params.rp_id, params.origin
        )));
    }

    let sealed_path = store
        .enroll_passkey(
            account,
            &params.label,
            &created.credential,
            &created.credential_id,
            &created.rp_id,
            &created.origin,
        )
        .await?;

    Ok(EnrolledFactor::Passkey {
        label: params.label.clone(),
        credential_id_b64: data_encoding::BASE64URL_NOPAD.encode(&created.credential_id),
        public_key_sec1_b64: data_encoding::BASE64URL_NOPAD
            .encode(&created.credential.public_key_sec1),
        sealed_path,
    })
}

/// Refuse to enroll over an existing factor of `account` labelled `label`:
/// sealing would replace a factor the provider may still have active (a
/// refused TOTP confirmation would then remove both copies), and a passkey
/// the provider already registered could not be sealed afterwards.
async fn ensure_label_free(store: &VaultTwoFactorStore, account: &str, label: &str) -> Result<()> {
    if store.list(account).await?.iter().any(|factor| factor.label == label) {
        return Err(Error::Validation(format!(
            "account {account} already has a factor labelled {label:?}; remove it first \
             (`ah credentials 2fa remove`) or choose another label"
        )));
    }
    Ok(())
}

async fn enroll_email_channel(account: &str, inputs: &EnrollmentInputs) -> Result<EnrolledFactor> {
    let registrar = inputs.login_mailbox.as_ref().ok_or_else(|| {
        Error::Validation(
            "email_channel factor requested but no login-mailbox server was provided".to_string(),
        )
    })?;
    let mailbox = registrar.register(account).await?;
    Ok(EnrolledFactor::EmailChannel { mailbox })
}

async fn mint_issued_token(
    config: &CredentialsConfig,
    account: &str,
    inputs: &EnrollmentInputs,
) -> Result<EnrolledFactor> {
    let minter = inputs.token_minter.as_ref().ok_or_else(|| {
        Error::Validation(
            "mint_issued_token purpose requested but no setup-token minter seam was provided"
                .to_string(),
        )
    })?;
    let captured = minter.mint_and_store(config, account, &inputs.passphrase).await?;
    Ok(EnrolledFactor::IssuedToken {
        expires_at: captured.expires_at,
        mint_count: captured.mint_count,
    })
}

/// Record `kind`'s outcome in the progress sidecar, best-effort (see
/// [`complete_login_enrollment`]).
fn note_progress(
    dir: &Path,
    progress: &mut EnrollmentProgress,
    kind: EnrollmentFactorKind,
    established: bool,
) {
    if established {
        progress.mark_established(kind);
    } else {
        progress.mark_failed(kind);
    }
    if let Err(e) = persist_progress(dir, progress) {
        tracing::warn!(
            request_id = %progress.request_id,
            error = %e,
            "could not record the enrollment progress"
        );
    }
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
    fn intent_deserializes_from_the_m16_sidecar() {
        // The shape the REST server's M16 code wrote (snake_case autonomy).
        let json = br#"{
            "request_id": "req-1",
            "provider": "claude",
            "profile_path": "/home/alice/.local/share/agent-browser-profiles/claude-work",
            "owner": "org-1",
            "purpose": "mint_issued_token",
            "autonomy": "stored_factors",
            "enroll": ["passkey", "totp", "email_channel"]
        }"#;
        let intent = EnrollmentIntent::from_slice(json).expect("parse sidecar");
        assert_eq!(intent.request_id, "req-1");
        assert_eq!(intent.purpose, EnrollPurpose::MintIssuedToken);
        assert_eq!(intent.autonomy, AutonomyLevel::StoredFactors);
        assert_eq!(intent.account_name().unwrap(), "claude-work");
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
        assert!(!intent.is_actionable());
        assert_eq!(intent.account_name().unwrap(), "acct");
    }

    #[test]
    fn sidecar_round_trips_and_is_consumed() {
        let dir = tempfile::tempdir().unwrap();
        let intent = EnrollmentIntent {
            request_id: "req-3".into(),
            provider: "chatgpt".into(),
            account: String::new(),
            profile_path: "profiles/chatgpt-main".into(),
            owner: "org".into(),
            purpose: EnrollPurpose::PersistentAccount,
            autonomy: AutonomyLevel::StoredFactors,
            enroll: vec![EnrollFactor::Totp],
        };
        #[cfg_attr(not(unix), allow(unused_variables))]
        let path = persist_intent(dir.path(), &intent).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert_eq!(load_intent(dir.path(), "req-3").unwrap(), Some(intent));
        assert!(discard_intent(dir.path(), "req-3").unwrap());
        assert_eq!(load_intent(dir.path(), "req-3").unwrap(), None);
        assert!(!discard_intent(dir.path(), "req-3").unwrap());
    }

    #[test]
    fn sidecar_paths_cannot_escape_the_directory() {
        let dir = Path::new("/registry");
        for id in ["", ".", "..", "../x", "a/b", "a\\b"] {
            assert!(intent_sidecar_path(dir, id).is_err(), "{id:?}");
        }
    }

    #[test]
    fn provider_scope_accepts_the_origin_and_its_parent_rp_id() {
        for (rp_id, origin) in [
            ("chatgpt.com", "https://chatgpt.com"),
            ("chatgpt.com", "https://auth.chatgpt.com"),
            ("auth.chatgpt.com", "https://auth.chatgpt.com:8443"),
            ("localhost", "http://localhost:43123"),
        ] {
            assert!(
                validate_provider_scope(rp_id, origin).is_ok(),
                "{rp_id} at {origin}"
            );
        }
    }

    #[test]
    fn provider_scope_refuses_lookalikes_userinfo_and_insecure_origins() {
        for (rp_id, origin, why) in [
            (
                "chatgpt.com",
                "https://chatgpt.com.evil.example",
                "lookalike suffix",
            ),
            ("chatgpt.com", "https://evilchatgpt.com", "lookalike prefix"),
            (
                "chatgpt.com",
                "https://chatgpt.com@evil.example",
                "userinfo",
            ),
            (
                "evil.example",
                "https://chatgpt.com@evil.example",
                "userinfo, own RP",
            ),
            ("chatgpt.com", "https://chatgpt.com/", "trailing path"),
            ("chatgpt.com", "https://chatgpt.com/settings", "path"),
            (
                "chatgpt.com",
                "https://chatgpt.com:443",
                "explicit default port",
            ),
            ("chatgpt.com", "HTTPS://ChatGPT.com", "not serialized"),
            (
                "chatgpt.com",
                "http://chatgpt.com",
                "plain http off loopback",
            ),
            ("com", "https://chatgpt.com", "public suffix RP id"),
            (
                "auth.chatgpt.com",
                "https://chatgpt.com",
                "RP id below the host",
            ),
            ("127.0.0.1", "http://127.0.0.1:8080", "IP address"),
            ("", "https://chatgpt.com", "empty RP id"),
            ("chatgpt.com", "chatgpt.com", "not a URL"),
        ] {
            assert!(
                validate_provider_scope(rp_id, origin).is_err(),
                "{why}: {rp_id} at {origin}"
            );
        }
    }

    #[test]
    fn an_unnamed_account_is_refused() {
        let intent = EnrollmentIntent {
            request_id: "r".into(),
            provider: "claude".into(),
            account: String::new(),
            profile_path: String::new(),
            owner: String::new(),
            purpose: EnrollPurpose::PersistentAccount,
            autonomy: AutonomyLevel::StoredFactors,
            enroll: vec![],
        };
        assert!(intent.account_name().is_err());
    }
}

/// Whether a provider string names OpenAI or ChatGPT, including the aliases the Codex
/// login uses. Any such provider is refused by the automated enrolment drivers.
pub fn is_openai_provider(provider: &str) -> bool {
    matches!(
        provider.trim().to_ascii_lowercase().as_str(),
        "chatgpt" | "openai" | "codex"
    )
}

/// Refuses automated enrolment for an OpenAI or ChatGPT account (campaign boundary).
///
/// Passkey and authenticator setup, the email channel, and the consent-page token mint all
/// drive a provider's own pages. For OpenAI accounts that is the excluded act: the operator
/// creates factors at the provider by hand, and AH seals only what the operator supplies
/// (`specs/Codex-OAuth-Refresh.md`, § Scope and AUP Boundary). The gate sits here, below every
/// caller, so no path reaches the drivers for these providers.
pub fn refuse_openai_provider_drivers(intent: &EnrollmentIntent) -> Result<()> {
    let drives_pages =
        !intent.enroll.is_empty() || intent.purpose == EnrollPurpose::MintIssuedToken;
    if drives_pages && is_openai_provider(&intent.provider) {
        return Err(Error::Validation(format!(
            "automated enrolment is not available for OpenAI/ChatGPT accounts ({}): create the \
             factor at the provider by hand and seal it with `ah credentials 2fa add-totp`",
            intent.provider
        )));
    }
    Ok(())
}

#[cfg(test)]
mod openai_gate_tests {
    use super::*;

    #[test]
    fn aliases_are_recognised() {
        for p in ["chatgpt", "openai", "codex", " Codex "] {
            assert!(is_openai_provider(p), "{p}");
        }
        for p in ["claude", "gemini", "grok", "cursor", ""] {
            assert!(!is_openai_provider(p), "{p}");
        }
    }
}
