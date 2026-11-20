// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The WebUI passkey of the OSS single-user hub (`specs/Self-Hosted-Fleet.md`
//! §3.9, step 2b): the sign-in mode, the relying party, the passkey store, the
//! single-use challenges and the WebAuthn ceremony checks.
//!
//! A passkey is a WebAuthn credential bound to the hub's public origin. The
//! relying-party ID and origin come from one rendered setting,
//! `webui.assigned-name`, through [`detect_passkey_relying_party`]; nothing in a
//! request or in the OS hostname sets them. Only public material is stored
//! ([`PasskeyStore`]): a credential id, a SEC1 public key and a signature
//! counter. Challenges and sign-in tickets live in memory and are single use
//! ([`SingleUseBook`]).
//!
//! Assertions are ES256 only. Attestation statements are parsed for the key
//! but not verified: the hub needs the key the same authenticator signs with
//! later, not a trust chain to a manufacturer.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::{
    Json,
    extract::{ConnectInfo, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use p256::{
    EncodedPoint,
    ecdsa::{Signature, VerifyingKey, signature::Verifier as _},
};
use rand::RngCore as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::data_access::step_up::write_private_json;
use crate::handlers::api_key_session::error as json_error;
use crate::state::AppState;
use crate::webui_password::SignInAttempt;

/// `GET` route that reports which sign-in methods the hub offers.
pub const SIGN_IN_METHODS_PATH: &str = "/api/v1/auth/webui/sign-in";
/// `POST` route that returns passkey sign-in options (a challenge).
pub const PASSKEY_SIGN_IN_OPTIONS_PATH: &str = "/api/v1/auth/passkey/sign-in/options";
/// `POST` route that verifies a passkey assertion and signs the browser in.
pub const PASSKEY_SIGN_IN_PATH: &str = "/api/v1/auth/passkey/sign-in/session";
/// `POST` route that returns registration options. It needs a WebUI session.
pub const PASSKEY_REGISTRATION_OPTIONS_PATH: &str = "/api/v1/auth/passkey/registration/options";
/// `POST` route that verifies a registration and stores the passkey. It needs a
/// WebUI session.
pub const PASSKEY_REGISTRATION_PATH: &str = "/api/v1/auth/passkey/registration";

/// The file that holds the enrolled passkeys, beside the daemon database.
pub const PASSKEY_FILE_NAME: &str = "webui-passkeys.json";
/// Format version of [`PasskeyFile`].
const PASSKEY_FILE_VERSION: u32 = 1;
/// How long an issued challenge or sign-in ticket may be redeemed.
pub const CHALLENGE_TTL: Duration = Duration::from_secs(5 * 60);
/// Challenges and tickets outstanding at once. A new one beyond this is refused.
pub const MAX_OUTSTANDING: usize = 64;
/// The WebAuthn timeout the hub asks the browser for, in milliseconds.
const CEREMONY_TIMEOUT_MS: u64 = 300_000;
/// The user handle of the single owner of the hub.
const OWNER_USER_HANDLE: &[u8] = b"owner";

/// The sign-in methods the hub offers (`webui.sign-in`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WebuiSignInMode {
    /// The password alone (the default, and the only method before step 2b).
    #[default]
    Password,
    /// A passkey alone.
    Passkey,
    /// The password and a passkey, both required in one sign-in flow.
    PasswordAndPasskey,
}

impl WebuiSignInMode {
    /// The configuration spelling, `webui.sign-in`.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "password" => Some(Self::Password),
            "passkey" => Some(Self::Passkey),
            "password+passkey" => Some(Self::PasswordAndPasskey),
            _ => None,
        }
    }

    /// The configuration spelling of this mode.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Password => "password",
            Self::Passkey => "passkey",
            Self::PasswordAndPasskey => "password+passkey",
        }
    }

    /// Whether the password step is offered.
    pub fn offers_password(self) -> bool {
        !matches!(self, Self::Passkey)
    }

    /// Whether the passkey step is offered.
    pub fn offers_passkey(self) -> bool {
        !matches!(self, Self::Password)
    }

    /// Whether the password step hands over a sign-in ticket for the passkey
    /// step, rather than minting the session itself.
    pub fn needs_ticket(self) -> bool {
        matches!(self, Self::PasswordAndPasskey)
    }
}

/// The relying party of the hub's passkeys: the assigned home name, which is the
/// RP ID, and the `https` origin under it (OQ-PWL1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasskeyRelyingParty {
    host: String,
}

impl PasskeyRelyingParty {
    /// The relying party whose RP ID is `host` and whose origin is
    /// `https://{host}`: the hosted deployment's canonical origin
    /// (`crate::person_passkey::hosted_relying_party`, which checks it).
    pub(crate) fn for_host(host: String) -> Self {
        Self { host }
    }

    /// The WebAuthn RP ID: the host name, without scheme or port.
    pub fn rp_id(&self) -> &str {
        &self.host
    }

    /// The RP origin a browser must report in `clientDataJSON`.
    pub fn origin(&self) -> String {
        format!("https://{}", self.host)
    }
}

/// The single function that yields the passkey relying party.
///
/// Its input is the resolved user configuration, and the only value it reads is
/// `webui.assigned-name`, the name the inventory assigned to this hub
/// (`<name>.home.arpa`). It is rendered into the configuration by a source that
/// is still pending (OQ-PWL1), so until it is, the value is absent and this
/// returns `None`. `None` means passkey sign-in and enrolment are off, and the
/// password path is unchanged. It never falls back to the OS hostname, `Host`,
/// or any request header.
pub fn detect_passkey_relying_party(resolved: &serde_json::Value) -> Option<PasskeyRelyingParty> {
    let name = resolved.pointer("/webui/assigned-name")?.as_str()?;
    is_home_arpa_name(name).then(|| PasskeyRelyingParty {
        host: name.to_string(),
    })
}

