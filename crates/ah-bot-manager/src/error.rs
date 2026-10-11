// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Crate-wide error type.

use thiserror::Error;

/// Result alias used across the crate.
pub type BotManagerResult<T> = Result<T, BotManagerError>;

/// Top-level error type for the bot manager.
#[derive(Debug, Error)]
pub enum BotManagerError {
    /// The master key file (referenced by `token_encryption_key_path`) is
    /// missing, unreadable, or has an unexpected length.
    #[error("master key file invalid: {0}")]
    MasterKey(String),

    /// AES-GCM authentication failure — ciphertext or tag was tampered with,
    /// or the wrong key was used.
    #[error("authenticated decryption failed")]
    AuthFailure,

    /// The tenant_data_keys row for the given tenant does not exist and one
    /// could not be created.
    #[error("tenant data-key error: {0}")]
    TenantDataKey(String),

    /// A SQL error bubbled up from `ah-local-db`.
    #[error(transparent)]
    Db(#[from] ah_local_db::Error),

    /// A SQL error from a direct `sqlx::query` call.
    #[error(transparent)]
    Sqlx(#[from] sqlx::Error),

    /// JSON encoding / decoding error for the per-channel `config_json` blob.
    #[error(transparent)]
    Serde(#[from] serde_json::Error),

    /// I/O while reading the master key file.
    #[error(transparent)]
    Io(#[from] std::io::Error),

    /// Catch-all for unexpected conditions.
    #[error("{0}")]
    Other(String),
}

impl BotManagerError {
    /// Construct a `BotManagerError::Other` from any `Display` message.
    pub fn other(msg: impl Into<String>) -> Self {
        Self::Other(msg.into())
    }

    /// Whether a later attempt at the same operation may succeed: the
    /// database (or the file system) could not be reached, did not answer in
    /// time or rolled the work back for a reason of its own, as opposed to an
    /// answer that will be the same next time (a decryption failure, a
    /// malformed row, a missing master key, a refused statement).
    ///
    /// The classification follows the underlying cause, never the call that
    /// failed: a database error met while loading a tenant's data key reaches
    /// callers as [`Self::Sqlx`] / [`Self::Db`] (the key manager propagates it
    /// with `?`) and is classified like any other, while
    /// [`Self::TenantDataKey`] is raised only for what the key data itself
    /// says (no key for the tenant, a key that cannot re-wrap a secret) and
    /// is never transient.
    ///
    /// Callers that retry use this to tell "the channel store is briefly
    /// unreachable" from "this channel cannot be used" -- the first must not
    /// be recorded as a final outcome.
    pub fn is_transient(&self) -> bool {
        match self {
            Self::Db(ah_local_db::Error::Database(error)) | Self::Sqlx(error) => {
                sqlx_error_is_transient(error)
            }
            Self::Db(ah_local_db::Error::Io(_)) | Self::Io(_) => true,
            Self::Db(_)
            | Self::MasterKey(_)
            | Self::AuthFailure
            | Self::TenantDataKey(_)
            | Self::Serde(_)
            | Self::Other(_) => false,
        }
    }
}

/// Whether a `sqlx` error is about reaching the database rather than about
/// the statement or the data it returned. Transport, pool and protocol
/// failures may pass; so may the database errors [`database_error_is_transient`]
/// lists. Everything else -- configuration, decoding, a missing row or
/// column, a refused statement, and any variant `sqlx` adds later -- repeats
/// on every attempt.
fn sqlx_error_is_transient(error: &sqlx::Error) -> bool {
    match error {
        sqlx::Error::Io(_)
        | sqlx::Error::Tls(_)
        | sqlx::Error::Protocol(_)
        | sqlx::Error::PoolTimedOut
        | sqlx::Error::PoolClosed
        | sqlx::Error::WorkerCrashed => true,
        sqlx::Error::Database(error) => database_error_is_transient(error.as_ref()),
        _ => false,
    }
}

/// Whether an error the database itself reported may pass, by its code.
///
/// - PostgreSQL reports a five-character SQLSTATE
///   (<https://www.postgresql.org/docs/current/errcodes-appendix.html>). The
///   transient classes are 08 (connection exception), 40 (transaction
///   rollback: serialization failure, deadlock), 53 (insufficient
///   resources), 57 (operator intervention: a shutdown, a server not yet
///   accepting connections, a statement timeout) and 58 (system error).
///   Every other class -- 42 (a permission denied by row security, a
///   missing relation), 23 (a constraint), 22 (bad data) -- repeats.
/// - SQLite reports its numeric (extended) result code, at most four digits
///   (<https://www.sqlite.org/rescode.html>). `SQLITE_BUSY` (5),
///   `SQLITE_LOCKED` (6) and `SQLITE_IOERR` (10) may pass; the primary code
///   is the low byte of an extended one.
fn database_error_is_transient(error: &dyn sqlx::error::DatabaseError) -> bool {
    let Some(code) = error.code() else {
        return false;
    };
    // A SQLSTATE is always five characters, and may be all digits ("08006");
    // SQLite's codes have at most four digits.
    if code.len() == 5 {
        return matches!(&code[..2], "08" | "40" | "53" | "57" | "58");
    }
    code.parse::<i64>()
        .is_ok_and(|sqlite_code| matches!(sqlite_code & 0xff, 5 | 6 | 10))
}

#[cfg(test)]
mod transient_tests {
    use super::*;
    use std::borrow::Cow;

    /// A database error carrying a chosen code. Justified stand-in: sqlx
    /// offers no constructor for a driver's error, and a real server cannot
    /// be made to answer with each SQLSTATE class on demand; what is under
    /// test is only how the code is read. Real errors from a real database
    /// are classified in `real_database_errors_are_classified_by_cause`.
    #[derive(Debug)]
    struct CodedError(&'static str);

    impl std::fmt::Display for CodedError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "database error {}", self.0)
        }
    }

    impl std::error::Error for CodedError {}

    impl sqlx::error::DatabaseError for CodedError {
        fn message(&self) -> &str {
            self.0
        }

        fn code(&self) -> Option<Cow<'_, str>> {
            Some(Cow::Borrowed(self.0))
        }

        fn as_error(&self) -> &(dyn std::error::Error + Send + Sync + 'static) {
            self
        }

        fn as_error_mut(&mut self) -> &mut (dyn std::error::Error + Send + Sync + 'static) {
            self
        }

        fn into_error(self: Box<Self>) -> Box<dyn std::error::Error + Send + Sync + 'static> {
            self
        }

        fn kind(&self) -> sqlx::error::ErrorKind {
            sqlx::error::ErrorKind::Other
        }
    }

