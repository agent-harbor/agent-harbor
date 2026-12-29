// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The secret-free facts of the service credentials sealed in the daemon's
//! device vault, for `GET /api/v1/extensions/{name}/credential-status`
//! (`specs/REST-Service/API.md` §"Extensions", operator decision R of
//! `specs/Department-SaaS-Connectors.md` §"WebUI Surface").
//!
//! The store follows [`crate::payment_methods`]: the vault in the daemon's
//! credential registry directory, unlocked with `AH_VAULT_PASSPHRASE` (or
//! `AH_VAULT_PASSPHRASE_FILE`) when the daemon was given one and with the OS
//! keystore otherwise, and locked again after each read.
//!
//! # No secret leaves this module
//!
//! Each sealed payload (`{name, service, kind, secret, oauth?,
//! allowed_egress_hosts?}`, written by `ah credentials add --service`) is
//! opened into a zeroized buffer, and only the facts of
//! [`SealedServiceCredential`] are copied out: names, the service, the kind,
//! the host lists, the access token's expiry and whether a refresh token is
//! stored. The secret, the tokens and the OAuth client secret are never read
//! into a field, so no caller of [`ServiceCredentialFacts`] can return one.
//!
//! # Why reads are cached
//!
//! Unlocking derives the root key with Argon2id, which is deliberately slow,
//! and the WebUI asks once per connector card. [`VaultServiceCredentialFacts`]
//! therefore keeps the facts of one read for [`FACTS_TTL`]; concurrent
//! requests wait for the one read in progress instead of each unlocking the
//! vault. Only the secret-free facts are kept.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use zeroize::Zeroizing;

/// How long the facts of one vault read answer later requests
/// (`specs/REST-Service/API.md`, the credential status's "Freshness").
pub const FACTS_TTL: Duration = Duration::from_secs(15);

/// The secret-free facts of a sealed OAuth bundle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SealedOAuthFacts {
    /// When the access token expires, Unix seconds, when the bundle says.
    pub expires_at: Option<u64>,
    /// Whether a non-empty refresh token is sealed.
    pub refresh_token_stored: bool,
    /// The bundle's `oauth.allowed_egress_hosts`.
    pub allowed_egress_hosts: Vec<String>,
}

/// One sealed service credential, without its secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SealedServiceCredential {
    /// The sealed `name` (what a manifest's `[[credentials]] name` matches).
    pub name: String,
    /// The vault service (`google-workspace`).
    pub service: String,
    /// The OAuth facts, when the payload carries an `oauth` object.
    pub oauth: Option<SealedOAuthFacts>,
    /// A static credential's top-level `allowed_egress_hosts` (empty for a
    /// bundle, whose list is in [`SealedOAuthFacts`]).
    pub allowed_egress_hosts: Vec<String>,
}

/// What a read of the vault produced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VaultFacts {
    /// No vault is enrolled: nothing is sealed.
    Absent,
    /// The vault could not be unlocked; the reason holds no secret.
    Locked(String),
    /// A sealed service credential did not open or parse, or is not the one its
    /// object id stands for; the reason names the object id, never its content.
    Unreadable(String),
    /// Every sealed service credential, in object-id order.
    Read(Vec<SealedServiceCredential>),
}

/// Where the daemon reads its sealed service credentials' facts.
pub trait ServiceCredentialFacts: Send + Sync + std::fmt::Debug {
    /// The facts of every sealed service credential. Blocking: it may unlock
    /// the vault.
    fn read(&self) -> Arc<VaultFacts>;
}

/// A shared reader.
pub type SharedServiceCredentialFacts = Arc<dyn ServiceCredentialFacts>;

/// The production reader: the daemon's device vault, read at most once per
/// [`FACTS_TTL`].
pub struct VaultServiceCredentialFacts {
    credentials_dir: PathBuf,
    passphrase: Option<Zeroizing<String>>,
    ttl: Duration,
    /// The last read and when it was made. Held across a read, so concurrent
    /// callers wait for it rather than each unlocking the vault.
    cached: Mutex<Option<(Instant, Arc<VaultFacts>)>>,
}

