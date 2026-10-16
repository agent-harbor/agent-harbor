// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Executor credential grants: the single-use references that durable
//! `ExecuteAgent` commands carry instead of credential values
//! (`specs/Durable-Execution-State-and-HA.md` §4, "No long-lived secrets in
//! durable payloads"; `specs/Hosted-Tenant-Isolation.md` design rule 14).
//!
//! A command in the durable queue is readable by everything that reads the
//! `commands` table, for as long as it is in flight. So the server never puts
//! a credential into one. It seals the run's credentials into a **grant**:
//!
//! * one grant per command, keyed by the command id and bound to the target
//!   executor and its organization;
//! * the credentials sealed with the deployment's executor credential key
//!   ([`ExecutorCredentialKey`], `AH_EXECUTOR_CREDENTIAL_KEY`), which no
//!   database holds, under the key-committing AEAD of `ah-vault-crypto`, with
//!   the binding as associated data, so a sealed bundle opens only for the row
//!   it was sealed for;
//! * an opaque **reference** ([`CREDENTIAL_REFERENCE_PREFIX`] followed by 32
//!   random bytes), of which the grant stores only the SHA-256. The command
//!   carries the reference and nothing else.
//!
//! When the executor starts the run it redeems the reference over its own
//! SVID-authenticated connection. The gateway terminating that connection
//! knows the executor and organization from the validated SVID, and
//! [`ExecutorCredentialGrantStore::redeem`] releases the credentials only when
//!
//! * the grant is bound to exactly that executor, that organization and the
//!   command the reference is presented for;
//! * the reference hashes to the grant's hash;
//! * the grant has not been redeemed, and has not expired (it expires with its
//!   command);
//! * its command is still in flight (`claimed` or `sent`) and unexpired, so a
//!   finished, cancelled or dead-lettered run redeems nothing.
//!
//! The first redemption burns the grant: the transaction that admits it
//! clears the sealed bundle and stamps `redeemed_at` with a conditional
//! update only one redemption can satisfy, so a replay, a second redemption
//! or a racing one finds nothing. Deleting the command deletes its
//! grant, and the dispatch that sees the command finish deletes it at once
//! ([`ExecutorCredentialGrantStore::revoke`]).
//!
//! Recovery after a server restart re-dispatches the command: a dispatch that
//! finds its command still `queued` replaces the payload and the grant
//! together with a freshly sealed one under a new reference
//! ([`crate::CommandStore::enqueue_with_credential_grant`]); one that finds it
//! already claimed or delivered leaves both alone, so the executor's
//! reference stays redeemable.
//!
//! Nothing here logs a reference, a hash input or a credential value.

use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};
use sqlx::{AnyPool, Row};

use crate::db_time::{conn_is_postgres, db_now_conn};
use crate::dialect::portable_conn;

/// The prefix of every credential reference: the format version. The wire
/// contract (`ah_executor_control_proto::CREDENTIAL_REFERENCE_PREFIX`) names
/// the same string.
pub const CREDENTIAL_REFERENCE_PREFIX: &str = "ahcr1.";

/// The environment variable that carries the deployment's executor credential
/// key: exactly 32 bytes, hex or standard base64, shared by every REST replica
/// (which seals) and every executor gateway (which unseals), and held by no
/// database.
pub const EXECUTOR_CREDENTIAL_KEY_ENV: &str = "AH_EXECUTOR_CREDENTIAL_KEY";

/// The hosted executor gateway's policy on `executor_credential_grants`:
/// `ALL`, scoped to the gateway login, `USING (true) WITH CHECK (true)`. Its
/// privileges bound it further: SELECT, and UPDATE of
/// [`HOSTED_CREDENTIAL_GRANTS_GATEWAY_UPDATE_COLUMNS`] only, so it can burn a
/// grant and nothing else. The organization is part of its redeeming
/// statement, from the connection's validated SVID.
pub const HOSTED_CREDENTIAL_GRANTS_GATEWAY_POLICY: &str = "ah_executor_gateway_credential_redeem";

/// The `executor_credential_grants` columns the gateway may update: the burn.
/// Sorted.
pub const HOSTED_CREDENTIAL_GRANTS_GATEWAY_UPDATE_COLUMNS: [&str; 2] =
    ["redeemed_at", "sealed_bundle"];

