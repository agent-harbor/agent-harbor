// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Sealed vault objects and the sync-state ledger.
//!
//! A registry credential (the JSON payload that `ah-credentials` stores at
//! `keys/{account}/{agent}.json`) is mirrored into a **sealed vault object**:
//!
//! - a fresh per-secret **DEK** seals the credential plaintext
//!   ([`ah_vault_crypto::envelope::seal_secret`]);
//! - the DEK is **wrapped under the UMK**
//!   ([`ah_vault_crypto::envelope::wrap_dek`]);
//! - both ciphertext blobs, the object id, and the AEAD algorithm tag are
//!   serialized to `vault/objects/<id>.json` as [`SealedObject`].
//!
//! Opening reverses this: unwrap the DEK under the UMK, then open the secret.
//! Wrong UMK fails (the crypto layer surfaces a generic decryption failure).
//!
//! The [`SyncState`] ledger (`vault/sync-state.toml`) records, per object, a
//! monotonically increasing **version** and a key **epoch** (both start at 1
//! for a freshly sealed object). M1 does no network sync; the ledger exists so
//! M4 can attach a last-sync cursor without a format change.

use crate::error::{Result, VaultError};
use ah_vault_crypto::SymmetricKey;
use ah_vault_crypto::envelope::{generate_dek, open_secret, seal_secret, unwrap_dek, wrap_dek};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Current on-disk format version for [`SealedObject`].
const SEALED_OBJECT_VERSION: u8 = 1;
/// Current on-disk format version for the [`SyncState`] ledger.
const SYNC_STATE_VERSION: u8 = 1;

/// Map a registry credential identity to a deterministic, filesystem-safe vault
/// object id. The canonical id is `acct/{account}/{agent}`; on disk we use a
/// sanitized form so it is a single path component.
pub fn object_id(account: &str, agent: &str) -> String {
    let raw = format!("acct/{account}/{agent}");
    sanitize(&raw)
}

/// Prefix of a **credential entry** id (`specs/Vault-Account-Credentials.md`
/// § Data model and vault objects, decision Q83): one object per credential
/// minted in an account, beside the account's own `acct/` object.
pub const CREDENTIAL_PREFIX: &str = "cred_";

/// Prefix of a **credential status object** id (decision Q87): the refresh
/// state and recent refresh-token hashes of one non-reusable credential,
/// written by its holder only.
pub const CREDENTIAL_STATUS_PREFIX: &str = "credstatus_";

/// The object id of the credential entry `cred/{account}/{agent}/{credential}`
/// (sanitized, like [`object_id`]). The sanitized form cannot be parsed back
/// reliably, so a reader checks that the entry it opens maps to the id it was
/// delivered under.
pub fn credential_object_id(account: &str, agent: &str, credential: &str) -> String {
    sanitize(&format!("cred/{account}/{agent}/{credential}"))
}

/// The object id of the status object
/// `credstatus/{account}/{agent}/{credential}` of a non-reusable credential.
pub fn credential_status_object_id(account: &str, agent: &str, credential: &str) -> String {
    sanitize(&format!("credstatus/{account}/{agent}/{credential}"))
}

/// Prefix of a **handover object** id (`specs/Remote-LLM-Proxy-Held-Login-Custody.md` § How a
/// login reaches the proxy host): a rotating login sealed to one device's
/// key, under its own id so that no other device's push of the account's
/// object can overwrite it.
pub const HANDOVER_PREFIX: &str = "handover_";

/// The id of the handover object of `(account, agent)` addressed to vault
/// device `device`: `handover_<device>_<object_id(account, agent)>`.
pub fn handover_object_id(device: &str, account: &str, agent: &str) -> String {
    format!(
        "{HANDOVER_PREFIX}{}_{}",
        sanitize(device),
        object_id(account, agent)
    )
}

/// The addressee device of a handover object id: the text between
/// [`HANDOVER_PREFIX`] and the next `_acct_`. `None` for any other id.
pub fn handover_target(object_id: &str) -> Option<&str> {
    let rest = object_id.strip_prefix(HANDOVER_PREFIX)?;
    let (device, _) = rest.split_once("_acct_")?;
    (!device.is_empty()).then_some(device)
}

/// The account object id a handover object id carries.
pub fn handover_account_object_id(object_id: &str) -> Option<&str> {
    let rest = object_id.strip_prefix(HANDOVER_PREFIX)?;
    let index = rest.find("_acct_")?;
    Some(&rest[index + 1..])
}