impl std::fmt::Debug for VaultServiceCredentialFacts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VaultServiceCredentialFacts")
            .field("credentials_dir", &self.credentials_dir)
            .field(
                "passphrase",
                &self.passphrase.as_ref().map(|_| "<redacted>"),
            )
            .field("ttl", &self.ttl)
            .finish()
    }
}

impl VaultServiceCredentialFacts {
    /// A reader over the vault in `credentials_dir`.
    pub fn new(credentials_dir: PathBuf, passphrase: Option<String>) -> Self {
        Self {
            credentials_dir,
            passphrase: passphrase.filter(|p| !p.is_empty()).map(Zeroizing::new),
            ttl: FACTS_TTL,
            cached: Mutex::new(None),
        }
    }

    /// The reader of a daemon whose credential registry lives in
    /// `credentials_dir`, with the passphrase from `AH_VAULT_PASSPHRASE`, or
    /// the file `AH_VAULT_PASSPHRASE_FILE` names, if the daemon's environment
    /// holds one (`ah_vault::passphrase_from_environment`).
    pub fn from_environment(credentials_dir: PathBuf) -> Self {
        Self::new(credentials_dir, ah_vault::passphrase_from_environment())
    }

    /// The same reader keeping a read for `ttl` instead of [`FACTS_TTL`]
    /// (`Duration::ZERO` reads the vault every time).
    #[must_use]
    pub fn with_ttl(mut self, ttl: Duration) -> Self {
        self.ttl = ttl;
        self
    }

    fn read_vault(&self) -> VaultFacts {
        let mut vault = ah_vault::Vault::open(&self.credentials_dir);
        if !vault.is_initialized() {
            return VaultFacts::Absent;
        }
        let unlocked = match &self.passphrase {
            Some(passphrase) => vault.unlock(passphrase),
            None => vault.unlock_with_method(ah_vault::UnlockMethod::OsKeychain, None),
        };
        if let Err(error) = unlocked {
            return VaultFacts::Locked(format!("the vault could not be unlocked: {error}"));
        }
        let facts = sealed_facts(&mut vault);
        vault.lock();
        facts
    }
}

/// Open every sealed service credential of an unlocked `vault` and keep its
/// facts. Any object that does not open or parse, or that holds another
/// credential than its id says, makes the whole read unreadable: which
/// credential it was meant to be is then not known.
fn sealed_facts(vault: &mut ah_vault::Vault) -> VaultFacts {
    let ids = match vault.service_credential_ids() {
        Ok(ids) => ids,
        Err(error) => {
            return VaultFacts::Unreadable(format!(
                "the vault's service credentials could not be listed: {error}"
            ));
        }
    };
    let mut credentials = Vec::with_capacity(ids.len());
    for id in ids {
        let bytes = match vault.open_object(&id) {
            Ok(bytes) => Zeroizing::new(bytes),
            Err(error) => {
                return VaultFacts::Unreadable(format!(
                    "the sealed service credential {id} could not be opened: {error}"
                ));
            }
        };
        match facts_of_payload(&bytes) {
            Some(facts) if ah_vault::svc_object_id(&facts.name, &facts.service) == id => {
                credentials.push(facts);
            }
            Some(_) => {
                return VaultFacts::Unreadable(
                    ah_vault::VaultError::ServiceCredentialMismatch(id).to_string(),
                );
            }
            None => {
                return VaultFacts::Unreadable(format!(
                    "the sealed service credential {id} is not a service credential payload"
                ));
            }
        }
    }
    VaultFacts::Read(credentials)
}

/// A JSON string list at `value`, ignoring anything that is not a string.
fn string_list(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default()
}