/// Whether `name` is a lowercase DNS name under `home.arpa` (RFC 8375) with at
/// least one label before it, and no port, scheme or path.
fn is_home_arpa_name(name: &str) -> bool {
    let Some(prefix) = name.strip_suffix(".home.arpa") else {
        return false;
    };
    if name.len() > 253 || prefix.is_empty() {
        return false;
    }
    prefix.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    })
}

/// The passkey part of the WebUI sign-in: its mode, its relying party (`None`
/// when the name is not set), and where the passkeys are kept.
#[derive(Debug, Clone, Default)]
pub struct WebuiSignInConfig {
    /// The sign-in mode (`webui.sign-in`).
    pub mode: WebuiSignInMode,
    /// The relying party, from [`detect_passkey_relying_party`].
    pub relying_party: Option<PasskeyRelyingParty>,
    /// The owner-only file of enrolled passkeys (`None`: none can be enrolled).
    pub passkey_file: Option<PathBuf>,
}

impl WebuiSignInConfig {
    /// Whether passkey sign-in is on: the mode offers it and a relying party is
    /// known. Every passkey route refuses otherwise.
    pub fn passkey_offered(&self) -> bool {
        self.mode.offers_passkey() && self.relying_party.is_some()
    }

    /// Whether a passkey can be enrolled: a relying party is known. Enrolment is
    /// allowed in every mode, so the first passkey is registered while the hub is
    /// still in `password` mode (Self-Hosted-Fleet §3.9).
    pub fn enrolment_offered(&self) -> bool {
        self.relying_party.is_some()
    }
}

/// The file that holds the passkeys, beside the daemon database.
pub fn passkey_file_beside(daemon_database: &std::path::Path) -> PathBuf {
    daemon_database.with_file_name(PASSKEY_FILE_NAME)
}

/// One enrolled passkey, as stored. Public material only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StoredPasskey {
    /// The credential id, base64url.
    pub credential_id: String,
    /// The SEC1 uncompressed public key (`0x04 || X || Y`), base64url.
    pub public_key: String,
    /// The last signature counter the hub accepted.
    pub sign_count: u32,
    /// A name the operator gave the passkey, for the list of passkeys.
    pub nickname: String,
    /// When it was enrolled, in whole seconds since the Unix epoch.
    pub created_at: u64,
    /// Set when the counter went backwards. A disabled passkey never signs in.
    pub disabled: bool,
}

/// The passkey file, as written. `deny_unknown_fields`: a file this version does
/// not understand is refused, not half-read.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PasskeyFile {
    version: u32,
    passkeys: Vec<StoredPasskey>,
}

/// Why a passkey step failed. Only the handler sees it, and it answers with one
/// generic `401` so the response does not say which check failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PasskeyError {
    /// The request body or a field is not what the ceremony needs.
    #[error("malformed passkey response: {0}")]
    Malformed(String),
    /// `clientDataJSON.type` is not the one the ceremony needs.
    #[error("wrong ceremony type")]
    WrongType,
    /// The challenge is not one the hub issued, or it was already used.
    #[error("challenge is not one the hub issued")]
    UnknownChallenge,
    /// The origin is not the configured RP origin.
    #[error("origin does not match the relying party")]
    OriginMismatch,
    /// `rpIdHash` is not the hash of the configured RP ID.
    #[error("RP ID hash does not match")]
    RpIdMismatch,
    /// The User Present or User Verified flag is missing.
    #[error("the authenticator did not verify the user")]
    UserNotVerified,
    /// The signature does not verify under the stored public key.
    #[error("signature does not verify")]
    BadSignature,
    /// The signature counter did not increase.
    #[error("signature counter went backwards")]
    CounterRegressed,
    /// No passkey with this credential id is enrolled, or it is disabled.
    #[error("passkey is not enrolled or is disabled")]
    NotEnrolled,
    /// The passkey file could not be read or written.
    #[error("passkey store: {0}")]
    Store(String),
}

/// The enrolled passkeys, in an owner-only file. Every read and write goes
/// through the file, so a passkey enrolled or disabled takes effect without a
/// restart.
#[derive(Debug, Clone, Default)]
pub struct PasskeyStore {
    path: Option<PathBuf>,
}

impl PasskeyStore {
    /// A store kept at `path`, or no store at all when `None`.
    pub fn new(path: Option<PathBuf>) -> Self {
        Self { path }
    }