/// The product background login's policy on `executor_credential_grants`
/// (the login that dispatches hosted commands): `ALL`, constant `true`, like
/// its policy on the delivery journal's sources.
pub const HOSTED_CREDENTIAL_GRANTS_DELIVERY_POLICY: &str = "ah_session_delivery_worker";

/// The associated-data domain of a sealed bundle.
const SEAL_DOMAIN: &str = "ah-executor-credential-grant-v1";

/// The deployment's executor credential key. `Debug` never renders it.
#[derive(Clone)]
pub struct ExecutorCredentialKey(Arc<ah_vault_crypto::SymmetricKey>);

impl std::fmt::Debug for ExecutorCredentialKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ExecutorCredentialKey([REDACTED])")
    }
}

impl ExecutorCredentialKey {
    /// A key from exactly 32 bytes.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let bytes: [u8; ah_vault_crypto::KEY_LEN] = bytes.try_into().ok()?;
        Some(Self(Arc::new(ah_vault_crypto::SymmetricKey::from_bytes(
            bytes,
        ))))
    }

    /// Decode an operator-supplied key: exactly 32 bytes as hex (64
    /// characters) or standard base64, the encodings the other deployment keys
    /// accept. `None` for anything else.
    pub fn decode(raw: &str) -> Option<Self> {
        Self::from_bytes(&decode_deployment_key(raw)?)
    }
}

/// Decode an operator-supplied deployment key: hex (64 characters) or standard
/// base64. The caller checks the length. Shared by every deployment key this
/// crate decodes ([`ExecutorCredentialKey`],
/// [`crate::inbound_login_mailboxes::LoginMailKey`]) so they accept identical
/// encodings.
pub(crate) fn decode_deployment_key(raw: &str) -> Option<Vec<u8>> {
    let raw = raw.trim();
    if raw.len() == 64 && raw.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return hex::decode(raw).ok();
    }
    STANDARD.decode(raw).ok()
}

/// What a grant is bound to. Every value comes from the server's own records
/// when a grant is sealed, and from the connection's validated SVID (executor
/// and organization) and the presented command when it is redeemed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GrantBinding<'a> {
    pub org_id: &'a str,
    pub executor_id: &'a str,
    pub command_id: &'a str,
}

impl GrantBinding<'_> {
    /// The associated data a bundle is sealed under: the domain and each
    /// binding value, length-prefixed so no two bindings share an encoding.
    fn associated_data(&self) -> Vec<u8> {
        let mut aad = Vec::new();
        for part in [SEAL_DOMAIN, self.org_id, self.executor_id, self.command_id] {
            aad.extend_from_slice(&(part.len() as u64).to_be_bytes());
            aad.extend_from_slice(part.as_bytes());
        }
        aad
    }
}

/// A freshly sealed grant, ready to be installed with its command.
pub struct SealedCredentialGrant {
    /// The opaque reference the command carries. It is the only copy: the
    /// grant stores its hash.
    pub reference: String,
    /// SHA-256 (hex) of [`Self::reference`].
    pub secret_sha256: String,
    /// The sealed bundle, base64.
    pub sealed_bundle: String,
}

impl std::fmt::Debug for SealedCredentialGrant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SealedCredentialGrant")
            .field("reference", &"<redacted>")
            .field("secret_sha256", &"<redacted>")
            .field(
                "sealed_bundle",
                &format_args!("<{} bytes>", self.sealed_bundle.len()),
            )
            .finish()
    }
}

/// Errors sealing or opening a credential bundle.
#[derive(Debug, thiserror::Error)]
pub enum CredentialSealError {
    #[error("sealing the executor credentials failed: {0}")]
    Seal(String),
    #[error("the sealed executor credentials do not open with this key and binding")]
    Open,
}

