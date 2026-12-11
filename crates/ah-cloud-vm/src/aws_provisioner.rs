// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The vault account credential of kind `aws-provisioner`
//! (`specs/Cloud-VM-AWS-Account-Contract.md` AWC-AREQ2, "The vault
//! credential").
//!
//! It is the long-lived material from which `ah` mints each launch's
//! short-lived STS session ([`crate::aws_session`]), and the only place that
//! material lives besides the memory of the minting process. Two shapes:
//!
//! - **static key**: an IAM user's access key. The user's only permission is
//!   `sts:AssumeRole` into the provisioner role, plus the narrow
//!   self-rotation permission the contract names, so a stolen copy can do
//!   nothing but ask for a session ([`crate::aws_rotation`] replaces it on a
//!   schedule);
//! - **certificate**: the X.509 certificate and private key an IAM Roles
//!   Anywhere trust anchor accepts
//!   (<https://docs.aws.amazon.com/rolesanywhere/latest/userguide/introduction.html>).
//!   No AWS secret key exists in this shape.
//!
//! # Where it is stored
//!
//! A **named service credential** of the personal vault
//! (`ah_vault::Vault::seal_service_credential`), under the service name
//! [`SERVICE`]. Like every sealed vault object it is wrapped under its own
//! per-secret key, appears in the vault's sync state (so `ah credentials
//! push` and the vault's merge, sync and custody rules apply to it), and is
//! never written in the clear. The sealed JSON payload ([`PAYLOAD_SCHEMA`])
//! keeps the usual `secret` field for the **secret half only** (the secret
//! access key, or the certificate's private key); everything else is
//! non-secret metadata (account id, role ARN, region, key id, created and
//! rotated times, and for a certificate the certificate itself and the trust
//! anchor and profile ARNs), which `ah credentials aws show` prints.
//!
//! The vault's other readers of service secrets (the Extras injector, the
//! endpoint brokers) refuse this kind: the secret must never be handed to a
//! sandbox or a guest.

use std::fmt;
use std::sync::Mutex;

use ah_vault::{ServiceCredentialKind, Vault};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::Deserialize;
use zeroize::{Zeroize, Zeroizing};

/// The vault service name every `aws-provisioner` credential is sealed under.
pub const SERVICE: &str = "aws";

/// The name `ah credentials aws add|show|rotate` use when none is given.
/// The adapter does not look the credential up by this name: it finds it by
/// its kind ([`find_provisioner_credential`]).
pub const DEFAULT_CREDENTIAL_NAME: &str = "aws-provisioner";

/// The schema tag of the sealed payload's `aws_provisioner` object.
pub const PAYLOAD_SCHEMA: &str = "ah.aws_provisioner.v1";

/// A secret string that is wiped when dropped and never printed.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    /// Wrap `value`.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The secret text. Callers must not log or persist it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

/// The long-lived material.
#[derive(Clone, PartialEq, Eq)]
pub enum ProvisionerMaterial {
    /// An IAM user's access key.
    StaticKey {
        /// The access key id (`AKIA…`), non-secret.
        access_key_id: String,
        /// The secret access key.
        secret_access_key: Secret,
    },
    /// A Roles Anywhere certificate and key.
    Certificate {
        /// The certificate (PEM), non-secret.
        certificate_pem: String,
        /// The trust anchor ARN the certificate chains to.
        trust_anchor_arn: String,
        /// The Roles Anywhere profile ARN.
        profile_arn: String,
        /// The private key (PEM, PKCS#8 or PKCS#1 RSA).
        private_key_pem: Secret,
    },
}

impl fmt::Debug for ProvisionerMaterial {
    // Only the non-secret fields are printed.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StaticKey { access_key_id, .. } => f
                .debug_struct("StaticKey")
                .field("access_key_id", access_key_id)
                .field("secret_access_key", &"<redacted>")
                .finish(),
            Self::Certificate {
                trust_anchor_arn,
                profile_arn,
                ..
            } => f
                .debug_struct("Certificate")
                .field("trust_anchor_arn", trust_anchor_arn)
                .field("profile_arn", profile_arn)
                .field("private_key_pem", &"<redacted>")
                .finish(),
        }
    }
}