    /// Every enrolled passkey. A missing file is no passkeys. A damaged file is
    /// an error, so sign-in fails closed.
    pub fn list(&self) -> Result<Vec<StoredPasskey>, PasskeyError> {
        let Some(path) = self.path.as_deref() else {
            return Ok(Vec::new());
        };
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(PasskeyError::Store(format!("reading: {}", error.kind()))),
        };
        match serde_json::from_slice::<PasskeyFile>(&bytes) {
            Ok(file) if file.version == PASSKEY_FILE_VERSION => Ok(file.passkeys),
            _ => Err(PasskeyError::Store(
                "the passkey file is malformed".to_string(),
            )),
        }
    }

    /// Add an enrolled passkey. A credential id that is already enrolled is
    /// refused.
    pub fn add(&self, passkey: StoredPasskey) -> Result<(), PasskeyError> {
        let mut passkeys = self.list()?;
        if passkeys.iter().any(|known| known.credential_id == passkey.credential_id) {
            return Err(PasskeyError::Malformed(
                "that passkey is already enrolled".to_string(),
            ));
        }
        passkeys.push(passkey);
        self.save(passkeys)
    }

    /// Record the counter an accepted assertion carried, or disable the passkey
    /// when the counter went backwards.
    pub fn record_assertion(
        &self,
        credential_id: &str,
        outcome: Result<u32, &PasskeyError>,
    ) -> Result<(), PasskeyError> {
        let mut passkeys = self.list()?;
        if let Some(passkey) = passkeys.iter_mut().find(|p| p.credential_id == credential_id) {
            match outcome {
                Ok(count) => passkey.sign_count = count,
                Err(PasskeyError::CounterRegressed) => passkey.disabled = true,
                Err(_) => {}
            }
        }
        self.save(passkeys)
    }

    fn save(&self, passkeys: Vec<StoredPasskey>) -> Result<(), PasskeyError> {
        let path = self
            .path
            .as_deref()
            .ok_or_else(|| PasskeyError::Store("no passkey file is configured".to_string()))?;
        let file = PasskeyFile {
            version: PASSKEY_FILE_VERSION,
            passkeys,
        };
        write_private_json(path, &file).map_err(|error| PasskeyError::Store(error.to_string()))
    }
}

/// Random single-use values in memory: challenges and sign-in tickets. Each has
/// a purpose, so a value issued for one purpose is refused for another, and an
/// expiry. Redeeming removes the value whether or not it is accepted. A
/// sign-in ticket also carries the "Keep me signed in" choice made on the
/// password step, so the passkey step uses that choice (WSIGN-AREQ4).
#[derive(Debug, Default)]
pub struct SingleUseBook {
    entries: Mutex<HashMap<Vec<u8>, (Purpose, Instant, bool)>>,
}

/// What a single-use value was issued for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    /// A passkey sign-in ceremony.
    SignIn,
    /// A passkey registration ceremony.
    Register,
    /// The sign-in ticket the password step hands to the passkey step.
    Ticket,
}

impl SingleUseBook {
    /// Issue a new random value for `purpose`, valid for [`CHALLENGE_TTL`].
    pub fn issue(&self, purpose: Purpose, now: Instant) -> Result<Vec<u8>, PasskeyError> {
        self.issue_carrying(purpose, false, now)
    }

    /// Issue a sign-in ticket that carries `keep_signed_in`.
    pub fn issue_ticket(
        &self,
        keep_signed_in: bool,
        now: Instant,
    ) -> Result<Vec<u8>, PasskeyError> {
        self.issue_carrying(Purpose::Ticket, keep_signed_in, now)
    }

    fn issue_carrying(
        &self,
        purpose: Purpose,
        keep_signed_in: bool,
        now: Instant,
    ) -> Result<Vec<u8>, PasskeyError> {
        let mut entries = self
            .entries
            .lock()
            .map_err(|_| PasskeyError::Store("the challenge book is poisoned".to_string()))?;
        entries.retain(|_, (_, expires, _)| *expires > now);
        if entries.len() >= MAX_OUTSTANDING {
            return Err(PasskeyError::Store(
                "too many outstanding challenges".to_string(),
            ));
        }
        let mut value = vec![0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut value);
        entries.insert(
            value.clone(),
            (purpose, now + CHALLENGE_TTL, keep_signed_in),
        );
        Ok(value)
    }

    /// Redeem `value` for `purpose`. It is removed in every case; `true` only
    /// when it was issued for `purpose` and has not expired.
    pub fn redeem(&self, value: &[u8], purpose: Purpose, now: Instant) -> bool {
        self.redeem_carrying(value, purpose, now).is_some()
    }

    /// Redeem a sign-in ticket: `Some(keep_signed_in)` when it is valid.
    pub fn redeem_ticket(&self, value: &[u8], now: Instant) -> Option<bool> {
        self.redeem_carrying(value, Purpose::Ticket, now)
    }

    fn redeem_carrying(&self, value: &[u8], purpose: Purpose, now: Instant) -> Option<bool> {
        let mut entries = self.entries.lock().ok()?;
        match entries.remove(value) {
            Some((issued_for, expires, keep)) if issued_for == purpose && expires > now => {
                Some(keep)
            }
            _ => None,
        }
    }
}

/// The base64url text of `bytes`, as WebAuthn encodes binary fields.
pub(crate) fn b64(bytes: &[u8]) -> String {
    B64.encode(bytes)
}

/// Decode a base64url field, refusing padding and the standard alphabet.
fn unb64(field: &str, text: &str) -> Result<Vec<u8>, PasskeyError> {
    B64.decode(text)
        .map_err(|error| PasskeyError::Malformed(format!("{field}: {error}")))
}

/// The fields of `clientDataJSON` the checks need.
struct ClientData {
    challenge: Vec<u8>,
}