/// The object id a **projection envelope** is bound to
/// ([`Vault::seal_projection`](crate::vault::Vault::seal_projection)): the
/// launch context (a session or launch id, never a secret) made
/// filesystem-safe. It is the AEAD-bound id of the envelope, not a file name:
/// projection envelopes are never written to the vault directory.
pub fn projection_object_id(context: &str) -> String {
    sanitize(&format!("proj/{context}"))
}

/// The logical (unsanitized) secret id used for provenance signatures (M7) and
/// human-facing display.
pub fn secret_id(account: &str, agent: &str) -> String {
    format!("acct/{account}/{agent}")
}

/// Map a **named service credential** identity (a secret beyond the agent
/// logins — the Figma PAT/OAuth is the first) to a deterministic,
/// filesystem-safe vault object id. The canonical id is `svc/{name}/{service}`;
/// on disk we use a sanitized form so it is a single path component.
///
/// This is the *parallel* namespace to [`object_id`]'s `acct/{account}/{agent}`
/// (Extras §"Credential Integration"): a service secret is sealed exactly like a
/// registry credential — its own per-secret DEK under the existing
/// RUK → UMK → identity → DEK envelope, with **no new crypto** — only the id
/// prefix differs, so a `svc/…` object never collides with an agent-login
/// `acct/…` object.
pub fn svc_object_id(name: &str, service: &str) -> String {
    let raw = format!("svc/{name}/{service}");
    sanitize(&raw)
}

/// The filesystem-safe vault object id of a **session credential**: the
/// secret one agent session was started with (a REST task's LLM API key),
/// kept so the same server can relaunch that session after a restart. The
/// canonical id is `session/{session_id}/llm`, sanitized to one path
/// component (`session_…`), a namespace no `acct/…` or `svc/…` id shares.
/// Session credentials are local to the device that runs the session and
/// are never recorded in the sync ledger (see
/// [`Vault::seal_session_credential`](crate::Vault::seal_session_credential)).
pub fn session_credential_object_id(session_id: &str) -> String {
    let raw = format!("session/{session_id}/llm");
    sanitize(&raw)
}

/// The filesystem-safe vault object id of a **payment method**: the card or
/// bank-transfer details Agent Harbor fills into a checkout for a session
/// granted the payment capability (`specs/Interactive-Login-Requests.md`
/// APR-AREQ5). The canonical id is `payment/{method_id}/method`, sanitized to
/// one path component (`payment_…`), a namespace no `acct/…`, `svc/…` or
/// `session/…` id shares. Like a session credential, a payment method is local
/// to the device that holds it and is never recorded in the sync ledger (see
/// [`Vault::seal_payment_method`](crate::Vault::seal_payment_method)).
pub fn payment_method_object_id(method_id: &str) -> String {
    let raw = format!("payment/{method_id}/method");
    sanitize(&raw)
}

/// Prefix of a payment-method object id.
pub const PAYMENT_METHOD_PREFIX: &str = "payment_";
/// Suffix of a payment-method object id.
pub const PAYMENT_METHOD_SUFFIX: &str = "_method";

/// The logical (unsanitized) service-secret id used for provenance signatures
/// (M7) and human-facing display, parallel to [`secret_id`].
pub fn svc_secret_id(name: &str, service: &str) -> String {
    format!("svc/{name}/{service}")
}

/// Whether the service credential `payload` belongs under the object id `id`: the `name` and `service`
/// sealed in it map to that id. `false` when it has no `name` or no `service`.
pub fn service_payload_belongs_to(payload: &serde_json::Value, id: &str) -> bool {
    let sealed = |field: &str| payload.get(field).and_then(serde_json::Value::as_str);
    match (sealed("name"), sealed("service")) {
        (Some(name), Some(service)) => svc_object_id(name, service) == id,
        _ => false,
    }
}