/// The non-secret description of a provisioner credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvisionerMetadata {
    /// The 12-digit AWS account id the provisioner role lives in.
    pub account_id: String,
    /// The provisioner role's ARN (what the session assumes).
    pub role_arn: String,
    /// The region sessions are minted in.
    pub region: String,
    /// The access key id of a static key, or the certificate's serial number
    /// (decimal) of a certificate.
    pub key_id: String,
    /// When the material was created (RFC 3339, UTC).
    pub created_at: DateTime<Utc>,
    /// When it was last rotated, if ever.
    pub rotated_at: Option<DateTime<Utc>>,
}

impl ProvisionerMetadata {
    /// When the material last changed: its rotation, else its creation.
    pub fn last_change(&self) -> DateTime<Utc> {
        self.rotated_at.unwrap_or(self.created_at)
    }
}

/// Why a provisioner credential is unusable or could not be stored.
#[derive(Debug, thiserror::Error)]
pub enum ProvisionerError {
    /// The sealed payload or its fields are malformed.
    #[error("the aws-provisioner credential is invalid: {0}")]
    Invalid(String),
    /// No such credential in the vault.
    #[error(
        "no aws-provisioner credential `{0}` in the vault (add one with `ah credentials aws add {0}` or `ah credentials push --kind aws-provisioner --account {0} --from-stdin`)"
    )]
    NotFound(String),
    /// The vault holds several credentials of kind `aws-provisioner` and the
    /// configuration does not name one (the names, sorted).
    #[error(
        "the vault holds {} aws-provisioner credentials ({}) and none is named: set `vault-name = \"<name>\"` in [cloud.aws.credential] to the one this host launches with",
        .0.len(),
        .0.iter().map(|n| format!("`{n}`")).collect::<Vec<_>>().join(", ")
    )]
    Ambiguous(Vec<String>),
    /// The vault refused (locked, wrong passphrase, I/O).
    #[error("vault: {0}")]
    Vault(String),
}

/// A provisioner credential: its name, its description and its material.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AwsProvisionerCredential {
    /// The vault credential name.
    pub name: String,
    /// The non-secret description.
    pub metadata: ProvisionerMetadata,
    /// The long-lived material.
    pub material: ProvisionerMaterial,
}