    fn coded(code: &'static str) -> BotManagerError {
        BotManagerError::Sqlx(sqlx::Error::Database(Box::new(CodedError(code))))
    }

    /// Channel store errors are classified by cause. Fails if delivery
    /// cannot tell a database blip from a channel that cannot be used: a
    /// blip recorded as final tells the user nothing for good, and a refusal
    /// retried as a blip is retried forever.
    #[test]
    fn unreachable_databases_are_transient_and_bad_data_is_not() {
        for transient in [
            BotManagerError::Sqlx(sqlx::Error::PoolTimedOut),
            BotManagerError::Db(ah_local_db::Error::Database(sqlx::Error::PoolClosed)),
            BotManagerError::Io(std::io::Error::other("reset")),
            BotManagerError::Sqlx(sqlx::Error::Protocol("unexpected EOF".to_string())),
            // PostgreSQL: connection failure, serialization failure, deadlock,
            // too many connections, admin shutdown, statement timeout.
            coded("08006"),
            coded("40001"),
            coded("40P01"),
            coded("53300"),
            coded("57P01"),
            coded("57014"),
            // SQLite: SQLITE_BUSY, SQLITE_BUSY_SNAPSHOT (517), SQLITE_LOCKED.
            coded("5"),
            coded("517"),
            coded("6"),
        ] {
            assert!(transient.is_transient(), "{transient:?}");
        }
        for permanent in [
            BotManagerError::AuthFailure,
            BotManagerError::TenantDataKey("no DEK exists for tenant".to_string()),
            BotManagerError::Sqlx(sqlx::Error::RowNotFound),
            BotManagerError::Sqlx(sqlx::Error::ColumnNotFound("nonce".to_string())),
            BotManagerError::other("bad row"),
            // PostgreSQL: permission denied (row security), undefined table,
            // unique violation, invalid text representation.
            coded("42501"),
            coded("42P01"),
            coded("23505"),
            coded("22P02"),
            // SQLite: SQLITE_CONSTRAINT_UNIQUE (2067), SQLITE_CORRUPT (11).
            coded("2067"),
            coded("11"),
        ] {
            assert!(!permanent.is_transient(), "{permanent:?}");
        }
    }

    /// Errors from a real database: a closed pool -- here met while the
    /// tenant data-key manager loads the tenant's key -- is transient,
    /// because the key manager propagates the database error rather than
    /// rewording it as a key error; a constraint the database refuses is not.
    #[tokio::test]
    async fn real_database_errors_are_classified_by_cause() {
        let db =
            std::sync::Arc::new(ah_local_db::Database::open_in_memory().await.expect("open db"));
        let refused = sqlx::query("INSERT INTO tenant_data_keys (org_id) VALUES (NULL)")
            .execute(db.pool())
            .await
            .map_err(BotManagerError::from)
            .expect_err("a NULL key is refused");
        assert!(!refused.is_transient(), "{refused:?}");

        let manager = crate::TenantDataKeyManager::new(
            db.clone(),
            std::sync::Arc::new(crate::TokenCipher::generate()),
        );
        db.pool().close().await;
        let unreachable = manager
            .get_or_create_dek(&ah_local_db::TenantContext::default())
            .await
            .expect_err("a closed pool cannot load the data key");
        assert!(
            matches!(
                unreachable,
                BotManagerError::Db(_) | BotManagerError::Sqlx(_)
            ),
            "a database failure keeps its cause: {unreachable:?}"
        );
        assert!(unreachable.is_transient(), "{unreachable:?}");
    }
}
