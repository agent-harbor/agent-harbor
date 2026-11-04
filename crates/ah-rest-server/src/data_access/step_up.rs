// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Step-up grants and the factors that prove them
//! (`specs/Sensitive-Data-Sources.md` § "Step-up").
//!
//! A **step-up grant** is a short-lived elevation bound to one UI credential
//! (one Electron GUI token or one WebUI session). It raises that credential's
//! read budget, satisfies `human-access = "step-up"`, and, as SDS6 implements
//! the milestone, lifts masking for that credential. Grants live in daemon
//! memory only, keyed by the credential's digest, so they end with the
//! credential, with the daemon, or after `[step-up] lifetime`.
//!
//! The **factors** are what a user proves a step-up with:
//!
//! - `os-user-presence`: the OS prompt of `ah_user_presence` (macOS
//!   LocalAuthentication, Windows Hello). Nothing is stored.
//! - `history-passphrase`: an Argon2id PHC verifier of the passphrase
//!   (`ah_auth::password`). Until the lockable history key exists, the
//!   passphrase guards step-up only; it does not yet wrap the history key.
//! - `passkey`: WebAuthn ES256 credentials registered for step-up, verified
//!   with `ah_auth::webauthn` plus the relying-party checks a step-up needs
//!   (ceremony type, origin, RP ID hash, user-presence flag, signature
//!   counter).
//!
//! The passphrase verifier and passkey public keys are kept in an owner-only
//! JSON file next to the daemon database ([`StepUpFactorStore`]). Neither is a
//! secret that unlocks anything by itself, but a process that can **replace**
//! the file can enroll its own factor; on Linux any same-user process can, and
//! that residual risk is recorded in the spec (key custody, SDS21, closes it).
//!
//! **Enrolling or changing a factor** requires a live step-up grant whenever
//! any method is already usable (a factor is enrolled, or the OS can confirm
//! presence). Only the very first factor on a host without OS presence (Linux)
//! is trust-on-first-use; it is audited and raises a notification.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use ah_config_types::data_sources::{HumanAccess, StepUpMethod};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::data_auth::UiCredentialId;

/// Shortest accepted history passphrase, in characters.
pub const MIN_PASSPHRASE_CHARS: usize = 8;
/// Longest accepted history passphrase, in bytes (bounds the Argon2 input).
pub const MAX_PASSPHRASE_BYTES: usize = 1024;

/// Failed step-up attempts allowed in [`ATTEMPT_WINDOW`] before every attempt
/// is refused until the window passes. Counted across all principals: a
/// same-user process can mint as many UI credentials as it likes, so a
/// per-credential count would not limit guessing.
pub const MAX_FAILED_ATTEMPTS: usize = 5;
/// The window failed attempts are counted over.
pub const ATTEMPT_WINDOW: Duration = Duration::from_secs(10 * 60);

/// How long a passkey challenge stays redeemable.
pub const PASSKEY_CHALLENGE_TTL: Duration = Duration::from_secs(120);
/// Outstanding passkey challenges at most.
const MAX_PASSKEY_CHALLENGES: usize = 256;
/// Registered step-up passkeys at most.
pub const MAX_PASSKEYS: usize = 16;

/// A live elevation of one UI credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepUpGrant {
    pub method: StepUpMethod,
    pub expires_at: Instant,
    /// The same instant on the wall clock, for audit records and the UI.
    pub expires_at_wall: SystemTime,
}

impl StepUpGrant {
    /// A grant proven by `method` at `now`, lasting `lifetime` (not yet live
    /// for any credential; see [`StepUpGrants::insert`]).
    pub fn new(method: StepUpMethod, lifetime: Duration, now: Instant) -> Self {
        Self {
            method,
            expires_at: now + lifetime,
            expires_at_wall: SystemTime::now() + lifetime,
        }
    }

    /// Whether this grant satisfies `human-access`. `locked` is enforced as a
    /// step-up proven with the history passphrase until the lockable history
    /// key exists.
    pub fn satisfies(&self, access: HumanAccess) -> bool {
        match access {
            HumanAccess::Open | HumanAccess::StepUp => true,
            HumanAccess::Locked => self.method == StepUpMethod::HistoryPassphrase,
        }
    }

    /// Seconds since the Unix epoch at which the grant ends.
    pub fn expires_at_unix(&self) -> i64 {
        self.expires_at_wall
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or_default()
    }
}

/// The daemon's live grants, one per UI credential.
#[derive(Debug, Default)]
pub struct StepUpGrants {
    grants: Mutex<HashMap<UiCredentialId, StepUpGrant>>,
}

impl StepUpGrants {
    pub fn new() -> Self {
        Self::default()
    }

    /// Grant `credential` an elevation proven by `method`, replacing any
    /// earlier one.
    pub fn grant(
        &self,
        credential: UiCredentialId,
        method: StepUpMethod,
        lifetime: Duration,
        now: Instant,
    ) -> StepUpGrant {
        let grant = StepUpGrant::new(method, lifetime, now);
        self.insert(credential, grant.clone(), now);
        grant
    }

    /// Make `grant` the live grant of `credential`, replacing any earlier
    /// one. The handler writes the grant's audit record first and inserts it
    /// only then, so no grant is ever live without its record.
    pub fn insert(&self, credential: UiCredentialId, grant: StepUpGrant, now: Instant) {
        if let Ok(mut grants) = self.grants.lock() {
            grants.retain(|_, existing| existing.expires_at > now);
            grants.insert(credential, grant);
        }
    }

    /// The live grant of `credential`, if any.
    pub fn live(&self, credential: &UiCredentialId, now: Instant) -> Option<StepUpGrant> {
        let mut grants = self.grants.lock().ok()?;
        match grants.get(credential) {
            Some(grant) if grant.expires_at > now => Some(grant.clone()),
            Some(_) => {
                grants.remove(credential);
                None
            }
            None => None,
        }
    }