/// Whether `id` has the shape of an IAM user's long-term access key id
/// (`AKIA` plus 16 uppercase letters or digits; temporary `ASIA` ids are refused:
/// a session key is not provisioner material).
/// <https://docs.aws.amazon.com/IAM/latest/UserGuide/reference_identifiers.html#identifiers-unique-ids>
pub fn is_long_term_access_key_id(id: &str) -> bool {
    id.len() == 20
        && id.starts_with("AKIA")
        && id.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

/// Whether `secret` has the shape of a secret access key (40 characters of
/// the base64 alphabet).
pub fn is_secret_access_key(secret: &str) -> bool {
    secret.len() == 40
        && secret.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
}

impl AwsProvisionerCredential {
    /// Check every field the minter relies on. Errors name the field and
    /// never quote secret material.
    pub fn validate(&self) -> Result<(), ProvisionerError> {
        let invalid = |m: String| Err(ProvisionerError::Invalid(m));
        let meta = &self.metadata;
        if meta.account_id.len() != 12 || !meta.account_id.bytes().all(|b| b.is_ascii_digit()) {
            return invalid("account_id must be a 12-digit AWS account id".into());
        }
        let role_account = meta.role_arn.strip_prefix("arn:").and_then(|rest| {
            let mut parts = rest.splitn(5, ':');
            let (_partition, service, _region, account, resource) = (
                parts.next()?,
                parts.next()?,
                parts.next()?,
                parts.next()?,
                parts.next()?,
            );
            (service == "iam" && resource.starts_with("role/")).then_some(account)
        });
        match role_account {
            None => {
                return invalid(
                    "role_arn must be an IAM role ARN (arn:<partition>:iam::<account>:role/<name>)"
                        .into(),
                );
            }
            Some(account) if account != meta.account_id => {
                return invalid(format!(
                    "role_arn is in account {account}, not account_id {}",
                    meta.account_id
                ));
            }
            Some(_) => {}
        }
        if meta.region.trim().is_empty() {
            return invalid("region must not be empty".into());
        }
        match &self.material {
            ProvisionerMaterial::StaticKey {
                access_key_id,
                secret_access_key,
            } => {
                if !is_long_term_access_key_id(access_key_id) {
                    return invalid(
                        "the access key id must be a long-term key id (AKIA…, 20 characters)"
                            .into(),
                    );
                }
                if !is_secret_access_key(secret_access_key.expose()) {
                    return invalid("the secret access key must be 40 characters".into());
                }
                if meta.key_id != *access_key_id {
                    return invalid("key_id must equal the access key id".into());
                }
            }
            ProvisionerMaterial::Certificate {
                certificate_pem,
                trust_anchor_arn,
                profile_arn,
                private_key_pem,
            } => {
                if !certificate_pem.contains("BEGIN CERTIFICATE") {
                    return invalid("certificate_pem holds no PEM certificate".into());
                }
                if !private_key_pem.expose().contains("PRIVATE KEY") {
                    return invalid("the private key holds no PEM private key".into());
                }
                for (field, arn, resource) in [
                    ("trust_anchor_arn", trust_anchor_arn, ":trust-anchor/"),
                    ("profile_arn", profile_arn, ":profile/"),
                ] {
                    if !(arn.starts_with("arn:")
                        && arn.contains(":rolesanywhere:")
                        && arn.contains(resource))
                    {
                        return invalid(format!("{field} must be a Roles Anywhere ARN"));
                    }
                }
            }
        }
        Ok(())
    }

    /// The `kind` token the vault payload carries.
    pub fn kind_token() -> &'static str {
        ServiceCredentialKind::AwsProvisioner.as_str()
    }

    /// The secret half: the secret access key or the certificate's key.
    fn secret_half(&self) -> &Secret {
        match &self.material {
            ProvisionerMaterial::StaticKey {
                secret_access_key, ..
            } => secret_access_key,
            ProvisionerMaterial::Certificate {
                private_key_pem, ..
            } => private_key_pem,
        }
    }

    /// The sealed JSON payload (the vault's service-credential shape with
    /// the secret half in `secret`).
    pub fn to_payload(&self) -> Result<Zeroizing<Vec<u8>>, ProvisionerError> {
        self.validate()?;
        let stamp = |t: DateTime<Utc>| t.to_rfc3339_opts(SecondsFormat::Secs, true);
        let mut meta = serde_json::json!({
            "schema": PAYLOAD_SCHEMA,
            "account_id": self.metadata.account_id,
            "role_arn": self.metadata.role_arn,
            "region": self.metadata.region,
            "key_id": self.metadata.key_id,
            "created_at": stamp(self.metadata.created_at),
            "rotated_at": self.metadata.rotated_at.map(stamp),
        });
        match &self.material {
            ProvisionerMaterial::StaticKey { .. } => {
                meta["auth"] = "static-key".into();
            }
            ProvisionerMaterial::Certificate {
                certificate_pem,
                trust_anchor_arn,
                profile_arn,
                ..
            } => {
                meta["auth"] = "x509".into();
                meta["certificate_pem"] = certificate_pem.clone().into();
                meta["trust_anchor_arn"] = trust_anchor_arn.clone().into();
                meta["profile_arn"] = profile_arn.clone().into();
            }
        }
        let payload = serde_json::json!({
            "name": self.name,
            "service": SERVICE,
            "kind": Self::kind_token(),
            "secret": self.secret_half().expose(),
            "aws_provisioner": meta,
        });
        Ok(Zeroizing::new(
            serde_json::to_vec(&payload).map_err(|e| ProvisionerError::Invalid(e.to_string()))?,
        ))
    }

    /// Parse and validate a sealed payload.
    pub fn from_payload(bytes: &[u8]) -> Result<Self, ProvisionerError> {
        #[derive(Deserialize)]
        struct Wire {
            name: String,
            service: String,
            kind: String,
            secret: String,
            aws_provisioner: serde_json::Value,
        }
        let wire: Wire = serde_json::from_slice(bytes).map_err(|e| {
            ProvisionerError::Invalid(format!("payload is not the documented JSON: {e}"))
        })?;
        let secret = Secret::new(wire.secret);
        if wire.service != SERVICE
            || ServiceCredentialKind::parse(&wire.kind)
                != Some(ServiceCredentialKind::AwsProvisioner)
        {
            return Err(ProvisionerError::Invalid(format!(
                "`{}` is not an aws-provisioner credential (service `{}`, kind `{}`)",
                wire.name, wire.service, wire.kind
            )));
        }
        let meta = wire.aws_provisioner;
        let text = |key: &str| -> Result<String, ProvisionerError> {
            meta.get(key)
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .ok_or_else(|| ProvisionerError::Invalid(format!("the payload has no `{key}`")))
        };
        let time = |key: &str| -> Result<DateTime<Utc>, ProvisionerError> {
            DateTime::parse_from_rfc3339(&text(key)?)
                .map(|t| t.with_timezone(&Utc))
                .map_err(|_| ProvisionerError::Invalid(format!("`{key}` is not RFC 3339")))
        };
        let metadata = ProvisionerMetadata {
            account_id: text("account_id")?,
            role_arn: text("role_arn")?,
            region: text("region")?,
            key_id: text("key_id")?,
            created_at: time("created_at")?,
            rotated_at: match meta.get("rotated_at") {
                None | Some(serde_json::Value::Null) => None,
                Some(_) => Some(time("rotated_at")?),
            },
        };
        let material = match text("auth")?.as_str() {
            "static-key" => ProvisionerMaterial::StaticKey {
                access_key_id: metadata.key_id.clone(),
                secret_access_key: secret,
            },
            "x509" => ProvisionerMaterial::Certificate {
                certificate_pem: text("certificate_pem")?,
                trust_anchor_arn: text("trust_anchor_arn")?,
                profile_arn: text("profile_arn")?,
                private_key_pem: secret,
            },
            other => {
                return Err(ProvisionerError::Invalid(format!("unknown auth `{other}`")));
            }
        };
        let credential = Self {
            name: wire.name,
            metadata,
            material,
        };
        credential.validate()?;
        Ok(credential)
    }

    /// The metadata as `ah credentials aws show` prints it: every
    /// non-secret field, never the secret half.
    pub fn show(&self) -> serde_json::Value {
        let mut out = serde_json::json!({
            "name": self.name,
            "service": SERVICE,
            "kind": "aws-provisioner",
            "account_id": self.metadata.account_id,
            "role_arn": self.metadata.role_arn,
            "region": self.metadata.region,
            "key_id": self.metadata.key_id,
            "created_at": self.metadata.created_at.to_rfc3339_opts(SecondsFormat::Secs, true),
            "rotated_at": self.metadata.rotated_at.map(|t| t.to_rfc3339_opts(SecondsFormat::Secs, true)),
        });
        match &self.material {
            ProvisionerMaterial::StaticKey { .. } => {
                out["auth"] = "static-key".into();
            }
            ProvisionerMaterial::Certificate {
                trust_anchor_arn,
                profile_arn,
                ..
            } => {
                out["auth"] = "x509".into();
                out["trust_anchor_arn"] = trust_anchor_arn.clone().into();
                out["profile_arn"] = profile_arn.clone().into();
            }
        }
        out
    }
}

