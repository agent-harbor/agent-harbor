// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **session connector record**: the trust class, the third-party grant
//! marker and the frozen connector binding list a session's launcher
//! registers with the REST server that runs the session's approved calls
//! (platform `specs/Third-Party-Web-Integration.md` § "Department SaaS
//! connector hosts through the out-of-uid broker", rules 5 and 9, decisions 21
//! and 22; `specs/Department-SaaS-Connectors.md` § "The out-of-uid broker for
//! connector hosts (M8)", items 3 and 6; migration
//! `20261205001000_session_connector_records`).
//!
//! This store owns the one guarantee the database can give: **the record is
//! immutable**. [`SessionConnectorRecordStore::insert`] writes a session's
//! record once; a second insert for the same session in the same organization,
//! whatever it carries, changes nothing and answers
//! [`RecordInsert::AlreadyRegistered`]. The store has no update and no delete.
//! The primary key, `(org_id, session_id)` since migration
//! `20261206000100_session_registration_tokens`, decides a race between two
//! concurrent inserts, so exactly one of them is written. Another
//! organization's record for the same session id is its own row: it neither
//! replaces nor blocks the owning organization's.
//!
//! [`SessionRegistrationTokenStore`] keeps each session's single-use
//! **registration token** (rule 5, decision 21), as its hash only, and is the
//! one way the REST server writes a record: [`SessionRegistrationTokenStore::register`]
//! deletes the presented token and writes the record, in the token's
//! organization and only for the token's session, in one transaction.
//!
//! The store keeps the binding list as the JSON the REST server gives it and
//! does not interpret it: what a binding spec is belongs to
//! `ah_credentials::connector_binding`, which this crate does not depend on.
//!
//! Every read is scoped to one organization's rows (`org_id = ?`). Approved
//! calls are a single-operator feature, so no hosted serving path reads or
//! writes the table (`Hosted-Tenant-Isolation.md`, class U): the store runs on
//! the pool, outside any tenant transaction, like the connector proposal
//! store.

use sqlx::{AnyPool, Row};

use crate::Result;
use crate::db_time::db_now_conn;
use crate::dialect::portable_conn;

/// One session's record as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionConnectorRecordRow {
    /// The session it belongs to.
    pub session_id: String,
    /// The organization the session runs in.
    pub org_id: String,
    /// The session's trust class id (`trusted-local` or
    /// `third-party-no-store`, `ah_config_types::session_trust`); the
    /// database refuses any other value.
    pub trust_class: String,
    /// Whether the launch carried the third-party grant marker.
    pub third_party_grant: bool,
    /// The frozen binding list, as JSON.
    pub bindings: String,
}

/// What [`SessionConnectorRecordStore::insert`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordInsert {
    /// The record was written.
    Inserted,
    /// The session already has a record; nothing was changed.
    AlreadyRegistered,
}

/// Writes each session's record once and reads it back.
#[derive(Clone)]
pub struct SessionConnectorRecordStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> SessionConnectorRecordStore<'a> {
    /// A store over `pool`.
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// A store over `database`'s pool.
    pub fn for_database(database: &'a crate::Database) -> Self {
        Self::new(database.pool())
    }

    /// Record `row` for its session in its organization, unless the session
    /// already has a record there.
    ///
    /// The insert is `ON CONFLICT (org_id, session_id) DO NOTHING`, so a
    /// second registration (with any content) never replaces the first and is
    /// reported as [`RecordInsert::AlreadyRegistered`].
    pub async fn insert(&self, row: &SessionConnectorRecordRow) -> Result<RecordInsert> {
        let mut tx = self.pool.begin().await?;
        let inserted = insert_record(tx.as_mut(), row).await?;
        tx.commit().await?;
        Ok(inserted)
    }

    /// The record of `session_id` in `org_id`, or `None` when the session has
    /// none there.
    pub async fn load(
        &self,
        org_id: &str,
        session_id: &str,
    ) -> Result<Option<SessionConnectorRecordRow>> {
        let mut tx = self.pool.begin().await?;
        let sql = portable_conn(
            tx.as_mut(),
            "SELECT session_id, org_id, trust_class, third_party_grant, bindings \
             FROM session_connector_records WHERE org_id = ? AND session_id = ?",
        );
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(session_id)
            .fetch_optional(tx.as_mut())
            .await?;
        let record = match row {
            None => None,
            Some(row) => {
                let grant: i64 = row.try_get("third_party_grant")?;
                Some(SessionConnectorRecordRow {
                    session_id: row.try_get("session_id")?,
                    org_id: row.try_get("org_id")?,
                    trust_class: row.try_get("trust_class")?,
                    third_party_grant: grant != 0,
                    bindings: row.try_get("bindings")?,
                })
            }
        };
        tx.commit().await?;
        Ok(record)
    }
}