/// Check `clientDataJSON` for `ceremony` (`webauthn.create` or `webauthn.get`),
/// the origin, and return the challenge it carries.
fn check_client_data(
    client_data_json: &[u8],
    ceremony: &str,
    rp: &PasskeyRelyingParty,
) -> Result<ClientData, PasskeyError> {
    let value: serde_json::Value = serde_json::from_slice(client_data_json)
        .map_err(|error| PasskeyError::Malformed(format!("clientDataJSON: {error}")))?;
    if value["type"].as_str() != Some(ceremony) {
        return Err(PasskeyError::WrongType);
    }
    if value["origin"].as_str() != Some(rp.origin().as_str()) {
        return Err(PasskeyError::OriginMismatch);
    }
    let challenge = value["challenge"]
        .as_str()
        .ok_or_else(|| PasskeyError::Malformed("clientDataJSON.challenge".to_string()))?;
    Ok(ClientData {
        challenge: unb64("clientDataJSON.challenge", challenge)?,
    })
}

/// The `flags` byte of authenticator data.
const FLAG_USER_PRESENT: u8 = 0x01;
const FLAG_USER_VERIFIED: u8 = 0x04;
const FLAG_ATTESTED_CREDENTIAL_DATA: u8 = 0x40;

/// Check the RP ID hash and the User Present and User Verified flags of
/// authenticator data, and return its signature counter.
fn check_authenticator_data(
    authenticator_data: &[u8],
    rp: &PasskeyRelyingParty,
) -> Result<u32, PasskeyError> {
    if authenticator_data.len() < 37 {
        return Err(PasskeyError::Malformed(
            "authenticatorData is too short".to_string(),
        ));
    }
    if authenticator_data[..32] != Sha256::digest(rp.rp_id().as_bytes())[..] {
        return Err(PasskeyError::RpIdMismatch);
    }
    let flags = authenticator_data[32];
    if flags & FLAG_USER_PRESENT == 0 || flags & FLAG_USER_VERIFIED == 0 {
        return Err(PasskeyError::UserNotVerified);
    }
    let mut count = [0u8; 4];
    count.copy_from_slice(&authenticator_data[33..37]);
    Ok(u32::from_be_bytes(count))
}

/// The result of a successful registration: what the store keeps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedRegistration {
    /// The credential id, base64url.
    pub credential_id: String,
    /// The SEC1 uncompressed public key, base64url.
    pub public_key: String,
    /// The counter the authenticator reported at creation.
    pub sign_count: u32,
}

/// Verify a registration ceremony (`webauthn.create`, attestation `none` or any
/// format, statement not verified) against the challenge the hub issued.
pub fn verify_registration(
    rp: &PasskeyRelyingParty,
    expected_challenge: &[u8],
    client_data_json: &[u8],
    attestation_object: &[u8],
) -> Result<VerifiedRegistration, PasskeyError> {
    let client = check_client_data(client_data_json, "webauthn.create", rp)?;
    if client.challenge != expected_challenge {
        return Err(PasskeyError::UnknownChallenge);
    }
    let attestation: ciborium::Value = ciborium::de::from_reader(attestation_object)
        .map_err(|error| PasskeyError::Malformed(format!("attestationObject: {error}")))?;
    let auth_data = cbor_map_bytes(&attestation, "authData")
        .ok_or_else(|| PasskeyError::Malformed("attestationObject.authData".to_string()))?;
    let sign_count = check_authenticator_data(&auth_data, rp)?;
    if auth_data[32] & FLAG_ATTESTED_CREDENTIAL_DATA == 0 {
        return Err(PasskeyError::Malformed(
            "no attested credential data".to_string(),
        ));
    }
    // attestedCredentialData: aaguid (16), credentialIdLength (2), credentialId,
    // credentialPublicKey (a COSE_Key map).
    let rest = &auth_data[37..];
    if rest.len() < 18 {
        return Err(PasskeyError::Malformed(
            "attested credential data is too short".to_string(),
        ));
    }
    let id_len = usize::from(u16::from_be_bytes([rest[16], rest[17]]));
    let id_end = 18 + id_len;
    if rest.len() < id_end {
        return Err(PasskeyError::Malformed(
            "the credential id is truncated".to_string(),
        ));
    }
    let credential_id = &rest[18..id_end];
    let public_key = cose_p256_sec1(&rest[id_end..])?;
    VerifyingKey::from_encoded_point(
        &EncodedPoint::from_bytes(&public_key)
            .map_err(|error| PasskeyError::Malformed(format!("public key: {error}")))?,
    )
    .map_err(|error| PasskeyError::Malformed(format!("public key: {error}")))?;
    Ok(VerifiedRegistration {
        credential_id: b64(credential_id),
        public_key: b64(&public_key),
        sign_count,
    })
}

/// The value of the `key` text entry of a CBOR map, when it is a byte string.
fn cbor_map_bytes(value: &ciborium::Value, key: &str) -> Option<Vec<u8>> {
    let ciborium::Value::Map(entries) = value else {
        return None;
    };
    entries.iter().find_map(|(k, v)| match (k, v) {
        (ciborium::Value::Text(name), ciborium::Value::Bytes(bytes)) if name == key => {
            Some(bytes.clone())
        }
        _ => None,
    })
}