/// Where provisioner credentials are kept. The vault implements it
/// ([`VaultProvisionerStore`]); the minter and the rotation depend only on
/// this trait.
pub trait ProvisionerStore: Send + Sync {
    /// Read the credential called `name`.
    fn load(&self, name: &str) -> Result<AwsProvisionerCredential, ProvisionerError>;
    /// Whether the store holds a credential called `name`, without opening
    /// it: the compatibility rule of `credential.source` asks this of a host
    /// with no `[cloud.aws.credential]` table
    /// ([`crate::aws_session::AwsCredentialConfig::resolve_source`]). The
    /// default reads it through [`Self::load`]; a malformed credential counts
    /// as held, so it fails the launch loudly instead of being bypassed.
    fn contains(&self, name: &str) -> Result<bool, ProvisionerError> {
        match self.load(name) {
            Ok(_) | Err(ProvisionerError::Invalid(_)) => Ok(true),
            Err(ProvisionerError::NotFound(_)) => Ok(false),
            Err(e) => Err(e),
        }
    }
    /// Replace the credential (same name) with `credential`.
    fn replace(&self, credential: &AwsProvisionerCredential) -> Result<(), ProvisionerError>;
    /// The names of every credential of kind `aws-provisioner` the store
    /// holds, whatever they are called, sorted. [`find_provisioner_credential`]
    /// chooses among them.
    fn names_of_kind(&self) -> Result<Vec<String>, ProvisionerError>;
}