/// The registered credential kinds a **named service secret** may carry,
/// alongside its `(name, service)` object id.
///
/// These mirror the `AuthMode` classes in `crates/ah-agents/src/traits.rs` and
/// the `CredentialKind` enum in `crates/ah-extras/src/schema.rs` — the vault
/// adds no new vocabulary. `#[serde(rename_all = "snake_case")]` makes the wire
/// spelling exactly `api_key` / `oauth_subscription` / `bearer_token`; any other
/// token is rejected by serde with an `unknown variant` error, which is how
/// unregistered kinds fail with a clear message. A `figma-pat` is a
/// [`ServiceCredentialKind::BearerToken`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceCredentialKind {
    /// Standard API-key credential (`api_key`).
    ApiKey,
    /// OAuth / subscription token credential (`oauth_subscription`).
    OauthSubscription,
    /// Opaque provider-native bearer token (`bearer_token`); the Figma PAT is
    /// the motivating example.
    BearerToken,
    /// The long-lived material of an AWS provisioner (`aws_provisioner`; spelt
    /// `aws-provisioner` in the contract and the CLI, which
    /// [`Self::parse`] accepts too): an IAM user's access key, or a Roles
    /// Anywhere certificate and key, from which `ah` mints each launch's
    /// short-lived STS session (`specs/Cloud-VM-AWS-Account-Contract.md`,
    /// AWC-AREQ2). It is never injected into a sandbox or a guest: the Extras
    /// injector and the endpoint brokers refuse it
    /// ([`Self::is_injectable`]).
    AwsProvisioner,
}

impl ServiceCredentialKind {
    /// The canonical snake_case token for this kind (the on-disk / CLI spelling).
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ApiKey => "api_key",
            Self::OauthSubscription => "oauth_subscription",
            Self::BearerToken => "bearer_token",
            Self::AwsProvisioner => "aws_provisioner",
        }
    }

    /// Whether a secret of this kind may be released to a sandbox or guest
    /// (an Extra's `inject_as`, the connector broker). Only the minting
    /// process may read an AWS provisioner's secret.
    pub fn is_injectable(&self) -> bool {
        !matches!(self, Self::AwsProvisioner)
    }

    /// Parse a snake_case token into a kind. Returns `None` for any spelling
    /// outside the registered set (the caller surfaces the rejection).
    pub fn parse(token: &str) -> Option<Self> {
        match token {
            "api_key" => Some(Self::ApiKey),
            "oauth_subscription" => Some(Self::OauthSubscription),
            "bearer_token" => Some(Self::BearerToken),
            "aws_provisioner" | "aws-provisioner" => Some(Self::AwsProvisioner),
            _ => None,
        }
    }
}

fn sanitize(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '-' | '_' | '.' => c,
            _ => '_',
        })
        .collect()
}

/// Validate that an object id is the canonical single-component form accepted
/// by [`object_id`]. Remote sync responses and public vault APIs must call this
/// before using an id as a filesystem component or sync-state key.
pub fn validate_object_id(object_id: &str) -> Result<()> {
    if object_id.is_empty() {
        return Err(VaultError::Malformed("object id must not be empty"));
    }
    if matches!(object_id, "." | "..") {
        return Err(VaultError::Malformed("object id must not be a dot segment"));
    }
    let safe = object_id
        .chars()
        .all(|c| matches!(c, 'a'..='z' | 'A'..='Z' | '0'..='9' | '-' | '_' | '.'));
    if !safe {
        return Err(VaultError::Malformed(
            "object id must be a single filesystem-safe path component",
        ));
    }
    Ok(())
}

/// A sealed credential object as stored under `vault/objects/<id>.json`. Every
/// field is opaque ciphertext or non-secret metadata; the plaintext credential
/// never appears here.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SealedObject {
    /// On-disk format version.
    pub version: u8,
    /// The (sanitized) object id, mirrored here so an object is self-describing.
    pub id: String,
    /// The DEK wrapped under the UMK.
    #[serde(with = "crate::hex::vec")]
    pub wrapped_dek: Vec<u8>,
    /// The credential plaintext sealed under the DEK (self-describing AEAD blob,
    /// including its algorithm id and commitment tag).
    #[serde(with = "crate::hex::vec")]
    pub sealed_secret: Vec<u8>,
}

impl SealedObject {
    /// Seal `plaintext` into a new object under `umk`: fresh DEK seals the
    /// secret, DEK wrapped under the UMK.
    pub fn seal(id: String, umk: &SymmetricKey, plaintext: &[u8]) -> Result<Self> {
        validate_object_id(&id)?;
        let dek = generate_dek();
        let sealed_secret = seal_secret(&dek, plaintext)?;
        let wrapped_dek = wrap_dek(umk, &dek)?;
        Ok(Self {
            version: SEALED_OBJECT_VERSION,
            id,
            wrapped_dek,
            sealed_secret,
        })
    }

