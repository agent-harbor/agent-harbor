// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The shared state of the inbound email bridge's login mailboxes
//! (`specs/Communication-Channels.md` §"Inbound email: agent mailboxes",
//! "Shared login state"; `specs/Email-Login-Link-Forwarding.md`).
//!
//! Backs `inbound_login_addresses` and `inbound_login_requests`, introduced by
//! `20261016000001_inbound_login_mailboxes.up.sql`. The correlation rules
//! (which pending login a mail belongs to) live in
//! `ah_credentials::login_mailboxes`; this module is the storage underneath
//! it, and owns the two properties that must hold across replicas:
//!
//! * **At most one held mail per pending login.** [`InboundLoginMailboxStore::hold`]
//!   is one conditional update (`sealed_mail IS NULL`, unexpired), so of two
//!   replicas holding mail for the same login one wins and the other learns
//!   that mail is already waiting.
//! * **Single-use consumption.** [`InboundLoginMailboxStore::take`] reads the
//!   oldest held mail of an account and deletes its login in one transaction
//!   whose conditional delete only one taker can satisfy. On SQLite the
//!   transaction writes first (`specs/State-Persistence.md`, "A transaction
//!   that will write must write first"), so a racing taker waits for the
//!   writer lock instead of failing with `SQLITE_BUSY`; on PostgreSQL the
//!   conditional delete is the serialization point (a racing taker waits for
//!   the first one's row lock and then deletes nothing).
//!
//! Held mail is sealed with the key-committing AEAD of `ah-vault-crypto`
//! (XChaCha20-Poly1305, as executor credential grants are) under the
//! deployment's [`LoginMailKey`], with the login's nonce and account as
//! associated data, so a sealed mail opens only for the row it was sealed for.
//! The key is held by no database.
//!
//! Times are Unix milliseconds supplied by the caller (the server clock;
//! correlation windows are measured when Agent Harbor sees the mail). Logins
//! whose window has passed are deleted, with their held mail, by
//! [`InboundLoginMailboxStore::prune_expired`], which the caller runs on every
//! delivery to a registered address, login opened and take, so the table stays
//! bounded by the logins opened per window without a background task.
//!
//! Nothing here logs a token, an address, a sealed mail or its plaintext.

use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use sqlx::{AnyPool, Row};

use crate::Result;
use crate::db_time::conn_is_postgres;
use crate::dialect::{portable, portable_conn};
use crate::executor_credential_grants::decode_deployment_key;

/// The environment variable that carries the deployment's login mail key:
/// exactly 32 bytes, hex or standard base64, shared by every replica and held
/// by no database.
pub const INBOUND_LOGIN_MAIL_KEY_ENV: &str = "AH_INBOUND_LOGIN_MAIL_KEY";

/// How long a login mailbox's arrival record keeps a row: 24 hours.
pub const LOGIN_ARRIVAL_RETENTION_MS: i64 = 24 * 60 * 60 * 1000;

/// The associated-data domain of a sealed login mail.
const SEAL_DOMAIN: &str = "ah-inbound-login-mail-v1";

/// How many times [`InboundLoginMailboxStore::take`] retries after losing a
/// race for the mail it read. Each retry reads afresh, so a loser that finds
/// other held mail of the account takes that instead.
const TAKE_ATTEMPTS: usize = 3;

/// The deployment's login mail key, which seals login mail held for a pending
/// login. `Debug` never renders it.
#[derive(Clone)]
pub struct LoginMailKey(Arc<ah_vault_crypto::SymmetricKey>);

impl std::fmt::Debug for LoginMailKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LoginMailKey([REDACTED])")
    }
}

impl LoginMailKey {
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

    /// A fresh random key known only to this process: what a single-process
    /// server uses when no deployment key is configured. Mail sealed under it
    /// does not open in another process or after a restart.
    pub fn generate_for_process() -> Self {
        // 32 bytes from the OS CSPRNG (the vault crate's key generator).
        Self(Arc::new(ah_vault_crypto::SymmetricKey::generate()))
    }
}

/// The registry key of a login token: the lowercase hex SHA-256 of the
/// canonical (lowercase) token. The token is 128 random bits, so the unsalted
/// hash is not invertible; the token itself is stored nowhere.
pub fn login_token_sha256(token: &str) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(token.to_ascii_lowercase().as_bytes()))
}