/// The SEC1 uncompressed P-256 point of a COSE_Key (RFC 9053 §7.1.1) for ES256:
/// `kty` 2, `crv` 1 (P-256), `alg` -7, and the 32-byte `x` and `y`.
fn cose_p256_sec1(cose: &[u8]) -> Result<Vec<u8>, PasskeyError> {
    let key: ciborium::Value = ciborium::de::from_reader(cose)
        .map_err(|error| PasskeyError::Malformed(format!("COSE key: {error}")))?;
    let ciborium::Value::Map(entries) = key else {
        return Err(PasskeyError::Malformed("COSE key is not a map".to_string()));
    };
    let mut kty = None;
    let mut alg = None;
    let mut crv = None;
    let mut x = None;
    let mut y = None;
    for (label, value) in entries {
        let ciborium::Value::Integer(label) = label else {
            continue;
        };
        let Ok(label) = i64::try_from(label) else {
            continue;
        };
        match (label, value) {
            (1, ciborium::Value::Integer(v)) => kty = i64::try_from(v).ok(),
            (3, ciborium::Value::Integer(v)) => alg = i64::try_from(v).ok(),
            (-1, ciborium::Value::Integer(v)) => crv = i64::try_from(v).ok(),
            (-2, ciborium::Value::Bytes(v)) => x = Some(v),
            (-3, ciborium::Value::Bytes(v)) => y = Some(v),
            _ => {}
        }
    }
    if kty != Some(2) || alg != Some(-7) || crv != Some(1) {
        return Err(PasskeyError::Malformed(
            "the passkey is not an ES256 P-256 key".to_string(),
        ));
    }
    let (Some(x), Some(y)) = (x, y) else {
        return Err(PasskeyError::Malformed(
            "the COSE key has no point".to_string(),
        ));
    };
    if x.len() != 32 || y.len() != 32 {
        return Err(PasskeyError::Malformed(
            "the P-256 point is not 32 bytes per coordinate".to_string(),
        ));
    }
    let mut sec1 = Vec::with_capacity(65);
    sec1.push(0x04);
    sec1.extend_from_slice(&x);
    sec1.extend_from_slice(&y);
    Ok(sec1)
}

/// Verify an assertion (`webauthn.get`) under the enrolled passkey's public key.
/// Returns the counter the assertion carried, which the caller stores. The
/// counter is refused when it does not increase, and the caller disables the
/// passkey (`CounterRegressed`).
pub fn verify_assertion(
    rp: &PasskeyRelyingParty,
    expected_challenge: &[u8],
    passkey: &StoredPasskey,
    client_data_json: &[u8],
    authenticator_data: &[u8],
    signature_der: &[u8],
) -> Result<u32, PasskeyError> {
    let client = check_client_data(client_data_json, "webauthn.get", rp)?;
    if client.challenge != expected_challenge {
        return Err(PasskeyError::UnknownChallenge);
    }
    let count = check_authenticator_data(authenticator_data, rp)?;
    let stored_key = unb64("publicKey", &passkey.public_key)?;
    let point = EncodedPoint::from_bytes(&stored_key)
        .map_err(|error| PasskeyError::Store(format!("stored public key: {error}")))?;
    let verifying_key = VerifyingKey::from_encoded_point(&point)
        .map_err(|error| PasskeyError::Store(format!("stored public key: {error}")))?;
    let signature = Signature::from_der(signature_der)
        .map_err(|error| PasskeyError::Malformed(format!("signature: {error}")))?;
    let mut signed = authenticator_data.to_vec();
    signed.extend_from_slice(&Sha256::digest(client_data_json));
    verifying_key
        .verify(&signed, &signature)
        .map_err(|_| PasskeyError::BadSignature)?;
    if (passkey.sign_count != 0 || count != 0) && count <= passkey.sign_count {
        return Err(PasskeyError::CounterRegressed);
    }
    Ok(count)
}

/// The passkey state the server holds: the mode and relying party, the passkey
/// store, and the single-use challenges and tickets.
#[derive(Debug, Default)]
pub struct WebuiPasskeySignIn {
    pub config: WebuiSignInConfig,
    pub store: PasskeyStore,
    pub book: SingleUseBook,
}

impl WebuiPasskeySignIn {
    /// The passkey state for `config`.
    pub fn new(config: WebuiSignInConfig) -> Self {
        let store = PasskeyStore::new(config.passkey_file.clone());
        Self {
            config,
            store,
            book: SingleUseBook::default(),
        }
    }
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}

/// `GET /api/v1/auth/webui/sign-in`: which sign-in methods the hub offers, and
/// whether its WebUI requires a sign-in at all (`required`: a single-user
/// server with REST authentication, WebUI-PRD WSIGN-AREQ1). It names no state
/// of the hub beyond the mode, whether passkeys are on, and that.
pub async fn sign_in_methods(State(state): State<AppState>) -> Response {
    let sign_in = state.ui_auth.passkey_sign_in();
    let required = matches!(
        state.config.deployment_mode,
        crate::config::DeploymentMode::SingleUser
    ) && crate::auth::AuthConfig::from_server_config(&state.config).requires_auth();
    Json(serde_json::json!({
        "required": required,
        "mode": sign_in.config.mode.as_str(),
        "password": sign_in.config.mode.offers_password(),
        "passkey": sign_in.config.passkey_offered(),
        "enrol": sign_in.config.enrolment_offered(),
    }))
    .into_response()
}

/// The `404` answer when a passkey route is not offered.
fn not_offered() -> Response {
    json_error(
        StatusCode::NOT_FOUND,
        "sign_in_method_not_offered",
        "passkey sign-in is not offered by this hub",
    )
}

/// The `401` answer of every failed passkey step. It names no check.
fn refused() -> Response {
    json_error(
        StatusCode::UNAUTHORIZED,
        "invalid_passkey",
        "the passkey was not recognized",
    )
}

/// Build the JSON `allowCredentials` / `excludeCredentials` list.
fn credential_descriptors(passkeys: &[StoredPasskey]) -> Vec<serde_json::Value> {
    passkeys
        .iter()
        .filter(|passkey| !passkey.disabled)
        .map(|passkey| serde_json::json!({"type": "public-key", "id": passkey.credential_id}))
        .collect()
}