    /// End `credential`'s grant. Returns whether one was live.
    pub fn revoke(&self, credential: &UiCredentialId, now: Instant) -> bool {
        self.grants
            .lock()
            .ok()
            .and_then(|mut grants| grants.remove(credential))
            .is_some_and(|grant| grant.expires_at > now)
    }
}

/// Failed step-up attempts, across all principals.
///
/// An attempt **counts as a failure from the moment it begins**
/// ([`Self::begin`]) until it succeeds. Verifying a passphrase takes tens of
/// milliseconds of Argon2id and an OS prompt up to two minutes, so a limiter
/// that only counted finished failures would let a caller start any number of
/// guesses in parallel before the first one was counted.
#[derive(Debug, Default)]
pub struct AttemptLimiter {
    state: Mutex<AttemptState>,
}

#[derive(Debug, Default)]
struct AttemptState {
    /// When each failed or still running attempt began, oldest first.
    attempts: Vec<Instant>,
    /// Until when the lockout alert for the current window has been sent.
    alerted_until: Option<Instant>,
}

impl AttemptState {
    fn expire(&mut self, now: Instant) {
        self.attempts.retain(|at| now.saturating_duration_since(*at) < ATTEMPT_WINDOW);
    }
}

/// An attempt in progress. It counts toward the lockout until
/// [`Self::succeeded`] releases it; [`Self::failed`] keeps it counted, and
/// dropping it unsettled (a malformed request, a server error, which prove
/// nothing either way) releases it.
#[derive(Debug)]
pub struct AttemptReservation<'a> {
    limiter: &'a AttemptLimiter,
    began: Instant,
    settled: bool,
}

impl AttemptReservation<'_> {
    /// The attempt verified: it does not count as a failure.
    pub fn succeeded(mut self) {
        self.settled = true;
        self.limiter.release(self.began);
    }

    /// The attempt failed and stays counted. Returns `true` exactly once per
    /// lockout window, when the failures reach the limit (the moment to alert
    /// the user).
    pub fn failed(mut self, now: Instant) -> bool {
        self.settled = true;
        let Ok(mut state) = self.limiter.state.lock() else {
            return false;
        };
        state.expire(now);
        if state.attempts.len() < MAX_FAILED_ATTEMPTS
            || state.alerted_until.is_some_and(|until| now < until)
        {
            return false;
        }
        state.alerted_until = Some(now + ATTEMPT_WINDOW);
        true
    }
}

impl Drop for AttemptReservation<'_> {
    fn drop(&mut self) {
        if !self.settled {
            self.limiter.release(self.began);
        }
    }
}

impl AttemptLimiter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Begin an attempt, or `Err(retry_after)` while the failed and running
    /// attempts of the window have reached [`MAX_FAILED_ATTEMPTS`]. The check
    /// and the reservation are one step under one lock.
    pub fn begin(&self, now: Instant) -> Result<AttemptReservation<'_>, Duration> {
        let Ok(mut state) = self.state.lock() else {
            return Err(ATTEMPT_WINDOW);
        };
        state.expire(now);
        if state.attempts.len() >= MAX_FAILED_ATTEMPTS {
            let oldest = state.attempts.first().copied().unwrap_or(now);
            return Err((oldest + ATTEMPT_WINDOW).saturating_duration_since(now));
        }
        state.attempts.push(now);
        Ok(AttemptReservation {
            limiter: self,
            began: now,
            settled: false,
        })
    }

    /// Stop counting the attempt that began at `began`.
    fn release(&self, began: Instant) {
        if let Ok(mut state) = self.state.lock() {
            if let Some(index) = state.attempts.iter().position(|at| *at == began) {
                state.attempts.remove(index);
            }
        }
    }
}

/// A passkey registered for step-up.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredPasskey {
    /// Base64url credential id.
    pub credential_id: String,
    /// Base64url SEC1 uncompressed P-256 public key.
    pub public_key: String,
    pub sign_count: u32,
    /// The relying-party id it was registered under (`localhost`).
    pub rp_id: String,
    /// A label the user gave it, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Unix seconds.
    pub created_at: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FactorsFile {
    version: u32,
    /// Argon2id PHC string of the history passphrase.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    passphrase: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    passkeys: Vec<StoredPasskey>,
}

const FACTORS_FILE_VERSION: u32 = 1;

/// Why the factor store refused an operation.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FactorError {
    #[error("{0}")]
    Invalid(String),
    #[error("the step-up factor file {0} is unreadable or malformed; fix or remove it")]
    Corrupt(String),
    #[error("could not save the step-up factors: {0}")]
    Io(String),
    /// A trust-on-first-use enrollment found a factor already enrolled: one
    /// was set up between the caller's check and its write.
    #[error("a step-up factor was set up meanwhile; step up before changing factors")]
    EnrolledMeanwhile,
}

/// The enrolled step-up factors: the passphrase verifier and the passkeys.
///
/// Backed by an owner-only JSON file when a path is given (the daemon), or by
/// memory only (tests and embedders). A file that exists but does not parse
/// makes the store **corrupt**: nothing verifies and nothing enrolls, so a
/// damaged file can neither unlock a step-up nor be replaced by a
/// trust-on-first-use enrollment without the user noticing.
#[derive(Debug)]
pub struct StepUpFactorStore {
    path: Option<PathBuf>,
    state: Mutex<Result<FactorsFile, String>>,
}

impl StepUpFactorStore {
    /// A store kept in memory only.
    pub fn in_memory() -> Self {
        Self {
            path: None,
            state: Mutex::new(Ok(FactorsFile {
                version: FACTORS_FILE_VERSION,
                ..FactorsFile::default()
            })),
        }
    }