/// The associated data a mail is sealed under: the domain, the login's nonce
/// and its account, length-prefixed so no two bindings share an encoding.
fn associated_data(nonce: &str, account: &str) -> Vec<u8> {
    let mut aad = Vec::new();
    for part in [SEAL_DOMAIN, nonce, account] {
        aad.extend_from_slice(&(part.len() as u64).to_be_bytes());
        aad.extend_from_slice(part.as_bytes());
    }
    aad
}

fn seal(key: &LoginMailKey, nonce: &str, account: &str, plaintext: &[u8]) -> Result<String> {
    let sealed = ah_vault_crypto::aead::seal(
        ah_vault_crypto::aead::AeadAlg::XChaCha20Poly1305,
        &key.0,
        plaintext,
        &associated_data(nonce, account),
    )
    .map_err(|error| crate::Error::generic(format!("sealing held login mail failed: {error}")))?;
    Ok(STANDARD.encode(sealed))
}

/// Open a sealed mail. The returned buffer holds the plaintext; the caller
/// owns wiping it (`ah_credentials::login_mailboxes` moves it into a buffer
/// that is wiped when dropped — moving a `Vec` does not copy its contents).
fn open(key: &LoginMailKey, nonce: &str, account: &str, sealed: &str) -> Option<Vec<u8>> {
    let blob = STANDARD.decode(sealed).ok()?;
    ah_vault_crypto::aead::open(&key.0, &blob, &associated_data(nonce, account)).ok()
}

/// A registered login address, as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginAddressRow {
    /// The account the address routes mail for.
    pub account: String,
    /// The user slug of the address, `None` under a slug-less template.
    pub slug: Option<String>,
}

/// A pending login to open.
#[derive(Debug, Clone, Copy)]
pub struct NewLoginRequest<'a> {
    /// The correlation nonce (the row's key).
    pub nonce: &'a str,
    /// The account the login is for.
    pub account: &'a str,
    /// The sender domains the login accepts.
    pub allowed_sender_domains: &'a [String],
    /// A substring the subject must contain, if any.
    pub subject_contains: Option<&'a str>,
    /// When the login was opened, Unix milliseconds.
    pub issued_at: i64,
    /// When its window ends, Unix milliseconds.
    pub expires_at: i64,
}

/// A pending login, as stored (without its held mail).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginRequestRow {
    /// The correlation nonce.
    pub nonce: String,
    /// The account the login is for.
    pub account: String,
    /// The sender domains the login accepts.
    pub allowed_sender_domains: Vec<String>,
    /// A substring the subject must contain, if any.
    pub subject_contains: Option<String>,
    /// When the login was opened, Unix milliseconds.
    pub issued_at: i64,
    /// When its window ends, Unix milliseconds.
    pub expires_at: i64,
    /// Whether a mail is held for it.
    pub held: bool,
}

/// Outcome of [`InboundLoginMailboxStore::hold`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoldOutcome {
    /// The mail is now held for the login.
    Held,
    /// A mail is already held for the login.
    AlreadyHeld,
    /// The login's window has passed.
    Expired,
    /// The login no longer exists: consumed, closed or pruned meanwhile.
    Gone,
}

/// Outcome of [`InboundLoginMailboxStore::take`].
pub enum TakeOutcome {
    /// The login was consumed; this is its held mail and the login it was
    /// held for.
    Taken {
        /// The consumed login.
        request: LoginRequestRow,
        /// The held mail, opened: plaintext the caller must wipe (see
        /// `open`).
        plaintext: Vec<u8>,
    },
    /// No unexpired mail is held for the account.
    Empty,
    /// Mail is held, but does not open with this key (replicas that disagree
    /// on the login mail key, or a process key after a restart). Nothing was
    /// consumed; the mail expires with its login.
    Unsealable,
}

impl std::fmt::Debug for TakeOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Taken { request, plaintext } => f
                .debug_struct("Taken")
                .field("request", request)
                .field("plaintext", &format_args!("<{} bytes>", plaintext.len()))
                .finish(),
            Self::Empty => f.write_str("Empty"),
            Self::Unsealable => f.write_str("Unsealable"),
        }
    }
}

/// Store over `inbound_login_addresses` and `inbound_login_requests`.
pub struct InboundLoginMailboxStore<'a> {
    pool: &'a AnyPool,
}

pub(crate) const REQUEST_COLUMNS: &str = "nonce, account, allowed_sender_domains, subject_contains, \
                               issued_at, expires_at, sealed_mail IS NOT NULL AS held";