/// Seal `plaintext` (the serialized credential bundle) into a new grant for
/// `binding`, under a fresh reference.
pub fn seal_credential_grant(
    key: &ExecutorCredentialKey,
    binding: &GrantBinding<'_>,
    plaintext: &[u8],
) -> Result<SealedCredentialGrant, CredentialSealError> {
    // 32 bytes from the OS CSPRNG (the vault crate's key generator).
    let secret = ah_vault_crypto::SymmetricKey::generate();
    let reference = format!(
        "{CREDENTIAL_REFERENCE_PREFIX}{}",
        URL_SAFE_NO_PAD.encode(secret.as_bytes())
    );
    let sealed = ah_vault_crypto::aead::seal(
        ah_vault_crypto::aead::AeadAlg::XChaCha20Poly1305,
        &key.0,
        plaintext,
        &binding.associated_data(),
    )
    .map_err(|error| CredentialSealError::Seal(error.to_string()))?;
    Ok(SealedCredentialGrant {
        secret_sha256: reference_sha256(&reference),
        reference,
        sealed_bundle: STANDARD.encode(sealed),
    })
}

/// Open a sealed bundle for `binding`.
fn open_sealed_bundle(
    key: &ExecutorCredentialKey,
    binding: &GrantBinding<'_>,
    sealed_bundle: &str,
) -> Result<Vec<u8>, CredentialSealError> {
    let blob = STANDARD.decode(sealed_bundle).map_err(|_| CredentialSealError::Open)?;
    ah_vault_crypto::aead::open(&key.0, &blob, &binding.associated_data())
        .map_err(|_| CredentialSealError::Open)
}

/// SHA-256 (hex) of a reference: what a grant stores in place of it.
pub fn reference_sha256(reference: &str) -> String {
    hex::encode(Sha256::digest(reference.as_bytes()))
}

/// Why a redemption released nothing. The peer is told none of this (every
/// refusal looks alike to it); the gateway logs it.
#[derive(Debug, thiserror::Error)]
pub enum CredentialRedemptionError {
    /// The reference is not of the reference format.
    #[error("the credential reference is malformed")]
    Malformed,
    /// No live grant matches: unknown reference, another executor's,
    /// organization's or command's, already redeemed, expired, or its command
    /// is no longer in flight.
    #[error(
        "no live credential grant is bound to this executor, organization, command and reference"
    )]
    NotRedeemable,
    /// The grant matched, but its bundle does not open with this gateway's
    /// key (a deployment whose replicas disagree on
    /// `AH_EXECUTOR_CREDENTIAL_KEY`). Nothing is released and the grant is
    /// not spent.
    #[error("the credential grant does not open with this gateway's executor credential key")]
    Unseal,
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
}

/// The new grant [`crate::CommandStore::enqueue_with_credential_grant`]
/// installs with its command.
#[derive(Debug, Clone, Copy)]
pub struct NewCredentialGrant<'a> {
    pub secret_sha256: &'a str,
    pub sealed_bundle: &'a str,
}

/// Whether [`crate::CommandStore::enqueue_with_credential_grant`] installed
/// this dispatch's payload and grant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialGrantInstall {
    /// The command was new, or still `queued`: its payload and grant are this
    /// dispatch's.
    Installed,
    /// The command was already claimed, delivered or finished: the earlier
    /// dispatch's payload and grant stand, untouched.
    Kept,
}