    /// Open this object under `umk`, returning the original plaintext bytes.
    /// A wrong UMK or any tampered byte yields [`VaultError::Crypto`].
    pub fn open(&self, umk: &SymmetricKey) -> Result<Vec<u8>> {
        if self.version != SEALED_OBJECT_VERSION {
            return Err(VaultError::Malformed("unsupported sealed-object version"));
        }
        let dek = unwrap_dek(umk, &self.wrapped_dek)?;
        Ok(open_secret(&dek, &self.sealed_secret)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_test_log(test_name: &str, message: &str) -> std::path::PathBuf {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock before unix epoch")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "agent-harbor-ah-vault-object-{test_name}-{}-{nonce}.log",
            std::process::id(),
        ));
        std::fs::write(&path, message).expect("write test log");
        path
    }

    #[test]
    fn validate_object_id_rejects_dot_segments() {
        let log_path = write_test_log(
            "validate_object_id_rejects_dot_segments",
            "Testing object id dot-segment rejection\n",
        );
        assert!(matches!(
            validate_object_id("."),
            Err(VaultError::Malformed(message)) if message.contains("dot segment")
        ));
        assert!(matches!(
            validate_object_id(".."),
            Err(VaultError::Malformed(message)) if message.contains("dot segment")
        ));
        std::fs::write(&log_path, "Object id dot-segment rejection completed\n")
            .expect("write test log");
    }
}

/// Per-object sync metadata recorded in the ledger.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjectState {
    /// Monotonically increasing object version (optimistic-concurrency token).
    pub version: u64,
    /// Key epoch (Team-Key / UMK rotation generation). Starts at 1.
    pub epoch: u64,
    /// The version the platform last confirmed this copy at: set when a push
    /// is stored or a pulled copy is installed, and left alone by local writes,
    /// which bump `version`. While it equals `version` the copy is the
    /// platform's and a sync pass does not push it. `None` for an object never
    /// synced, and for every object of a ledger written before the field
    /// existed (each is pushed once more).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synced_version: Option<u64>,
}

impl ObjectState {
    fn initial() -> Self {
        Self {
            version: 1,
            epoch: 1,
            synced_version: None,
        }
    }

    /// Whether this copy changed locally since the platform last confirmed it
    /// (or was never confirmed): what a sync pass pushes.
    pub fn changed_since_sync(&self) -> bool {
        self.synced_version != Some(self.version)
    }
}

/// The `vault/sync-state.toml` ledger: object versions + epochs, plus a reserved
/// last-sync cursor (unused in M1, populated in M4).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SyncState {
    /// On-disk format version.
    pub version: u8,
    /// Reserved last-sync cursor (M4). `None` while never synced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sync_cursor: Option<String>,
    /// Per-object state keyed by object id. `BTreeMap` keeps the TOML stable.
    #[serde(default)]
    pub objects: BTreeMap<String, ObjectState>,
}

impl Default for SyncState {
    fn default() -> Self {
        Self {
            version: SYNC_STATE_VERSION,
            last_sync_cursor: None,
            objects: BTreeMap::new(),
        }
    }
}

impl SyncState {
    /// Record that an object was (re)sealed. A brand-new object starts at
    /// version 1 / epoch 1; re-sealing an existing object increments its
    /// version (epoch stays put — UMK rotation, which bumps the epoch, is M3+).
    /// Returns the resulting state.
    pub fn record_write(&mut self, object_id: &str) -> ObjectState {
        match self.objects.get_mut(object_id) {
            Some(state) => {
                state.version += 1;
                state.clone()
            }
            None => {
                let state = ObjectState::initial();
                self.objects.insert(object_id.to_string(), state.clone());
                state
            }
        }
    }

    /// Look up an object's recorded state, if any.
    pub fn get(&self, object_id: &str) -> Option<&ObjectState> {
        self.objects.get(object_id)
    }

    /// Set an object's recorded version to an explicit value (the server's
    /// authoritative version after a push/pull), preserving its epoch. A
    /// previously-unknown object is recorded at epoch 1. Used by the M4 sync
    /// client to keep the local ledger in lock-step with the platform.
    pub fn set_version(&mut self, object_id: &str, version: u64) {
        match self.objects.get_mut(object_id) {
            Some(state) => state.version = version,
            None => {
                self.objects.insert(
                    object_id.to_string(),
                    ObjectState {
                        version,
                        epoch: 1,
                        synced_version: None,
                    },
                );
            }
        }
    }

    /// Record that the platform holds this copy of `object_id` at `version`
    /// (a push it stored, or a pull installed): the version, and that the copy
    /// is in step with the platform until a local write bumps the version.
    pub fn mark_synced(&mut self, object_id: &str, version: u64) {
        self.set_version(object_id, version);
        if let Some(state) = self.objects.get_mut(object_id) {
            state.synced_version = Some(version);
        }
    }
}