    /// A store backed by `path`, loaded now. A missing file is an empty store.
    pub fn open(path: PathBuf) -> Self {
        let state = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice::<FactorsFile>(&bytes)
                .ok()
                .filter(|file| file.version == FACTORS_FILE_VERSION)
                .ok_or_else(|| path.display().to_string()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(FactorsFile {
                version: FACTORS_FILE_VERSION,
                ..FactorsFile::default()
            }),
            Err(_) => Err(path.display().to_string()),
        };
        Self {
            path: Some(path),
            state: Mutex::new(state),
        }
    }

    fn read<T>(&self, f: impl FnOnce(&FactorsFile) -> T) -> Result<T, FactorError> {
        let state = self
            .state
            .lock()
            .map_err(|_| FactorError::Io("the factor store is poisoned".to_string()))?;
        match &*state {
            Ok(file) => Ok(f(file)),
            Err(path) => Err(FactorError::Corrupt(path.clone())),
        }
    }

    fn update(
        &self,
        f: impl FnOnce(&mut FactorsFile) -> Result<(), FactorError>,
    ) -> Result<(), FactorError> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| FactorError::Io("the factor store is poisoned".to_string()))?;
        let file = match &mut *state {
            Ok(file) => file,
            Err(path) => return Err(FactorError::Corrupt(path.clone())),
        };
        let mut next = file.clone();
        f(&mut next)?;
        if let Some(path) = &self.path {
            write_private_json(path, &next)?;
        }
        *file = next;
        Ok(())
    }

    /// Whether the store is unusable (see the type documentation).
    pub fn is_corrupt(&self) -> bool {
        self.read(|_| ()).is_err()
    }

    /// Whether a history passphrase is set.
    pub fn has_passphrase(&self) -> bool {
        self.read(|file| file.passphrase.is_some()).unwrap_or(false)
    }

    /// The registered passkeys.
    pub fn passkeys(&self) -> Vec<StoredPasskey> {
        self.read(|file| file.passkeys.clone()).unwrap_or_default()
    }

    /// Whether any factor is enrolled. A corrupt store counts as enrolled, so
    /// it never opens the trust-on-first-use path.
    pub fn any_enrolled(&self) -> bool {
        self.read(|file| file.passphrase.is_some() || !file.passkeys.is_empty())
            .unwrap_or(true)
    }

    /// Set (or replace) the history passphrase.
    pub fn set_passphrase(&self, passphrase: &str) -> Result<(), FactorError> {
        self.set_passphrase_as(passphrase, Enrollment::Authorized)
    }

    /// Set (or replace) the history passphrase on `basis`. A
    /// [`Enrollment::FirstFactor`] write succeeds only while no factor is
    /// enrolled, checked under the same lock as the write, so two concurrent
    /// trust-on-first-use enrollments cannot both land.
    pub fn set_passphrase_as(
        &self,
        passphrase: &str,
        basis: Enrollment,
    ) -> Result<(), FactorError> {
        validate_passphrase(passphrase)?;
        let verifier = ah_auth::hash_password(passphrase)
            .map_err(|error| FactorError::Io(format!("hashing the passphrase failed: {error}")))?;
        self.update(|file| {
            basis.check(file)?;
            file.passphrase = Some(verifier);
            Ok(())
        })
    }

    /// Remove the history passphrase. Returns whether one was set.
    pub fn clear_passphrase(&self) -> Result<bool, FactorError> {
        let mut removed = false;
        self.update(|file| {
            removed = file.passphrase.take().is_some();
            Ok(())
        })?;
        Ok(removed)
    }

    /// Whether `passphrase` matches the stored verifier. `false` when none is
    /// set. Argon2id is deliberately slow; call it off the async workers.
    pub fn verify_passphrase(&self, passphrase: &str) -> Result<bool, FactorError> {
        let Some(verifier) = self.read(|file| file.passphrase.clone())? else {
            return Ok(false);
        };
        if passphrase.len() > MAX_PASSPHRASE_BYTES {
            return Ok(false);
        }
        Ok(ah_auth::verify_password(passphrase, &verifier).unwrap_or(false))
    }

    /// Register a passkey.
    pub fn add_passkey(&self, passkey: StoredPasskey) -> Result<(), FactorError> {
        self.add_passkey_as(passkey, Enrollment::Authorized)
    }

    /// Register a passkey on `basis` (see [`Self::set_passphrase_as`]).
    pub fn add_passkey_as(
        &self,
        passkey: StoredPasskey,
        basis: Enrollment,
    ) -> Result<(), FactorError> {
        self.update(|file| {
            basis.check(file)?;
            if file.passkeys.len() >= MAX_PASSKEYS {
                return Err(FactorError::Invalid(format!(
                    "at most {MAX_PASSKEYS} step-up passkeys can be registered"
                )));
            }
            if file
                .passkeys
                .iter()
                .any(|existing| existing.credential_id == passkey.credential_id)
            {
                return Err(FactorError::Invalid(
                    "this passkey is already registered".to_string(),
                ));
            }
            file.passkeys.push(passkey);
            Ok(())
        })
    }

    /// Record a passkey's new signature counter after a verified assertion.
    pub fn update_sign_count(
        &self,
        credential_id: &str,
        sign_count: u32,
    ) -> Result<(), FactorError> {
        self.update(|file| {
            if let Some(passkey) =
                file.passkeys.iter_mut().find(|passkey| passkey.credential_id == credential_id)
            {
                passkey.sign_count = sign_count;
            }
            Ok(())
        })
    }
}

/// On what authority a factor is enrolled or changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Enrollment {
    /// The caller holds a live step-up grant.
    Authorized,
    /// Trust on first use: valid only while no factor is enrolled.
    FirstFactor,
}

impl Enrollment {
    /// The audit record's `basis` for a change on this authority.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Authorized => "step-up-grant",
            Self::FirstFactor => "first-factor",
        }
    }

    fn check(self, file: &FactorsFile) -> Result<(), FactorError> {
        let enrolled = file.passphrase.is_some() || !file.passkeys.is_empty();
        if self == Self::FirstFactor && enrolled {
            return Err(FactorError::EnrolledMeanwhile);
        }
        Ok(())
    }
}