/// Store over `executor_credential_grants`.
pub struct ExecutorCredentialGrantStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> ExecutorCredentialGrantStore<'a> {
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// Redeem `reference` for the executor and organization of the calling
    /// connection and the command it names, burning the grant, and return the
    /// opened bundle. See the module documentation for every condition.
    ///
    /// The read and the burn run in one transaction, and the burn is a
    /// conditional update that only the first redemption satisfies: whoever
    /// commits it holds the only release. The bundle is opened before the
    /// burn commits, so a gateway with the wrong key leaves the grant
    /// redeemable by one with the right key.
    ///
    /// On SQLite the transaction writes first (`specs/State-Persistence.md`,
    /// "A transaction that will write must write first"): a deferred
    /// transaction that read the grant before another connection committed
    /// could not be promoted to a writer and would fail with `SQLITE_BUSY`
    /// instead of waiting its turn. On PostgreSQL the conditional burn is the
    /// serialization point: a racing redemption waits for the first one's
    /// row lock and then matches nothing.
    pub async fn redeem(
        &self,
        key: &ExecutorCredentialKey,
        binding: &GrantBinding<'_>,
        reference: &str,
    ) -> Result<Vec<u8>, CredentialRedemptionError> {
        let well_formed = reference
            .strip_prefix(CREDENTIAL_REFERENCE_PREFIX)
            .and_then(|secret| URL_SAFE_NO_PAD.decode(secret).ok())
            .is_some_and(|secret| secret.len() == ah_vault_crypto::KEY_LEN);
        if !well_formed {
            return Err(CredentialRedemptionError::Malformed);
        }
        let secret_sha256 = reference_sha256(reference);

        let mut tx = self.pool.begin().await?;
        if !conn_is_postgres(tx.as_mut()) {
            // Take the writer lock before the read (see above).
            sqlx::query(
                "UPDATE executor_credential_grants SET redeemed_at = redeemed_at WHERE 1 = 0",
            )
            .execute(tx.as_mut())
            .await?;
        }
        let now = db_now_conn(tx.as_mut()).await?;
        let select = portable_conn(
            tx.as_mut(),
            "SELECT grant_row.sealed_bundle FROM executor_credential_grants grant_row \
             WHERE grant_row.command_id = ? AND grant_row.org_id = ? \
               AND grant_row.executor_id = ? AND grant_row.secret_sha256 = ? \
               AND grant_row.redeemed_at IS NULL AND grant_row.sealed_bundle IS NOT NULL \
               AND grant_row.expires_at > ? \
               AND EXISTS (SELECT 1 FROM commands command_row \
                 WHERE command_row.command_id = grant_row.command_id \
                   AND command_row.org_id = grant_row.org_id \
                   AND command_row.executor_id = grant_row.executor_id \
                   AND command_row.state IN ('claimed', 'sent') \
                   AND (command_row.expires_at IS NULL OR command_row.expires_at > ?))",
        );
        let sealed: Option<String> = sqlx::query(&select)
            .bind(binding.command_id)
            .bind(binding.org_id)
            .bind(binding.executor_id)
            .bind(&secret_sha256)
            .bind(&now)
            .bind(&now)
            .fetch_optional(tx.as_mut())
            .await?
            .map(|row| row.try_get::<String, _>("sealed_bundle"))
            .transpose()?;
        let Some(sealed) = sealed else {
            return Err(CredentialRedemptionError::NotRedeemable);
        };
        let plaintext = open_sealed_bundle(key, binding, &sealed)
            .map_err(|_| CredentialRedemptionError::Unseal)?;

        let burn = portable_conn(
            tx.as_mut(),
            "UPDATE executor_credential_grants SET sealed_bundle = NULL, redeemed_at = ? \
             WHERE command_id = ? AND org_id = ? AND executor_id = ? AND secret_sha256 = ? \
               AND redeemed_at IS NULL AND sealed_bundle IS NOT NULL",
        );
        let burned = sqlx::query(&burn)
            .bind(&now)
            .bind(binding.command_id)
            .bind(binding.org_id)
            .bind(binding.executor_id)
            .bind(&secret_sha256)
            .execute(tx.as_mut())
            .await?
            .rows_affected();
        if burned != 1 {
            // A concurrent redemption burned it between the read and here.
            return Err(CredentialRedemptionError::NotRedeemable);
        }
        tx.commit().await?;
        Ok(plaintext)
    }

    /// Delete the grant of a command that no longer needs it (it finished).
    /// Returns whether a grant was deleted.
    pub async fn revoke(&self, command_id: &str) -> Result<bool, sqlx::Error> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            &mut conn,
            "DELETE FROM executor_credential_grants WHERE command_id = ?",
        );
        let deleted = sqlx::query(&sql).bind(command_id).execute(&mut *conn).await?;
        Ok(deleted.rows_affected() > 0)
    }

    /// Whether the command has a grant that can still be redeemed (test and
    /// diagnostics support; reads no secret).
    pub async fn is_live(&self, command_id: &str) -> Result<bool, sqlx::Error> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            &mut conn,
            "SELECT COUNT(*) FROM executor_credential_grants \
             WHERE command_id = ? AND redeemed_at IS NULL AND sealed_bundle IS NOT NULL",
        );
        let count: i64 = sqlx::query_scalar(&sql).bind(command_id).fetch_one(&mut *conn).await?;
        Ok(count > 0)
    }
}