/// The vault credential a launch uses (the manager's decision of
/// 2026-11-27, `specs/Cloud-VM-AWS-Account-Contract.md` → "Credential
/// details" → "Configuration"). The credential is found by its **kind**, not
/// its name, because the contract's recipe seals it under the operator's
/// label (`ah credentials push --kind aws-provisioner --account <label>`):
///
/// - `pin` (`credential.vault-name`) given: that credential, which the store
///   must hold ([`ProvisionerError::NotFound`] naming it otherwise);
/// - no pin, exactly one credential of the kind: that one;
/// - no pin, several: [`ProvisionerError::Ambiguous`] naming every one, so a
///   launch never picks one of them silently;
/// - no pin, none: `Ok(None)`; the caller decides (the legacy chain with no
///   `[cloud.aws.credential]` table, an error for a vault source).
pub fn find_provisioner_credential(
    store: &dyn ProvisionerStore,
    pin: Option<&str>,
) -> Result<Option<String>, ProvisionerError> {
    if let Some(name) = pin {
        return if store.contains(name)? {
            Ok(Some(name.to_string()))
        } else {
            Err(ProvisionerError::NotFound(name.to_string()))
        };
    }
    let mut names = store.names_of_kind()?;
    match names.len() {
        0 => Ok(None),
        1 => Ok(names.pop()),
        _ => Err(ProvisionerError::Ambiguous(names)),
    }
}

/// The vault-backed store: an **unlocked** [`Vault`] (the caller unlocks it
/// the way every `ah credentials` command does).
pub struct VaultProvisionerStore {
    vault: Mutex<Vault>,
}