/// Check a new passphrase's length rules.
pub fn validate_passphrase(passphrase: &str) -> Result<(), FactorError> {
    if passphrase.chars().count() < MIN_PASSPHRASE_CHARS {
        return Err(FactorError::Invalid(format!(
            "the history passphrase must be at least {MIN_PASSPHRASE_CHARS} characters"
        )));
    }
    if passphrase.len() > MAX_PASSPHRASE_BYTES {
        return Err(FactorError::Invalid(format!(
            "the history passphrase must be at most {MAX_PASSPHRASE_BYTES} bytes"
        )));
    }
    Ok(())
}

/// Write `value` as JSON to `path`, owner-only, atomically (a temporary file in
/// the same directory, then a rename).
pub(crate) fn write_private_json<T: Serialize>(path: &Path, value: &T) -> Result<(), FactorError> {
    let bytes = serde_json::to_vec_pretty(value)
        .map_err(|error| FactorError::Io(format!("encoding the factors: {error}")))?;
    let dir = path
        .parent()
        .ok_or_else(|| FactorError::Io(format!("{} has no parent directory", path.display())))?;
    std::fs::create_dir_all(dir)
        .map_err(|error| FactorError::Io(format!("creating {}: {error}", dir.display())))?;
    let tmp = dir.join(format!(
        ".{}.tmp-{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("step-up-factors"),
        std::process::id()
    ));
    {
        use std::io::Write as _;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options
            .open(&tmp)
            .map_err(|error| FactorError::Io(format!("creating {}: {error}", tmp.display())))?;
        file.write_all(&bytes)
            .and_then(|()| file.sync_all())
            .map_err(|error| FactorError::Io(format!("writing {}: {error}", tmp.display())))?;
    }
    std::fs::rename(&tmp, path).map_err(|error| {
        let _ = std::fs::remove_file(&tmp);
        FactorError::Io(format!("replacing {}: {error}", path.display()))
    })
}

/// What a passkey challenge is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PasskeyPurpose {
    Register,
    StepUp,
}

#[derive(Debug, Clone)]
struct PendingChallenge {
    challenge: String,
    purpose: PasskeyPurpose,
    credential: UiCredentialId,
    rp_id: String,
    origin: String,
    expires_at: Instant,
}

/// A challenge handed to the UI for one WebAuthn ceremony.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssuedChallenge {
    pub challenge_id: String,
    pub challenge: String,
    pub rp_id: String,
}

/// Outstanding passkey challenges, each bound to the UI credential, purpose,
/// RP ID and origin it was issued for, and single use.
#[derive(Debug, Default)]
pub struct PasskeyChallenges {
    pending: Mutex<HashMap<String, PendingChallenge>>,
}

impl PasskeyChallenges {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn issue(
        &self,
        credential: UiCredentialId,
        purpose: PasskeyPurpose,
        rp_id: &str,
        origin: &str,
        now: Instant,
    ) -> Result<IssuedChallenge, FactorError> {
        let mut pending = self
            .pending
            .lock()
            .map_err(|_| FactorError::Io("the challenge store is poisoned".to_string()))?;
        pending.retain(|_, challenge| challenge.expires_at > now);
        if pending.len() >= MAX_PASSKEY_CHALLENGES {
            return Err(FactorError::Invalid(
                "too many outstanding passkey challenges; retry shortly".to_string(),
            ));
        }
        let challenge_id = uuid::Uuid::new_v4().to_string();
        let challenge = ah_auth::webauthn::generate_challenge();
        pending.insert(
            challenge_id.clone(),
            PendingChallenge {
                challenge: challenge.clone(),
                purpose,
                credential,
                rp_id: rp_id.to_string(),
                origin: origin.to_string(),
                expires_at: now + PASSKEY_CHALLENGE_TTL,
            },
        );
        Ok(IssuedChallenge {
            challenge_id,
            challenge,
            rp_id: rp_id.to_string(),
        })
    }

    /// Consume a challenge. It is removed whether or not it matches.
    fn take(
        &self,
        challenge_id: &str,
        credential: &UiCredentialId,
        purpose: PasskeyPurpose,
        now: Instant,
    ) -> Option<PendingChallenge> {
        let mut pending = self.pending.lock().ok()?;
        let challenge = pending.remove(challenge_id)?;
        (challenge.expires_at > now
            && &challenge.credential == credential
            && challenge.purpose == purpose)
            .then_some(challenge)
    }
}

/// The parts of a WebAuthn assertion the UI sends back.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PasskeyAssertion {
    pub credential_id: String,
    /// Base64url authenticatorData.
    pub authenticator_data: String,
    /// The clientDataJSON as text (base64url-decoded by the UI).
    pub client_data_json: String,
    /// Base64url DER ECDSA signature.
    pub signature: String,
}

/// The parts of a WebAuthn registration the UI sends back (attestation
/// `none`: the public key is trusted as the enrolling, already authorized UI
/// presents it).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PasskeyRegistration {
    pub credential_id: String,
    /// Base64url SubjectPublicKeyInfo DER (`AuthenticatorAttestationResponse.getPublicKey()`)
    /// or a raw SEC1 uncompressed P-256 point.
    pub public_key: String,
    pub client_data_json: String,
    #[serde(default)]
    pub label: Option<String>,
}

#[derive(Deserialize)]
struct ClientData {
    #[serde(rename = "type")]
    ceremony: String,
    challenge: String,
    origin: String,
}