/// Install `grant` for the command `command_id` in an open transaction (the
/// command row already exists in it): insert it, or replace the command's
/// earlier grant. The grant expires with the command.
pub(crate) async fn upsert_grant_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Any>,
    command_id: &str,
    org_id: &str,
    executor_id: &str,
    grant: &NewCredentialGrant<'_>,
    now: &str,
) -> Result<(), sqlx::Error> {
    let sql = portable_conn(
        tx.as_mut(),
        "INSERT INTO executor_credential_grants \
             (command_id, org_id, executor_id, secret_sha256, sealed_bundle, \
              created_at, expires_at, redeemed_at) \
         SELECT command_id, org_id, executor_id, ?, ?, ?, expires_at, NULL \
           FROM commands WHERE command_id = ? AND org_id = ? AND executor_id = ? \
            AND expires_at IS NOT NULL \
         ON CONFLICT (command_id) DO UPDATE SET \
             org_id = excluded.org_id, executor_id = excluded.executor_id, \
             secret_sha256 = excluded.secret_sha256, \
             sealed_bundle = excluded.sealed_bundle, created_at = excluded.created_at, \
             expires_at = excluded.expires_at, redeemed_at = NULL",
    );
    let installed = sqlx::query(&sql)
        .bind(grant.secret_sha256)
        .bind(grant.sealed_bundle)
        .bind(now)
        .bind(command_id)
        .bind(org_id)
        .bind(executor_id)
        .execute(tx.as_mut())
        .await?
        .rows_affected();
    if installed != 1 {
        return Err(sqlx::Error::Protocol(format!(
            "no credential grant was installed for command {command_id:?}: a credentialed \
             command must exist with this executor and organization and carry an expiry"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binding() -> GrantBinding<'static> {
        GrantBinding {
            org_id: "org-1",
            executor_id: "executor-1",
            command_id: "command-1",
        }
    }

    #[test]
    fn a_sealed_bundle_opens_only_for_its_key_and_binding() {
        let key = ExecutorCredentialKey::from_bytes(&[7u8; 32]).expect("key");
        let sealed = seal_credential_grant(&key, &binding(), b"bundle").expect("seal");
        assert!(sealed.reference.starts_with(CREDENTIAL_REFERENCE_PREFIX));
        assert_eq!(sealed.secret_sha256, reference_sha256(&sealed.reference));
        assert_eq!(sealed.secret_sha256.len(), 64);
        assert!(!sealed.sealed_bundle.contains("bundle"));
        assert_eq!(
            open_sealed_bundle(&key, &binding(), &sealed.sealed_bundle).expect("open"),
            b"bundle"
        );
        let other_key = ExecutorCredentialKey::from_bytes(&[8u8; 32]).expect("key");
        assert!(open_sealed_bundle(&other_key, &binding(), &sealed.sealed_bundle).is_err());
        for other in [
            GrantBinding {
                org_id: "org-2",
                ..binding()
            },
            GrantBinding {
                executor_id: "executor-2",
                ..binding()
            },
            GrantBinding {
                command_id: "command-2",
                ..binding()
            },
        ] {
            assert!(
                open_sealed_bundle(&key, &other, &sealed.sealed_bundle).is_err(),
                "a bundle sealed for {:?} opened for {other:?}",
                binding()
            );
        }
        // Two grants for the same binding never share a reference.
        let again = seal_credential_grant(&key, &binding(), b"bundle").expect("seal");
        assert_ne!(again.reference, sealed.reference);
    }

    #[test]
    fn the_key_decodes_only_exactly_32_bytes_and_never_renders() {
        let hex_key = "ab".repeat(32);
        assert!(ExecutorCredentialKey::decode(&hex_key).is_some());
        assert!(ExecutorCredentialKey::decode(&STANDARD.encode([1u8; 32])).is_some());
        assert!(ExecutorCredentialKey::decode(&"ab".repeat(31)).is_none());
        assert!(ExecutorCredentialKey::decode(&STANDARD.encode([1u8; 31])).is_none());
        assert!(ExecutorCredentialKey::decode("").is_none());
        let key = ExecutorCredentialKey::decode(&hex_key).expect("key");
        assert_eq!(format!("{key:?}"), "ExecutorCredentialKey([REDACTED])");
        let sealed = seal_credential_grant(&key, &binding(), b"x").expect("seal");
        let rendered = format!("{sealed:?}");
        assert!(!rendered.contains(&sealed.reference) && !rendered.contains(&sealed.secret_sha256));
    }
}