/// The facts of one sealed payload, or `None` when it is not a service
/// credential payload (no string `name` and `service`). The parsed document
/// holds the secret, so it lives only inside this function; a parse error is
/// not propagated because its message can quote the text.
fn facts_of_payload(bytes: &[u8]) -> Option<SealedServiceCredential> {
    let payload: Value = serde_json::from_slice(bytes).ok()?;
    let name = payload.get("name")?.as_str()?.to_string();
    let service = payload.get("service")?.as_str()?.to_string();
    let oauth =
        payload
            .get("oauth")
            .filter(|oauth| oauth.is_object())
            .map(|oauth| SealedOAuthFacts {
                expires_at: oauth.get("expires_at").and_then(Value::as_u64),
                refresh_token_stored: oauth
                    .get("refresh_token")
                    .and_then(Value::as_str)
                    .is_some_and(|token| !token.is_empty()),
                allowed_egress_hosts: string_list(oauth.get("allowed_egress_hosts")),
            });
    let allowed_egress_hosts = if oauth.is_some() {
        Vec::new()
    } else {
        string_list(payload.get("allowed_egress_hosts"))
    };
    Some(SealedServiceCredential {
        name,
        service,
        oauth,
        allowed_egress_hosts,
    })
}

impl ServiceCredentialFacts for VaultServiceCredentialFacts {
    fn read(&self) -> Arc<VaultFacts> {
        let mut cached = self.cached.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((at, facts)) = cached.as_ref() {
            if at.elapsed() < self.ttl {
                return Arc::clone(facts);
            }
        }
        let facts = Arc::new(self.read_vault());
        *cached = Some((Instant::now(), Arc::clone(&facts)));
        facts
    }
}

#[cfg(test)]
mod tests {
    //! Against a real vault in a temporary directory (created and unlocked
    //! with a passphrase, as `session_credentials`' tests do); nothing is
    //! mocked.

    use super::*;

    const PASS: &str = "correct horse battery staple";