fn check_client_data(
    client_data_json: &str,
    ceremony: &str,
    pending: &PendingChallenge,
) -> Result<(), String> {
    let data: ClientData = serde_json::from_str(client_data_json)
        .map_err(|_| "the clientDataJSON is malformed".to_string())?;
    if data.ceremony != ceremony {
        return Err(format!(
            "the ceremony is {:?}, not {ceremony:?}",
            data.ceremony
        ));
    }
    if data.challenge != pending.challenge {
        return Err("the challenge does not match".to_string());
    }
    if data.origin != pending.origin {
        return Err("the origin does not match".to_string());
    }
    Ok(())
}

/// The SEC1 uncompressed point of a P-256 key given as SPKI DER or as SEC1.
fn sec1_public_key(encoded: &str) -> Result<String, String> {
    use p256::pkcs8::DecodePublicKey as _;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(encoded.trim_end_matches('='))
        .map_err(|_| "the public key is not base64url".to_string())?;
    let key = if bytes.first() == Some(&0x04) && bytes.len() == 65 {
        p256::PublicKey::from_sec1_bytes(&bytes)
            .map_err(|_| "the public key is not a P-256 point")?
    } else {
        p256::PublicKey::from_public_key_der(&bytes)
            .map_err(|_| "the public key is not an ES256 (P-256) SubjectPublicKeyInfo")?
    };
    use p256::elliptic_curve::sec1::ToEncodedPoint as _;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(key.to_encoded_point(false).as_bytes()))
}

/// Verify a registration against its challenge and produce the record to store.
pub fn verify_registration(
    challenges: &PasskeyChallenges,
    challenge_id: &str,
    credential: &UiCredentialId,
    registration: &PasskeyRegistration,
    now: Instant,
) -> Result<StoredPasskey, String> {
    let pending = challenges
        .take(challenge_id, credential, PasskeyPurpose::Register, now)
        .ok_or_else(|| {
            "the registration challenge is unknown, expired or already used".to_string()
        })?;
    check_client_data(&registration.client_data_json, "webauthn.create", &pending)?;
    if registration.credential_id.is_empty() || registration.credential_id.len() > 1024 {
        return Err("the credential id is missing or too long".to_string());
    }
    let public_key = sec1_public_key(&registration.public_key)?;
    let label = registration
        .label
        .as_deref()
        .map(str::trim)
        .filter(|label| !label.is_empty())
        .map(|label| label.chars().take(64).collect());
    Ok(StoredPasskey {
        credential_id: registration.credential_id.clone(),
        public_key,
        sign_count: 0,
        rp_id: pending.rp_id,
        label,
        created_at: chrono::Utc::now().timestamp(),
    })
}

/// Verify a step-up assertion against its challenge and the registered
/// passkeys. Returns the credential id and its new signature counter.
pub fn verify_assertion(
    challenges: &PasskeyChallenges,
    challenge_id: &str,
    credential: &UiCredentialId,
    assertion: &PasskeyAssertion,
    passkeys: &[StoredPasskey],
    now: Instant,
) -> Result<(String, u32), String> {
    let pending = challenges
        .take(challenge_id, credential, PasskeyPurpose::StepUp, now)
        .ok_or_else(|| "the step-up challenge is unknown, expired or already used".to_string())?;
    check_client_data(&assertion.client_data_json, "webauthn.get", &pending)?;
    let stored = passkeys
        .iter()
        .find(|passkey| {
            passkey.credential_id == assertion.credential_id && passkey.rp_id == pending.rp_id
        })
        .ok_or_else(|| "the passkey is not registered for step-up".to_string())?;

    // authenticatorData: rpIdHash (32) || flags (1) || signCount (4)
    // (https://www.w3.org/TR/webauthn-2/#sctn-authenticator-data).
    let auth_data = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(assertion.authenticator_data.trim_end_matches('='))
        .map_err(|_| "the authenticator data is not base64url".to_string())?;
    if auth_data.len() < 37 {
        return Err("the authenticator data is too short".to_string());
    }
    let rp_id_hash: [u8; 32] = Sha256::digest(pending.rp_id.as_bytes()).into();
    if auth_data[..32] != rp_id_hash {
        return Err("the assertion is for another relying party".to_string());
    }
    const USER_PRESENT: u8 = 0x01;
    if auth_data[32] & USER_PRESENT == 0 {
        return Err("the authenticator did not confirm user presence".to_string());
    }

    let registered = ah_auth::RegisteredCredential {
        credential_id: stored.credential_id.clone(),
        public_key: stored.public_key.clone(),
        sign_count: stored.sign_count,
    };
    let response = ah_auth::AssertionResponse {
        credential_id: assertion.credential_id.clone(),
        authenticator_data: assertion.authenticator_data.trim_end_matches('=').to_string(),
        client_data_json: assertion.client_data_json.clone(),
        signature: assertion.signature.trim_end_matches('=').to_string(),
    };
    let sign_count =
        ah_auth::webauthn::verify_assertion(&registered, &pending.challenge, &response)
            .map_err(|error| error.to_string())?;
    // A counter that does not advance signals a cloned authenticator
    // (§6.1.1); authenticators that do not count report zero every time.
    if (sign_count != 0 || stored.sign_count != 0) && sign_count <= stored.sign_count {
        return Err("the passkey's signature counter did not advance".to_string());
    }
    Ok((stored.credential_id.clone(), sign_count))
}