impl VaultProvisionerStore {
    /// Wrap an unlocked vault.
    pub fn new(vault: Vault) -> Self {
        Self {
            vault: Mutex::new(vault),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vault> {
        self.vault.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Seal a new credential, replacing any with the same name. Used by
    /// `ah credentials add`.
    pub fn put(&self, credential: &AwsProvisionerCredential) -> Result<(), ProvisionerError> {
        self.replace(credential)
    }
}

/// Whether `vault` holds the `aws-provisioner` credential called `name`
/// (a service credential of service [`SERVICE`]). Reads only the sync
/// state's object ids, which are not secret, so the vault may be locked: a
/// launcher asks this before deciding whether it must unlock the vault.
pub fn vault_holds_credential(vault: &Vault, name: &str) -> Result<bool, ProvisionerError> {
    Ok(vault
        .service_credential_ids()
        .map_err(|e| ProvisionerError::Vault(e.to_string()))?
        .contains(&ah_vault::svc_object_id(name, SERVICE)))
}

/// The sanitized object-id suffix of every service credential sealed under
/// [`SERVICE`] (`svc/{name}/aws` sanitizes to `svc_{name}_aws`).
fn aws_service_id_suffix() -> String {
    format!("_{SERVICE}")
}

/// Whether `vault` may hold a credential of kind `aws-provisioner`: it holds
/// a service credential whose object id ends like one sealed under
/// [`SERVICE`]. The kind itself is inside the sealed payload, so this reads
/// only the sync state's object ids, which are not secret, and works on a
/// locked vault: a launcher with no `[cloud.aws.credential]` table asks it
/// before deciding whether it must unlock the vault, and then
/// [`find_provisioner_credential`] decides by kind. It over-approximates
/// (a credential of another kind under service `aws` counts), never the
/// reverse, so a vault that holds the credential is never bypassed.
pub fn vault_may_hold_provisioner_credential(vault: &Vault) -> Result<bool, ProvisionerError> {
    let suffix = aws_service_id_suffix();
    Ok(vault
        .service_credential_ids()
        .map_err(|e| ProvisionerError::Vault(e.to_string()))?
        .iter()
        .any(|id| id.ends_with(&suffix)))
}

/// The names of the credentials of kind `aws-provisioner` in an **unlocked**
/// `vault`, sorted. Each service credential under [`SERVICE`] is opened and
/// only its `name`, `service` and `kind` are parsed: the secret is skipped by
/// the parser and the decrypted bytes are wiped. A payload whose head does
/// not parse, or whose name would not load back under its own id, is an
/// error naming the object, so a damaged credential fails the launch loudly
/// instead of being passed over for the legacy chain.
fn provisioner_names_in(vault: &mut Vault) -> Result<Vec<String>, ProvisionerError> {
    #[derive(Deserialize)]
    struct Head {
        name: String,
        service: String,
        kind: String,
    }
    let suffix = aws_service_id_suffix();
    let ids = vault
        .service_credential_ids()
        .map_err(|e| ProvisionerError::Vault(e.to_string()))?;
    let mut names = Vec::new();
    for id in ids.iter().filter(|id| id.ends_with(&suffix)) {
        let bytes = Zeroizing::new(
            vault.open_object(id).map_err(|e| ProvisionerError::Vault(e.to_string()))?,
        );
        let head: Head = serde_json::from_slice(&bytes).map_err(|e| {
            ProvisionerError::Invalid(format!(
                "the vault's service credential `{id}` is not the documented JSON: {e}"
            ))
        })?;
        if head.service != SERVICE
            || ServiceCredentialKind::parse(&head.kind)
                != Some(ServiceCredentialKind::AwsProvisioner)
        {
            continue;
        }
        if ah_vault::svc_object_id(&head.name, SERVICE) != *id {
            return Err(ProvisionerError::Invalid(format!(
                "the vault's aws-provisioner credential `{id}` names itself `{}`, which is \
                 not its id",
                head.name
            )));
        }
        names.push(head.name);
    }
    names.sort();
    Ok(names)
}

impl ProvisionerStore for VaultProvisionerStore {
    fn names_of_kind(&self) -> Result<Vec<String>, ProvisionerError> {
        provisioner_names_in(&mut self.lock())
    }

    fn contains(&self, name: &str) -> Result<bool, ProvisionerError> {
        vault_holds_credential(&self.lock(), name)
    }

    fn load(&self, name: &str) -> Result<AwsProvisionerCredential, ProvisionerError> {
        let mut vault = self.lock();
        let exists = vault_holds_credential(&vault, name)?;
        if !exists {
            return Err(ProvisionerError::NotFound(name.to_string()));
        }
        let bytes = Zeroizing::new(
            vault
                .open_service_credential(name, SERVICE)
                .map_err(|e| ProvisionerError::Vault(e.to_string()))?,
        );
        AwsProvisionerCredential::from_payload(&bytes)
    }

    fn replace(&self, credential: &AwsProvisionerCredential) -> Result<(), ProvisionerError> {
        let payload = credential.to_payload()?;
        self.lock()
            .seal_service_credential(&credential.name, SERVICE, &payload)
            .map(|_| ())
            .map_err(|e| ProvisionerError::Vault(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn sample_static() -> AwsProvisionerCredential {
        AwsProvisionerCredential {
            name: "prov".into(),
            metadata: ProvisionerMetadata {
                account_id: "123456789012".into(),
                role_arn: "arn:aws:iam::123456789012:role/ah-provisioner".into(),
                region: "us-east-1".into(),
                key_id: "AKIAHARBORPROV2026XQ".into(),
                created_at: "2026-11-25T10:00:00Z".parse().unwrap(),
                rotated_at: None,
            },
            material: ProvisionerMaterial::StaticKey {
                access_key_id: "AKIAHARBORPROV2026XQ".into(),
                secret_access_key: Secret::new("abcdefghijklmnopqrstuvwxyz0123456789ABCD"),
            },
        }
    }

    #[test]
    fn payload_round_trips_and_keeps_the_secret_in_the_secret_field_only() {
        let cred = sample_static();
        let payload = cred.to_payload().unwrap();
        let back = AwsProvisionerCredential::from_payload(&payload).unwrap();
        assert_eq!(back, cred);
        let value: serde_json::Value = serde_json::from_slice(&payload).unwrap();
        assert_eq!(value["secret"], "abcdefghijklmnopqrstuvwxyz0123456789ABCD");
        assert_eq!(value["kind"], "aws_provisioner");
        let meta = value["aws_provisioner"].to_string();
        assert!(!meta.contains("abcdefghijklmnopqrstuvwxyz0123456789ABCD"));
    }

    #[test]
    fn show_and_debug_never_carry_the_secret_half() {
        let cred = sample_static();
        assert!(!cred.show().to_string().contains("abcdefghijklmnopqrstuvwxyz"));
        assert!(!format!("{cred:?}").contains("abcdefghijklmnopqrstuvwxyz"));
    }

    #[test]
    fn validation_refuses_a_session_key_a_foreign_role_and_a_short_secret() {
        let mut c = sample_static();
        c.material = ProvisionerMaterial::StaticKey {
            access_key_id: "ASIAHARBORPROV2026XQ".into(),
            secret_access_key: Secret::new("abcdefghijklmnopqrstuvwxyz0123456789ABCD"),
        };
        c.metadata.key_id = "ASIAHARBORPROV2026XQ".into();
        assert!(c.validate().unwrap_err().to_string().contains("long-term"));

        let mut c = sample_static();
        c.metadata.role_arn = "arn:aws:iam::999999999999:role/x".into();
        assert!(c.validate().unwrap_err().to_string().contains("999999999999"));

        let mut c = sample_static();
        c.material = ProvisionerMaterial::StaticKey {
            access_key_id: "AKIAHARBORPROV2026XQ".into(),
            secret_access_key: Secret::new("short"),
        };
        let err = c.validate().unwrap_err().to_string();
        assert!(
            err.contains("40 characters") && !err.contains("short"),
            "{err}"
        );
    }

    #[test]
    fn from_payload_refuses_another_service_or_kind() {
        let payload = serde_json::json!({
            "name": "x", "service": "figma", "kind": "api_key", "secret": "s",
            "aws_provisioner": {}
        });
        let err =
            AwsProvisionerCredential::from_payload(payload.to_string().as_bytes()).unwrap_err();
        assert!(err.to_string().contains("not an aws-provisioner"), "{err}");
    }
}