    fn vault_dir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut vault = ah_vault::Vault::open(dir.path());
        vault.create(PASS).expect("create the vault");
        vault.lock();
        dir
    }

    fn seal(dir: &std::path::Path, payload: &serde_json::Value) {
        let mut vault = ah_vault::Vault::open(dir);
        vault.unlock(PASS).expect("unlock");
        let name = payload["name"].as_str().expect("name");
        let service = payload["service"].as_str().expect("service");
        vault
            .seal_service_credential(name, service, &serde_json::to_vec(payload).expect("json"))
            .expect("seal");
        vault.lock();
    }

    /// An object that holds another credential than its id says makes the vault unreadable; the problem names
    /// the id only. With the right credential saved again it is readable.
    #[test]
    fn an_object_that_holds_another_credential_is_not_reported_as_one() {
        let dir = vault_dir();
        let payload = |name: &str| serde_json::json!({"name": name, "service": "stripe", "kind": "api_key", "secret": "OTHER-SECRET"});
        let mut vault = ah_vault::Vault::open(dir.path());
        vault.unlock(PASS).expect("unlock");
        vault
            .seal_service_credential(
                "wanted",
                "stripe",
                payload("another").to_string().as_bytes(),
            )
            .expect("seal");
        vault.lock();
        let read = || {
            let facts =
                VaultServiceCredentialFacts::new(dir.path().to_path_buf(), Some(PASS.into()));
            (*facts.read()).clone()
        };
        let VaultFacts::Unreadable(problem) = read() else {
            panic!("expected an unreadable vault");
        };
        assert!(
            problem.contains(&ah_vault::svc_object_id("wanted", "stripe")),
            "{problem}"
        );
        assert!(
            !problem.contains("another") && !problem.contains("OTHER-SECRET"),
            "{problem}"
        );
        seal(dir.path(), &payload("wanted"));
        assert!(
            matches!(read(), VaultFacts::Read(all) if all.len() == 1 && all[0].name == "wanted")
        );
    }

    /// An OAuth bundle and a static key read back as their facts and nothing
    /// else; a missing vault is `Absent` and a wrong passphrase `Locked`.
    #[test]
    fn the_facts_of_sealed_credentials_hold_no_secret() {
        let dir = vault_dir();
        seal(
            dir.path(),
            &serde_json::json!({
                "name": "google-workspace-oauth", "service": "google-workspace",
                "kind": "oauth_subscription", "secret": "ya29.ACCESS-SECRET",
                "oauth": {
                    "schema": "ah.service_credential.oauth.v1",
                    "refresh_token": "1//REFRESH-SECRET", "expires_at": 1_000,
                    "allowed_egress_hosts": ["docs.googleapis.com"],
                    "token_url": "https://oauth2.googleapis.com/token",
                    "client_id": "cid", "client_secret": "CLIENT-SECRET", "client_auth": "body",
                    "scopes": [], "realm_id": null
                }
            }),
        );
        seal(
            dir.path(),
            &serde_json::json!({
                "name": "stripe-restricted-key", "service": "stripe", "kind": "api_key",
                "secret": "rk_live_STATIC-SECRET", "allowed_egress_hosts": ["api.stripe.com"]
            }),
        );
        let reader = VaultServiceCredentialFacts::new(dir.path().to_path_buf(), Some(PASS.into()));
        let facts = reader.read();
        let VaultFacts::Read(credentials) = facts.as_ref() else {
            panic!("expected a read, got {facts:?}");
        };
        let mut credentials = credentials.clone();
        credentials.sort_by(|a, b| a.name.cmp(&b.name));
        assert_eq!(
            credentials,
            vec![
                SealedServiceCredential {
                    name: "google-workspace-oauth".into(),
                    service: "google-workspace".into(),
                    oauth: Some(SealedOAuthFacts {
                        expires_at: Some(1_000),
                        refresh_token_stored: true,
                        allowed_egress_hosts: vec!["docs.googleapis.com".into()],
                    }),
                    allowed_egress_hosts: vec![],
                },
                SealedServiceCredential {
                    name: "stripe-restricted-key".into(),
                    service: "stripe".into(),
                    oauth: None,
                    allowed_egress_hosts: vec!["api.stripe.com".into()],
                },
            ]
        );
        let debug = format!("{facts:?}");
        for secret in [
            "ACCESS-SECRET",
            "REFRESH-SECRET",
            "CLIENT-SECRET",
            "STATIC-SECRET",
        ] {
            assert!(
                !debug.contains(secret),
                "{secret} reached the facts: {debug}"
            );
        }

        let absent = tempfile::tempdir().expect("tempdir");
        assert_eq!(
            *VaultServiceCredentialFacts::new(absent.path().to_path_buf(), Some(PASS.into()))
                .read(),
            VaultFacts::Absent
        );
        let locked =
            VaultServiceCredentialFacts::new(dir.path().to_path_buf(), Some("wrong".into())).read();
        assert!(
            matches!(locked.as_ref(), VaultFacts::Locked(reason) if reason.contains("could not be unlocked")),
            "{locked:?}"
        );
    }

    /// One read answers until the TTL lapses: a credential sealed meanwhile
    /// appears only on a reader that reads again.
    #[test]
    fn a_read_is_reused_within_its_ttl() {
        let dir = vault_dir();
        let cached = VaultServiceCredentialFacts::new(dir.path().to_path_buf(), Some(PASS.into()));
        let fresh = VaultServiceCredentialFacts::new(dir.path().to_path_buf(), Some(PASS.into()))
            .with_ttl(Duration::ZERO);
        assert_eq!(*cached.read(), VaultFacts::Read(vec![]));
        assert_eq!(*fresh.read(), VaultFacts::Read(vec![]));
        seal(
            dir.path(),
            &serde_json::json!({
                "name": "figma-pat", "service": "figma", "kind": "bearer_token", "secret": "x"
            }),
        );
        assert_eq!(*cached.read(), VaultFacts::Read(vec![]), "within the TTL");
        assert!(
            matches!(fresh.read().as_ref(), VaultFacts::Read(list) if list.len() == 1),
            "a zero TTL reads again"
        );
    }
}