pub(crate) fn request_row(row: &sqlx::any::AnyRow) -> Result<LoginRequestRow> {
    let domains: String = row.try_get("allowed_sender_domains")?;
    // SQLite reports the boolean expression as an integer, PostgreSQL as a
    // boolean.
    let held = match row.try_get::<bool, _>("held") {
        Ok(held) => held,
        Err(_) => row.try_get::<i64, _>("held")? != 0,
    };
    Ok(LoginRequestRow {
        nonce: row.try_get("nonce")?,
        account: row.try_get("account")?,
        allowed_sender_domains: serde_json::from_str(&domains)?,
        subject_contains: row.try_get("subject_contains")?,
        issued_at: row.try_get("issued_at")?,
        expires_at: row.try_get("expires_at")?,
        held,
    })
}

impl<'a> InboundLoginMailboxStore<'a> {
    /// A store over `pool`.
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// Register the login address whose token hashes to `token_sha256` for
    /// `account` and `slug`, replacing an earlier registration of the same
    /// token.
    pub async fn register_address(
        &self,
        token_sha256: &str,
        account: &str,
        slug: Option<&str>,
        created_at: i64,
    ) -> Result<()> {
        let sql = portable(
            self.pool,
            "INSERT INTO inbound_login_addresses (token_sha256, account, slug, created_at) \
             VALUES (?, ?, ?, ?) \
             ON CONFLICT (token_sha256) DO UPDATE SET \
               account = excluded.account, slug = excluded.slug, created_at = excluded.created_at",
        )
        .await?;
        sqlx::query(&sql)
            .bind(token_sha256)
            .bind(account)
            .bind(slug)
            .bind(created_at)
            .execute(self.pool)
            .await?;
        Ok(())
    }

    /// Remove the registration of `token_sha256`. Returns whether there was
    /// one.
    pub async fn unregister_address(&self, token_sha256: &str) -> Result<bool> {
        let sql = portable(
            self.pool,
            "DELETE FROM inbound_login_addresses WHERE token_sha256 = ?",
        )
        .await?;
        let deleted = sqlx::query(&sql).bind(token_sha256).execute(self.pool).await?;
        Ok(deleted.rows_affected() > 0)
    }

    /// The registration of `token_sha256`, if any.
    pub async fn find_address(&self, token_sha256: &str) -> Result<Option<LoginAddressRow>> {
        let sql = portable(
            self.pool,
            "SELECT account, slug FROM inbound_login_addresses WHERE token_sha256 = ?",
        )
        .await?;
        let row = sqlx::query(&sql).bind(token_sha256).fetch_optional(self.pool).await?;
        row.map(|row| {
            Ok(LoginAddressRow {
                account: row.try_get("account")?,
                slug: row.try_get("slug")?,
            })
        })
        .transpose()
    }