/// `POST /api/v1/auth/passkey/sign-in/options`: a fresh challenge for a sign-in.
pub async fn sign_in_options(State(state): State<AppState>) -> Response {
    let sign_in = state.ui_auth.passkey_sign_in();
    let Some(rp) = sign_in
        .config
        .relying_party
        .as_ref()
        .filter(|_| sign_in.config.passkey_offered())
    else {
        return not_offered();
    };
    let (challenge, passkeys) = match (
        sign_in.book.issue(Purpose::SignIn, Instant::now()),
        sign_in.store.list(),
    ) {
        (Ok(challenge), Ok(passkeys)) => (challenge, passkeys),
        _ => return refused(),
    };
    Json(serde_json::json!({
        "challenge": b64(&challenge),
        "rpId": rp.rp_id(),
        "timeout": CEREMONY_TIMEOUT_MS,
        "userVerification": "required",
        "allowCredentials": credential_descriptors(&passkeys),
    }))
    .into_response()
}

/// Body of `POST /api/v1/auth/passkey/sign-in/session`.
#[derive(Deserialize)]
pub struct PasskeySignInRequest {
    /// The sign-in ticket, required in `password+passkey` mode.
    #[serde(default)]
    ticket: Option<String>,
    credential: AssertionCredential,
    /// "Keep me signed in" (WSIGN-AREQ4). Ignored with a ticket, which
    /// carries the choice made on the password step.
    #[serde(default, rename = "keepSignedIn")]
    keep_signed_in: bool,
}

/// The `credential` of a sign-in or a registration, as the browser serializes
/// it with `base64url` fields.
#[derive(Deserialize)]
pub struct AssertionCredential {
    id: String,
    response: serde_json::Value,
}

/// `POST /api/v1/auth/passkey/sign-in/session`: verify a passkey assertion and
/// sign the browser in. In `password+passkey` mode the sign-in ticket from the
/// password step is required too, and it is consumed either way.
pub async fn sign_in(
    State(state): State<AppState>,
    peer: Option<ConnectInfo<std::net::SocketAddr>>,
    headers: HeaderMap,
    Json(request): Json<PasskeySignInRequest>,
) -> Response {
    use crate::webui_session::{SignInMethod, SignInOutcome, request_origin};
    let origin = request_origin(
        peer.map(|ConnectInfo(addr)| addr.ip()),
        &headers,
        &state.ui_auth.web_sessions().config().trusted_proxies,
    );
    let events = state.ui_auth.sign_in_events();
    let record = |outcome| events.record(SignInMethod::Passkey, outcome, &origin);
    if !crate::webui_password::sign_in_fetch_is_allowed(&headers) {
        record(SignInOutcome::CrossSite);
        return json_error(
            StatusCode::FORBIDDEN,
            "cross_site_sign_in",
            "the WebUI passkey sign-in is refused for a request another site made",
        );
    }
    let sign_in = state.ui_auth.passkey_sign_in();
    let Some(rp) = sign_in
        .config
        .relying_party
        .clone()
        .filter(|_| sign_in.config.passkey_offered())
    else {
        record(SignInOutcome::NotOffered);
        return not_offered();
    };
    let attempt =
        match state.ui_auth.password_sign_in().throttle.begin(origin.client, Instant::now()) {
            Ok(attempt) => attempt,
            Err(wait) => {
                record(SignInOutcome::Throttled {
                    retry_after_s: crate::webui_password::retry_after_secs(wait),
                });
                return crate::webui_password::throttled(wait);
            }
        };
    let now = Instant::now();
    let generation = state.ui_auth.web_sessions().generation();
    let mut keep_signed_in = request.keep_signed_in;
    if sign_in.config.mode.needs_ticket() {
        let carried = request
            .ticket
            .as_deref()
            .and_then(|ticket| unb64("ticket", ticket).ok())
            .and_then(|ticket| sign_in.book.redeem_ticket(&ticket, now));
        match carried {
            Some(keep) => keep_signed_in = keep,
            None => {
                record(SignInOutcome::WrongPasskey);
                return fail_sign_in(attempt, now, &PasskeyError::UnknownChallenge);
            }
        }
    }
    if let Err(error) = finish_sign_in(&state, &rp, &request.credential, now) {
        record(SignInOutcome::WrongPasskey);
        return fail_sign_in(attempt, now, &error);
    }
    match crate::webui_session::signed_in_response(
        &state.ui_auth,
        crate::webui_session::WebSessionMethod::Passkey,
        keep_signed_in,
        &origin,
        generation,
    )
    .await
    {
        Ok(response) => {
            attempt.succeeded();
            record(SignInOutcome::SignedIn);
            response
        }
        Err(error) => {
            record(SignInOutcome::Error);
            error.into_response()
        }
    }
}

/// Settle a failed passkey sign-in: the address waits, the reason goes to the
/// debug log (never the response bytes; the outcome line is the caller's), and
/// the client gets the generic `401`.
fn fail_sign_in(attempt: SignInAttempt<'_>, now: Instant, error: &PasskeyError) -> Response {
    attempt.failed(now);
    tracing::debug!(reason = %error, "refused a WebUI passkey sign-in");
    refused()
}