/// The relying-party id and origin for a passkey ceremony on a request to
/// `host` (the `Host` header). WebAuthn requires a domain as the RP ID, so a
/// WebUI opened at `127.0.0.1` cannot use a passkey; `localhost` can
/// (<https://www.w3.org/TR/webauthn-2/#rp-id>).
pub fn passkey_relying_party(host: &str) -> Result<(String, String), String> {
    let host = host.trim();
    let name = match host.rsplit_once(':') {
        Some((name, port)) if !name.ends_with(']') && port.chars().all(|c| c.is_ascii_digit()) => {
            name
        }
        _ => host,
    };
    if name.eq_ignore_ascii_case("localhost") {
        Ok((
            "localhost".to_string(),
            format!("http://{}", host.to_ascii_lowercase()),
        ))
    } else {
        Err(
            "passkeys need a WebUI opened at http://localhost:<port>; an IP address cannot be a \
             WebAuthn relying party"
                .to_string(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_auth::webauthn::VirtualAuthenticator;

    fn credential(byte: u8) -> UiCredentialId {
        UiCredentialId::from_digest([byte; 32])
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_grant_is_bound_to_one_credential_and_expires() {
        let grants = StepUpGrants::new();
        let now = Instant::now();
        let grant = grants.grant(
            credential(1),
            StepUpMethod::Passkey,
            Duration::from_secs(60),
            now,
        );
        assert_eq!(grants.live(&credential(1), now), Some(grant.clone()));
        assert_eq!(
            grants.live(&credential(2), now),
            None,
            "another credential has none"
        );
        assert_eq!(
            grants.live(&credential(1), now + Duration::from_secs(60)),
            None
        );
        assert!(grant.satisfies(HumanAccess::StepUp));
        assert!(
            !grant.satisfies(HumanAccess::Locked),
            "locked needs the passphrase"
        );
        let passphrase = grants.grant(
            credential(3),
            StepUpMethod::HistoryPassphrase,
            Duration::from_secs(60),
            now,
        );
        assert!(passphrase.satisfies(HumanAccess::Locked));
        assert!(grants.revoke(&credential(3), now));
        assert!(!grants.revoke(&credential(3), now));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_attempt_limiter_locks_out_after_five_failures() {
        let limiter = AttemptLimiter::new();
        let now = Instant::now();
        for attempt in 1..=MAX_FAILED_ATTEMPTS {
            let reservation = limiter.begin(now).expect("below the limit");
            assert_eq!(reservation.failed(now), attempt == MAX_FAILED_ATTEMPTS);
        }
        assert!(limiter.begin(now).is_err());
        let later = now + ATTEMPT_WINDOW;
        let reservation = limiter.begin(later).expect("the window passes");
        reservation.succeeded();
    }

    #[test]
    #[serial_test::parallel(env)]
    fn running_attempts_count_until_they_succeed_and_unsettled_ones_are_released() {
        let limiter = AttemptLimiter::new();
        let now = Instant::now();
        // Five attempts in flight at once: a sixth cannot start, so parallel
        // guesses get no more tries than sequential ones.
        let running: Vec<_> = (0..MAX_FAILED_ATTEMPTS)
            .map(|_| limiter.begin(now).expect("below the limit"))
            .collect();
        assert!(limiter.begin(now).is_err(), "running attempts count");
        let mut running = running.into_iter();
        running.next().expect("one").succeeded();
        drop(running.next().expect("two"));
        // A success and an unsettled (malformed or failed-server) attempt
        // free their slots; the three failures stay counted.
        for reservation in running {
            assert!(!reservation.failed(now));
        }
        let fourth = limiter.begin(now).expect("two slots are free");
        assert!(!fourth.failed(now));
        let fifth = limiter.begin(now).expect("one slot is free");
        assert!(fifth.failed(now), "the fifth failure alerts");
        assert!(limiter.begin(now).is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_passphrase_verifier_persists_owner_only_and_verifies() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("step-up-factors.json");
        let store = StepUpFactorStore::open(path.clone());
        assert!(!store.any_enrolled());
        assert!(matches!(
            store.set_passphrase("short"),
            Err(FactorError::Invalid(_))
        ));
        store.set_passphrase("correct horse battery").expect("set");
        assert!(store.verify_passphrase("correct horse battery").expect("verify"));
        assert!(!store.verify_passphrase("wrong horse battery").expect("verify"));
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(
            !text.contains("correct horse"),
            "only the verifier is stored"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).expect("meta").permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let reopened = StepUpFactorStore::open(path);
        assert!(reopened.verify_passphrase("correct horse battery").expect("verify"));
        assert!(reopened.clear_passphrase().expect("clear"));
        assert!(!reopened.any_enrolled());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_first_factor_enrollment_lands_only_while_none_is_enrolled() {
        let store = StepUpFactorStore::in_memory();
        store
            .set_passphrase_as("first invented passphrase", Enrollment::FirstFactor)
            .expect("nothing enrolled yet");
        assert_eq!(
            store.set_passphrase_as("second invented passphrase", Enrollment::FirstFactor),
            Err(FactorError::EnrolledMeanwhile),
            "a racing first-factor write must not replace the first"
        );
        assert!(store.verify_passphrase("first invented passphrase").expect("verify"));
        let registered = VirtualAuthenticator::new("localhost").registered_credential();
        let passkey = StoredPasskey {
            credential_id: registered.credential_id,
            public_key: registered.public_key,
            sign_count: 0,
            rp_id: "localhost".into(),
            label: None,
            created_at: 0,
        };
        assert_eq!(
            store.add_passkey_as(passkey.clone(), Enrollment::FirstFactor),
            Err(FactorError::EnrolledMeanwhile)
        );
        store.add_passkey_as(passkey, Enrollment::Authorized).expect("with a grant");
        store
            .set_passphrase_as("second invented passphrase", Enrollment::Authorized)
            .expect("with a grant");
        assert!(store.verify_passphrase("second invented passphrase").expect("verify"));
    }

    /// The placeholder a sandbox launch writes where no factor file exists
    /// (`ah_domain_types::agent_harbor_state::EMPTY_STEP_UP_FACTORS`, SDS7
    /// review) loads as an empty, usable store, exactly like a missing file:
    /// not corrupt (which would refuse every step-up), nothing enrolled, and
    /// first-factor enrollment still open to the user.
    #[test]
    #[serial_test::parallel(env)]
    fn the_sandbox_placeholder_factor_file_is_an_empty_store() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(ah_domain_types::agent_harbor_state::STEP_UP_FACTORS_FILE_NAME);
        std::fs::write(
            &path,
            ah_domain_types::agent_harbor_state::EMPTY_STEP_UP_FACTORS,
        )
        .expect("write");
        let store = StepUpFactorStore::open(path.clone());
        assert!(!store.is_corrupt());
        assert!(!store.any_enrolled());
        assert!(!store.has_passphrase());
        assert!(store.passkeys().is_empty());
        assert!(
            !store.verify_passphrase("correct horse battery").expect("verify"),
            "the placeholder verifies nothing"
        );
        store
            .set_passphrase_as("correct horse battery", Enrollment::FirstFactor)
            .expect("first-factor enrollment over the placeholder");
        assert!(
            StepUpFactorStore::open(path)
                .verify_passphrase("correct horse battery")
                .expect("verify")
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_corrupt_factor_file_verifies_nothing_and_enrolls_nothing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("step-up-factors.json");
        std::fs::write(&path, b"{not json").expect("write");
        let store = StepUpFactorStore::open(path);
        assert!(store.is_corrupt());
        assert!(
            store.any_enrolled(),
            "a corrupt store never opens first-factor enrollment"
        );
        assert!(matches!(
            store.set_passphrase("correct horse battery"),
            Err(FactorError::Corrupt(_))
        ));
        assert!(store.verify_passphrase("anything at all").is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_passkey_registers_and_steps_up_once_per_challenge() {
        let challenges = PasskeyChallenges::new();
        let store = StepUpFactorStore::in_memory();
        let now = Instant::now();
        let (rp_id, origin) = passkey_relying_party("localhost:3001").expect("rp");
        assert_eq!(origin, "http://localhost:3001");
        let mut authenticator = VirtualAuthenticator::new(&rp_id);
        let registered = authenticator.registered_credential();

        let issued = challenges
            .issue(
                credential(1),
                PasskeyPurpose::Register,
                &rp_id,
                &origin,
                now,
            )
            .expect("issue");
        let registration = PasskeyRegistration {
            credential_id: registered.credential_id.clone(),
            public_key: registered.public_key.clone(),
            client_data_json: format!(
                r#"{{"type":"webauthn.create","challenge":"{}","origin":"{origin}"}}"#,
                issued.challenge
            ),
            label: Some("test key".into()),
        };
        let stored = verify_registration(
            &challenges,
            &issued.challenge_id,
            &credential(1),
            &registration,
            now,
        )
        .expect("register");
        store.add_passkey(stored).expect("store");
        assert!(
            store.add_passkey(store.passkeys()[0].clone()).is_err(),
            "no duplicates"
        );

        let issued = challenges
            .issue(credential(1), PasskeyPurpose::StepUp, &rp_id, &origin, now)
            .expect("issue");
        let signed = authenticator.sign_assertion(&issued.challenge, &origin);
        let assertion = PasskeyAssertion {
            credential_id: signed.credential_id.clone(),
            authenticator_data: signed.authenticator_data.clone(),
            client_data_json: signed.client_data_json.clone(),
            signature: signed.signature.clone(),
        };
        // Another credential cannot redeem this credential's challenge, and
        // the attempt consumes it.
        assert!(
            verify_assertion(
                &challenges,
                &issued.challenge_id,
                &credential(2),
                &assertion,
                &store.passkeys(),
                now
            )
            .is_err()
        );
        let issued = challenges
            .issue(credential(1), PasskeyPurpose::StepUp, &rp_id, &origin, now)
            .expect("issue");
        let signed = authenticator.sign_assertion(&issued.challenge, &origin);
        let assertion = PasskeyAssertion {
            credential_id: signed.credential_id.clone(),
            authenticator_data: signed.authenticator_data.clone(),
            client_data_json: signed.client_data_json.clone(),
            signature: signed.signature.clone(),
        };
        let (id, count) = verify_assertion(
            &challenges,
            &issued.challenge_id,
            &credential(1),
            &assertion,
            &store.passkeys(),
            now,
        )
        .expect("assert");
        store.update_sign_count(&id, count).expect("count");
        assert!(
            verify_assertion(
                &challenges,
                &issued.challenge_id,
                &credential(1),
                &assertion,
                &store.passkeys(),
                now
            )
            .is_err(),
            "a challenge is single use"
        );

        // A replayed counter is refused.
        let issued = challenges
            .issue(credential(1), PasskeyPurpose::StepUp, &rp_id, &origin, now)
            .expect("issue");
        authenticator.set_sign_count(count - 1);
        let signed = authenticator.sign_assertion(&issued.challenge, &origin);
        let assertion = PasskeyAssertion {
            credential_id: signed.credential_id,
            authenticator_data: signed.authenticator_data,
            client_data_json: signed.client_data_json,
            signature: signed.signature,
        };
        let refused = verify_assertion(
            &challenges,
            &issued.challenge_id,
            &credential(1),
            &assertion,
            &store.passkeys(),
            now,
        );
        assert!(refused.unwrap_err().contains("counter"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn an_assertion_from_another_origin_or_relying_party_is_refused() {
        let challenges = PasskeyChallenges::new();
        let now = Instant::now();
        let mut authenticator = VirtualAuthenticator::new("evil.example");
        let registered = authenticator.registered_credential();
        let passkeys = vec![StoredPasskey {
            credential_id: registered.credential_id.clone(),
            public_key: registered.public_key.clone(),
            sign_count: 0,
            rp_id: "localhost".into(),
            label: None,
            created_at: 0,
        }];
        let issued = challenges
            .issue(
                credential(1),
                PasskeyPurpose::StepUp,
                "localhost",
                "http://localhost:3001",
                now,
            )
            .expect("issue");
        let signed = authenticator.sign_assertion(&issued.challenge, "http://localhost:3001");
        let assertion = PasskeyAssertion {
            credential_id: signed.credential_id,
            authenticator_data: signed.authenticator_data,
            client_data_json: signed.client_data_json,
            signature: signed.signature,
        };
        let refused = verify_assertion(
            &challenges,
            &issued.challenge_id,
            &credential(1),
            &assertion,
            &passkeys,
            now,
        );
        assert!(refused.unwrap_err().contains("relying party"));

        let issued = challenges
            .issue(
                credential(1),
                PasskeyPurpose::StepUp,
                "localhost",
                "http://localhost:3001",
                now,
            )
            .expect("issue");
        let signed = VirtualAuthenticator::new("localhost")
            .sign_assertion(&issued.challenge, "http://localhost:9999");
        let assertion = PasskeyAssertion {
            credential_id: signed.credential_id,
            authenticator_data: signed.authenticator_data,
            client_data_json: signed.client_data_json,
            signature: signed.signature,
        };
        let refused = verify_assertion(
            &challenges,
            &issued.challenge_id,
            &credential(1),
            &assertion,
            &passkeys,
            now,
        );
        assert!(refused.unwrap_err().contains("origin"));
    }

    /// An ES256 assertion signed by hand with chosen authenticator `flags`,
    /// so a test can clear the user-present bit, which the virtual
    /// authenticator always sets. The layout follows
    /// <https://www.w3.org/TR/webauthn-2/#sctn-authenticator-data> and the
    /// signature covers `authenticatorData || SHA-256(clientDataJSON)`
    /// (<https://www.w3.org/TR/webauthn-2/#sctn-op-get-assertion>).
    fn hand_signed_assertion(
        key: &p256::ecdsa::SigningKey,
        credential_id: &str,
        challenge: &str,
        origin: &str,
        flags: u8,
        sign_count: u32,
    ) -> PasskeyAssertion {
        use p256::ecdsa::signature::Signer as _;
        let client_data_json =
            format!(r#"{{"type":"webauthn.get","challenge":"{challenge}","origin":"{origin}"}}"#);
        let mut auth_data = Sha256::digest(b"localhost").to_vec();
        auth_data.push(flags);
        auth_data.extend_from_slice(&sign_count.to_be_bytes());
        let mut signed = auth_data.clone();
        signed.extend_from_slice(&Sha256::digest(client_data_json.as_bytes()));
        let signature: p256::ecdsa::Signature = key.sign(&signed);
        let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        PasskeyAssertion {
            credential_id: credential_id.to_string(),
            authenticator_data: b64.encode(&auth_data),
            client_data_json,
            signature: b64.encode(signature.to_der().as_bytes()),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn an_assertion_without_the_user_present_flag_is_refused() {
        let key = p256::ecdsa::SigningKey::random(&mut rand::thread_rng());
        let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let passkeys = vec![StoredPasskey {
            credential_id: "hand-signed-credential".into(),
            public_key: b64.encode(key.verifying_key().to_encoded_point(false).as_bytes()),
            sign_count: 0,
            rp_id: "localhost".into(),
            label: None,
            created_at: 0,
        }];
        let challenges = PasskeyChallenges::new();
        let now = Instant::now();
        let origin = "http://localhost:3001";
        let attempt = |flags: u8, sign_count: u32| {
            let issued = challenges
                .issue(
                    credential(1),
                    PasskeyPurpose::StepUp,
                    "localhost",
                    origin,
                    now,
                )
                .expect("issue");
            let assertion = hand_signed_assertion(
                &key,
                "hand-signed-credential",
                &issued.challenge,
                origin,
                flags,
                sign_count,
            );
            verify_assertion(
                &challenges,
                &issued.challenge_id,
                &credential(1),
                &assertion,
                &passkeys,
                now,
            )
        };
        // UV without UP: a verified-but-not-present assertion grants nothing.
        let refused = attempt(0x04, 1).expect_err("no user presence");
        assert!(refused.contains("user presence"), "{refused}");
        // The same signer with UP set verifies, so the refusal above is the
        // flag and not a bad signature.
        assert_eq!(
            attempt(0x01, 1).expect("user present"),
            ("hand-signed-credential".to_string(), 1)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn an_expired_passkey_challenge_is_refused() {
        let challenges = PasskeyChallenges::new();
        let now = Instant::now();
        let origin = "http://localhost:3001";
        let mut authenticator = VirtualAuthenticator::new("localhost");
        let registered = authenticator.registered_credential();
        let passkeys = vec![StoredPasskey {
            credential_id: registered.credential_id.clone(),
            public_key: registered.public_key.clone(),
            sign_count: 0,
            rp_id: "localhost".into(),
            label: None,
            created_at: 0,
        }];
        let redeem_at = |at: Instant, authenticator: &mut VirtualAuthenticator| {
            let issued = challenges
                .issue(
                    credential(1),
                    PasskeyPurpose::StepUp,
                    "localhost",
                    origin,
                    now,
                )
                .expect("issue");
            let signed = authenticator.sign_assertion(&issued.challenge, origin);
            verify_assertion(
                &challenges,
                &issued.challenge_id,
                &credential(1),
                &PasskeyAssertion {
                    credential_id: signed.credential_id,
                    authenticator_data: signed.authenticator_data,
                    client_data_json: signed.client_data_json,
                    signature: signed.signature,
                },
                &passkeys,
                at,
            )
        };
        let expired = redeem_at(now + PASSKEY_CHALLENGE_TTL, &mut authenticator)
            .expect_err("the challenge has expired");
        assert!(expired.contains("expired"), "{expired}");
        redeem_at(
            now + PASSKEY_CHALLENGE_TTL - Duration::from_secs(1),
            &mut authenticator,
        )
        .expect("still fresh");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn only_localhost_is_a_passkey_relying_party() {
        assert!(passkey_relying_party("localhost").is_ok());
        assert!(passkey_relying_party("LOCALHOST:8080").is_ok());
        assert!(passkey_relying_party("127.0.0.1:3001").is_err());
        assert!(passkey_relying_party("[::1]:3001").is_err());
        assert!(passkey_relying_party("example.com").is_err());
    }
}