    /// Open a pending login.
    pub async fn open_request(&self, request: &NewLoginRequest<'_>) -> Result<()> {
        let sql = portable(
            self.pool,
            "INSERT INTO inbound_login_requests \
               (nonce, account, allowed_sender_domains, subject_contains, issued_at, expires_at) \
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .await?;
        sqlx::query(&sql)
            .bind(request.nonce)
            .bind(request.account)
            .bind(serde_json::to_string(request.allowed_sender_domains)?)
            .bind(request.subject_contains)
            .bind(request.issued_at)
            .bind(request.expires_at)
            .execute(self.pool)
            .await?;
        Ok(())
    }

    /// Every pending login of `account`, expired ones included (the caller
    /// reports a mail for an expired login as expired, not as unsolicited).
    pub async fn requests_for_account(&self, account: &str) -> Result<Vec<LoginRequestRow>> {
        let sql = portable(
            self.pool,
            &format!("SELECT {REQUEST_COLUMNS} FROM inbound_login_requests WHERE account = ?"),
        )
        .await?;
        let rows = sqlx::query(&sql).bind(account).fetch_all(self.pool).await?;
        rows.iter().map(request_row).collect()
    }

    /// Close a pending login, deleting its held mail. Returns whether it was
    /// open.
    pub async fn close_request(&self, nonce: &str) -> Result<bool> {
        let sql = portable(
            self.pool,
            "DELETE FROM inbound_login_requests WHERE nonce = ?",
        )
        .await?;
        let deleted = sqlx::query(&sql).bind(nonce).execute(self.pool).await?;
        Ok(deleted.rows_affected() > 0)
    }

    /// Whether a pending login exists (not consumed, closed or pruned).
    pub async fn request_exists(&self, nonce: &str) -> Result<bool> {
        let sql = portable(
            self.pool,
            "SELECT COUNT(*) FROM inbound_login_requests WHERE nonce = ?",
        )
        .await?;
        let count: i64 = sqlx::query_scalar(&sql).bind(nonce).fetch_one(self.pool).await?;
        Ok(count > 0)
    }

    /// Delete every pending login whose window ended before `now`, with its
    /// held mail. Returns how many were deleted.
    pub async fn prune_expired(&self, now: i64) -> Result<u64> {
        let sql = portable(
            self.pool,
            "DELETE FROM inbound_login_requests WHERE expires_at < ?",
        )
        .await?;
        let deleted = sqlx::query(&sql).bind(now).execute(self.pool).await?;
        Ok(deleted.rows_affected())
    }

    /// Hold `plaintext` (a serialized login mail) for the pending login
    /// `nonce` of `account`, sealed under `key`, unless a mail is already held
    /// for it or its window ended before `now`.
    pub async fn hold(
        &self,
        key: &LoginMailKey,
        nonce: &str,
        account: &str,
        plaintext: &[u8],
        now: i64,
    ) -> Result<HoldOutcome> {
        let sealed = seal(key, nonce, account, plaintext)?;
        let update = portable(
            self.pool,
            "UPDATE inbound_login_requests SET sealed_mail = ?, held_at = ? \
             WHERE nonce = ? AND account = ? AND sealed_mail IS NULL AND expires_at >= ?",
        )
        .await?;
        let held = sqlx::query(&update)
            .bind(&sealed)
            .bind(now)
            .bind(nonce)
            .bind(account)
            .bind(now)
            .execute(self.pool)
            .await?;
        if held.rows_affected() == 1 {
            return Ok(HoldOutcome::Held);
        }
        // Nothing was updated: say why, from the row as it is now.
        let select = portable(
            self.pool,
            &format!(
                "SELECT {REQUEST_COLUMNS} FROM inbound_login_requests \
                 WHERE nonce = ? AND account = ?"
            ),
        )
        .await?;
        let row = sqlx::query(&select).bind(nonce).bind(account).fetch_optional(self.pool).await?;
        Ok(match row.as_ref().map(request_row).transpose()? {
            None => HoldOutcome::Gone,
            Some(request) if request.held => HoldOutcome::AlreadyHeld,
            Some(_) => HoldOutcome::Expired,
        })
    }

    /// Take the oldest mail held for an unexpired pending login of `account`,
    /// consuming that login: the read and the delete run in one transaction
    /// and the delete is conditional, so of two racing takers exactly one
    /// receives the mail. The mail is opened before the login is consumed, so
    /// a taker with the wrong key consumes nothing.
    pub async fn take(&self, key: &LoginMailKey, account: &str, now: i64) -> Result<TakeOutcome> {
        for _ in 0..TAKE_ATTEMPTS {
            let mut tx = self.pool.begin().await?;
            if !conn_is_postgres(tx.as_mut()) {
                // Take the writer lock before the read (module documentation).
                sqlx::query("UPDATE inbound_login_requests SET held_at = held_at WHERE 1 = 0")
                    .execute(tx.as_mut())
                    .await?;
            }
            let select = portable_conn(
                tx.as_mut(),
                &format!(
                    "SELECT {REQUEST_COLUMNS}, sealed_mail FROM inbound_login_requests \
                     WHERE account = ? AND sealed_mail IS NOT NULL AND expires_at >= ? \
                     ORDER BY held_at, nonce LIMIT 1"
                ),
            );
            let Some(row) =
                sqlx::query(&select).bind(account).bind(now).fetch_optional(tx.as_mut()).await?
            else {
                return Ok(TakeOutcome::Empty);
            };
            let request = request_row(&row)?;
            let sealed: String = row.try_get("sealed_mail")?;
            let Some(plaintext) = open(key, &request.nonce, &request.account, &sealed) else {
                return Ok(TakeOutcome::Unsealable);
            };

            let consume = portable_conn(
                tx.as_mut(),
                "DELETE FROM inbound_login_requests \
                 WHERE nonce = ? AND account = ? AND sealed_mail IS NOT NULL",
            );
            let consumed = sqlx::query(&consume)
                .bind(&request.nonce)
                .bind(account)
                .execute(tx.as_mut())
                .await?
                .rows_affected();
            if consumed == 1 {
                tx.commit().await?;
                return Ok(TakeOutcome::Taken { request, plaintext });
            }
            // A concurrent taker consumed it between the read and here; look
            // again.
        }
        Ok(TakeOutcome::Empty)
    }

    /// Record that a message was dispatched to the login mailbox `account`
    /// (its mailbox id): its time, sender domain, whether it authenticated,
    /// and the dispatch outcome — nothing else (`specs/Email-Login-Link-Forwarding.md`
    /// § 5, "Arrival record"). Arrivals older than
    /// [`LOGIN_ARRIVAL_RETENTION_MS`] are deleted first.
    pub async fn record_arrival(
        &self,
        account: &str,
        arrived_at: i64,
        sender_domain: &str,
        authenticated: bool,
        outcome: &str,
    ) -> Result<()> {
        self.prune_arrivals(arrived_at).await?;
        let sql = portable(
            self.pool,
            "INSERT INTO inbound_login_arrivals \
               (id, mailbox_id, arrived_at, sender_domain, authenticated, outcome) \
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .await?;
        // Bounded: the columns' CHECK constraints refuse longer values.
        let domain: String = sender_domain.to_ascii_lowercase().chars().take(253).collect();
        let outcome: String = outcome.chars().take(64).collect();
        sqlx::query(&sql)
            .bind(uuid::Uuid::now_v7().to_string())
            .bind(account)
            .bind(arrived_at)
            .bind(if domain.is_empty() {
                "unknown".to_string()
            } else {
                domain
            })
            .bind(i64::from(authenticated))
            .bind(if outcome.is_empty() {
                "unknown".to_string()
            } else {
                outcome
            })
            .execute(self.pool)
            .await?;
        Ok(())
    }

    /// Delete the arrivals older than [`LOGIN_ARRIVAL_RETENTION_MS`] before
    /// `now`; how many were deleted.
    pub async fn prune_arrivals(&self, now: i64) -> Result<u64> {
        let sql = portable(
            self.pool,
            "DELETE FROM inbound_login_arrivals WHERE arrived_at < ?",
        )
        .await?;
        let deleted = sqlx::query(&sql)
            .bind(now.saturating_sub(LOGIN_ARRIVAL_RETENTION_MS))
            .execute(self.pool)
            .await?;
        Ok(deleted.rows_affected())
    }

    /// How many mails are held, across every account (diagnostics and tests;
    /// reads no mail).
    pub async fn held_count(&self) -> Result<u64> {
        let sql = portable(
            self.pool,
            "SELECT COUNT(*) FROM inbound_login_requests WHERE sealed_mail IS NOT NULL",
        )
        .await?;
        let count: i64 = sqlx::query_scalar(&sql).fetch_one(self.pool).await?;
        Ok(u64::try_from(count).unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sealed_mail_opens_only_for_its_binding_and_key() {
        let key = LoginMailKey::from_bytes(&[7; 32]).expect("key");
        let sealed = seal(&key, "nonce-1", "acct", b"Sign in: https://x/y").expect("seal");
        assert!(!sealed.contains("Sign in"), "the stored form is ciphertext");
        assert_eq!(
            open(&key, "nonce-1", "acct", &sealed).as_deref(),
            Some(&b"Sign in: https://x/y"[..])
        );
        assert!(
            open(&key, "nonce-2", "acct", &sealed).is_none(),
            "another login"
        );
        assert!(
            open(&key, "nonce-1", "other", &sealed).is_none(),
            "another account"
        );
        let other = LoginMailKey::generate_for_process();
        assert!(
            open(&other, "nonce-1", "acct", &sealed).is_none(),
            "another key"
        );
    }

    #[test]
    fn key_decodes_hex_and_base64_and_redacts() {
        let hex_key = "11".repeat(32);
        assert!(LoginMailKey::decode(&hex_key).is_some());
        assert!(LoginMailKey::decode(&STANDARD.encode([3u8; 32])).is_some());
        assert!(LoginMailKey::decode("short").is_none());
        assert!(LoginMailKey::decode(&STANDARD.encode([3u8; 31])).is_none());
        let debug = format!("{:?}", LoginMailKey::decode(&hex_key).unwrap());
        assert!(!debug.contains("11"), "{debug}");
    }
}