/// The checks of a sign-in after the ticket: the challenge, the enrolled
/// passkey, the ceremony, the signature and the counter.
fn finish_sign_in(
    state: &AppState,
    rp: &PasskeyRelyingParty,
    credential: &AssertionCredential,
    now: Instant,
) -> Result<(), PasskeyError> {
    let sign_in = state.ui_auth.passkey_sign_in();
    let response = &credential.response;
    let client_data = decode_field(response, "clientDataJSON")?;
    let authenticator_data = decode_field(response, "authenticatorData")?;
    let signature = decode_field(response, "signature")?;
    let client = check_client_data(&client_data, "webauthn.get", rp)?;
    if !sign_in.book.redeem(&client.challenge, Purpose::SignIn, now) {
        return Err(PasskeyError::UnknownChallenge);
    }
    let passkeys = sign_in.store.list()?;
    let passkey = passkeys
        .iter()
        .find(|p| p.credential_id == credential.id && !p.disabled)
        .ok_or(PasskeyError::NotEnrolled)?;
    let outcome = verify_assertion(
        rp,
        &client.challenge,
        passkey,
        &client_data,
        &authenticator_data,
        &signature,
    );
    match &outcome {
        Ok(count) => sign_in.store.record_assertion(&credential.id, Ok(*count))?,
        Err(error) => {
            sign_in.store.record_assertion(&credential.id, Err(error))?;
            if *error == PasskeyError::CounterRegressed {
                tracing::error!(
                    target: "ah_audit",
                    event = "webui_passkey_disabled",
                    "a passkey's signature counter went backwards; the passkey is disabled"
                );
            }
        }
    }
    outcome.map(|_| ())
}

/// Decode a base64url field of a credential's `response`.
fn decode_field(response: &serde_json::Value, field: &str) -> Result<Vec<u8>, PasskeyError> {
    let text = response[field]
        .as_str()
        .ok_or_else(|| PasskeyError::Malformed(format!("response.{field}")))?;
    unb64(field, text)
}

/// `POST /api/v1/auth/passkey/registration/options`: a challenge to enrol a
/// passkey. Needs a WebUI session (the tenant middleware checks it).
pub async fn registration_options(State(state): State<AppState>) -> Response {
    let sign_in = state.ui_auth.passkey_sign_in();
    let Some(rp) = sign_in
        .config
        .relying_party
        .as_ref()
        .filter(|_| sign_in.config.enrolment_offered())
    else {
        return not_offered();
    };
    let challenge = match sign_in.book.issue(Purpose::Register, Instant::now()) {
        Ok(challenge) => challenge,
        Err(_) => return refused(),
    };
    let passkeys = match sign_in.store.list() {
        Ok(passkeys) => passkeys,
        Err(_) => return refused(),
    };
    Json(serde_json::json!({
        "challenge": b64(&challenge),
        "rp": {"id": rp.rp_id(), "name": "Agent Harbor hub"},
        "user": {
            "id": b64(OWNER_USER_HANDLE),
            "name": "owner",
            "displayName": "Hub owner",
        },
        "pubKeyCredParams": [{"type": "public-key", "alg": -7}],
        "authenticatorSelection": {"residentKey": "preferred", "userVerification": "required"},
        "excludeCredentials": credential_descriptors(&passkeys),
        "attestation": "none",
        "timeout": CEREMONY_TIMEOUT_MS,
    }))
    .into_response()
}

/// Body of `POST /api/v1/auth/passkey/registration`.
#[derive(Deserialize)]
pub struct PasskeyRegistrationRequest {
    /// A name for the passkey, shown in the list. Bounded to 64 characters.
    #[serde(default)]
    nickname: String,
    credential: AssertionCredential,
}

/// `POST /api/v1/auth/passkey/registration`: store the new passkey, after
/// checking the ceremony against a challenge the hub issued for registration.
pub async fn registration(
    State(state): State<AppState>,
    Json(request): Json<PasskeyRegistrationRequest>,
) -> Response {
    let sign_in = state.ui_auth.passkey_sign_in();
    let Some(rp) = sign_in
        .config
        .relying_party
        .clone()
        .filter(|_| sign_in.config.enrolment_offered())
    else {
        return not_offered();
    };
    let nickname: String = request.nickname.chars().take(64).collect();
    match finish_registration(&state, &rp, &request.credential, nickname) {
        Ok(credential_id) => {
            tracing::info!(
                target: "ah_audit",
                event = "webui_passkey_enrolled",
                "a passkey was enrolled for the WebUI"
            );
            (
                StatusCode::CREATED,
                Json(serde_json::json!({"id": credential_id})),
            )
                .into_response()
        }
        Err(PasskeyError::Malformed(message)) => json_error(
            StatusCode::BAD_REQUEST,
            "invalid_passkey_registration",
            &message,
        ),
        Err(_) => json_error(
            StatusCode::BAD_REQUEST,
            "invalid_passkey_registration",
            "the passkey registration was not accepted",
        ),
    }
}

fn finish_registration(
    state: &AppState,
    rp: &PasskeyRelyingParty,
    credential: &AssertionCredential,
    nickname: String,
) -> Result<String, PasskeyError> {
    let sign_in = state.ui_auth.passkey_sign_in();
    let response = &credential.response;
    let client_data = decode_field(response, "clientDataJSON")?;
    let attestation = decode_field(response, "attestationObject")?;
    let client = check_client_data(&client_data, "webauthn.create", rp)?;
    if !sign_in.book.redeem(&client.challenge, Purpose::Register, Instant::now()) {
        return Err(PasskeyError::UnknownChallenge);
    }
    let verified = verify_registration(rp, &client.challenge, &client_data, &attestation)?;
    if verified.credential_id != credential.id {
        return Err(PasskeyError::Malformed(
            "the credential id differs".to_string(),
        ));
    }
    sign_in.store.add(StoredPasskey {
        credential_id: verified.credential_id.clone(),
        public_key: verified.public_key,
        sign_count: verified.sign_count,
        nickname,
        created_at: now_unix(),
        disabled: false,
    })?;
    Ok(verified.credential_id)
}