/// Insert `row` on `conn`, inside the caller's transaction.
async fn insert_record(
    conn: &mut sqlx::AnyConnection,
    row: &SessionConnectorRecordRow,
) -> Result<RecordInsert> {
    let now = db_now_conn(&mut *conn).await?;
    let sql = portable_conn(
        &mut *conn,
        "INSERT INTO session_connector_records \
            (session_id, org_id, trust_class, third_party_grant, bindings, registered_at) \
         VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT (org_id, session_id) DO NOTHING",
    );
    let affected = sqlx::query(&sql)
        .bind(&row.session_id)
        .bind(&row.org_id)
        .bind(&row.trust_class)
        .bind(i64::from(row.third_party_grant))
        .bind(&row.bindings)
        .bind(&now)
        .execute(&mut *conn)
        .await?
        .rows_affected();
    Ok(if affected == 1 {
        RecordInsert::Inserted
    } else {
        RecordInsert::AlreadyRegistered
    })
}

/// What a session's record holds besides the session and its organization,
/// which a registration takes from its token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionConnectorRecordContent {
    /// The session's trust class id ([`SessionConnectorRecordRow::trust_class`]).
    pub trust_class: String,
    /// Whether the launch carried the third-party grant marker.
    pub third_party_grant: bool,
    /// The frozen binding list, as JSON.
    pub bindings: String,
}

/// What [`SessionRegistrationTokenStore::register`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenRegistration {
    /// The token was spent and the record written in the token's organization.
    Registered {
        /// The organization the token was minted for.
        org_id: String,
    },
    /// The token was spent; the session already had a record, which is
    /// unchanged.
    AlreadyRegistered {
        /// The organization the token was minted for.
        org_id: String,
    },
    /// The token was minted for another session: it is spent and nothing is
    /// written.
    NotThisSession,
    /// No token with that hash is outstanding (never minted, or spent).
    UnknownToken,
}

/// The sessions' registration tokens, kept only as their hashes.
#[derive(Clone)]
pub struct SessionRegistrationTokenStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> SessionRegistrationTokenStore<'a> {
    /// A store over `pool`.
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// A store over `database`'s pool.
    pub fn for_database(database: &'a crate::Database) -> Self {
        Self::new(database.pool())
    }

    /// Keep `token_hash` as the one registration token of `session_id` in
    /// `org_id`, replacing any token of the session not yet spent. The token
    /// itself is never stored: the caller hashes it.
    pub async fn issue(&self, org_id: &str, session_id: &str, token_hash: &str) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        let now = db_now_conn(tx.as_mut()).await?;
        let delete = portable_conn(
            tx.as_mut(),
            "DELETE FROM session_registration_tokens WHERE org_id = ? AND session_id = ?",
        );
        sqlx::query(&delete).bind(org_id).bind(session_id).execute(tx.as_mut()).await?;
        let insert = portable_conn(
            tx.as_mut(),
            "INSERT INTO session_registration_tokens \
                (org_id, session_id, token_hash, issued_at) VALUES (?, ?, ?, ?)",
        );
        sqlx::query(&insert)
            .bind(org_id)
            .bind(session_id)
            .bind(token_hash)
            .bind(&now)
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Spend the token whose hash is `token_hash` on a registration of
    /// `session_id`, and write `content` as that session's record in the
    /// organization the token was minted for.
    ///
    /// One transaction: the token's row is deleted first (`DELETE …
    /// RETURNING`, so of two concurrent presentations only one finds it), then
    /// the record is inserted. Any presentation of an outstanding token spends
    /// it, whether it registers or not: a token minted for another session
    /// ([`TokenRegistration::NotThisSession`]) and one whose session already
    /// has a record ([`TokenRegistration::AlreadyRegistered`]) are gone
    /// afterwards too. Nothing else writes a record for a token.
    pub async fn register(
        &self,
        token_hash: &str,
        session_id: &str,
        content: &SessionConnectorRecordContent,
    ) -> Result<TokenRegistration> {
        let mut tx = self.pool.begin().await?;
        let spend = portable_conn(
            tx.as_mut(),
            "DELETE FROM session_registration_tokens WHERE token_hash = ? \
             RETURNING org_id, session_id",
        );
        let spent = sqlx::query(&spend).bind(token_hash).fetch_optional(tx.as_mut()).await?;
        let Some(spent) = spent else {
            tx.commit().await?;
            return Ok(TokenRegistration::UnknownToken);
        };
        let org_id: String = spent.try_get("org_id")?;
        let minted_for: String = spent.try_get("session_id")?;
        if minted_for != session_id {
            tx.commit().await?;
            return Ok(TokenRegistration::NotThisSession);
        }
        let row = SessionConnectorRecordRow {
            session_id: session_id.to_string(),
            org_id: org_id.clone(),
            trust_class: content.trust_class.clone(),
            third_party_grant: content.third_party_grant,
            bindings: content.bindings.clone(),
        };
        let inserted = insert_record(tx.as_mut(), &row).await?;
        tx.commit().await?;
        Ok(match inserted {
            RecordInsert::Inserted => TokenRegistration::Registered { org_id },
            RecordInsert::AlreadyRegistered => TokenRegistration::AlreadyRegistered { org_id },
        })
    }
}