#[cfg(test)]
mod tests {
    //! Unit tests of the pure checks: the relying party, the mode names, the
    //! single-use book, the file's shape and mode. They use the real filesystem
    //! (a temporary directory) and the real clock values passed in; the
    //! ceremony itself is tested end to end in
    //! `crates/ah-rest-server/tests/webui_passkey_sign_in.rs`.

    use super::*;
    use serde_json::json;

    #[test]
    fn the_relying_party_is_the_assigned_home_name_and_nothing_else() {
        let name = "macbook-2012.home.arpa";
        let config = json!({"webui": {"assigned-name": name}});
        let rp = detect_passkey_relying_party(&config).expect("a valid name");
        assert_eq!(rp.rp_id(), name);
        assert_eq!(rp.origin(), "https://macbook-2012.home.arpa");

        // Absent, empty, a port, a scheme, a non-home name, an OS-looking
        // host, and an upper-case name are all refused: the hub then offers
        // no passkey, and never falls back to another value.
        for bad in [
            json!({}),
            json!({"webui": {}}),
            json!({"webui": {"assigned-name": ""}}),
            json!({"webui": {"assigned-name": "macbook-2012.home.arpa:8443"}}),
            json!({"webui": {"assigned-name": "https://macbook-2012.home.arpa"}}),
            json!({"webui": {"assigned-name": "macbook-2012.example.com"}}),
            json!({"webui": {"assigned-name": "home.arpa"}}),
            json!({"webui": {"assigned-name": "MacBook.home.arpa"}}),
            json!({"webui": {"assigned-name": "-x.home.arpa"}}),
            json!({"webui": {"assigned-name": 7}}),
        ] {
            assert!(
                detect_passkey_relying_party(&bad).is_none(),
                "refused: {bad}"
            );
        }
    }

    #[test]
    fn the_sign_in_mode_spellings_are_the_documented_ones() {
        assert_eq!(
            WebuiSignInMode::parse("password"),
            Some(WebuiSignInMode::Password)
        );
        assert_eq!(
            WebuiSignInMode::parse("passkey"),
            Some(WebuiSignInMode::Passkey)
        );
        assert_eq!(
            WebuiSignInMode::parse("password+passkey"),
            Some(WebuiSignInMode::PasswordAndPasskey)
        );
        assert_eq!(WebuiSignInMode::parse("both"), None);
        assert_eq!(WebuiSignInMode::default(), WebuiSignInMode::Password);
        assert!(WebuiSignInMode::PasswordAndPasskey.needs_ticket());
        assert!(!WebuiSignInMode::Passkey.offers_password());
        assert!(!WebuiSignInMode::Password.offers_passkey());
    }

    #[test]
    fn a_single_use_value_is_redeemed_once_for_its_own_purpose() {
        let book = SingleUseBook::default();
        let now = Instant::now();
        let challenge = book.issue(Purpose::SignIn, now).expect("issue");
        assert!(
            !book.redeem(&challenge, Purpose::Register, now),
            "wrong purpose"
        );
        assert!(
            !book.redeem(&challenge, Purpose::SignIn, now),
            "already consumed"
        );

        let fresh = book.issue(Purpose::Ticket, now).expect("issue");
        assert!(book.redeem(&fresh, Purpose::Ticket, now));
        assert!(!book.redeem(&fresh, Purpose::Ticket, now), "replay refused");
    }

    #[test]
    fn a_single_use_value_expires() {
        let book = SingleUseBook::default();
        let now = Instant::now();
        let challenge = book.issue(Purpose::SignIn, now).expect("issue");
        let later = now + CHALLENGE_TTL + Duration::from_secs(1);
        assert!(!book.redeem(&challenge, Purpose::SignIn, later), "expired");
    }

    #[test]
    fn the_book_refuses_more_than_the_outstanding_limit() {
        let book = SingleUseBook::default();
        let now = Instant::now();
        for _ in 0..MAX_OUTSTANDING {
            book.issue(Purpose::SignIn, now).expect("within the limit");
        }
        assert!(book.issue(Purpose::SignIn, now).is_err());
    }

    #[test]
    fn the_passkey_file_holds_public_material_only_and_is_owner_only() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join(PASSKEY_FILE_NAME);
        let store = PasskeyStore::new(Some(path.clone()));
        assert!(store.list().expect("missing file is empty").is_empty());

        store
            .add(StoredPasskey {
                credential_id: "Y3JlZA".to_string(),
                public_key: "BPUB".to_string(),
                sign_count: 3,
                nickname: "laptop".to_string(),
                created_at: 1,
                disabled: false,
            })
            .expect("add");
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(text.contains("publicKey"));
        assert!(
            !text.to_lowercase().contains("private"),
            "no private key field"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).expect("meta").permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "the file is owner-only");
        }
        let damaged = temp.path().join("damaged.json");
        std::fs::write(&damaged, b"{\"version\":1,\"passkeys\":[],\"x\":1}").expect("write");
        assert!(
            PasskeyStore::new(Some(damaged)).list().is_err(),
            "unknown fields refused"
        );
    }
}
