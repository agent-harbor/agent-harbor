// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The source-token store: the bearer tokens a process outside every Agent
//! Harbor session publishes with (`specs/Notification-Routing.md` § Publish
//! from outside the substrate, "Who may publish").
//!
//! A token is issued by the operator in **one organization**, named, and
//! scoped to the kinds it may publish and the recipient references it may
//! address. Its secret is returned once, by [`NotificationStore::create_source_token`];
//! only its SHA-256 is stored, so a stolen database names the tokens but
//! cannot publish with them.
//!
//! Tokens live in the routing store, beside `notification_routes`: the
//! SQLite file by default, the hub's PostgreSQL in the single-owner
//! PostgreSQL mode. Every query carries the `org_id` predicate, so a token
//! authenticates only in the organization it was issued in.

use super::{NotificationStore, RouteBackend, StoreError};
use crate::model::NotificationKind;
use chrono::{DateTime, Utc};
use rand_core::{OsRng, RngCore as _};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use sqlx::Row;
use uuid::Uuid;

/// The prefix of every source token's secret, so a leaked one is
/// recognisable (by a secret scanner, or in a log) for what it is.
pub const SOURCE_TOKEN_PREFIX: &str = "ahsrc_";

/// The longest token name accepted.
const MAX_NAME_CHARS: usize = 64;
/// The longest recipient reference a token may name.
const MAX_REFERENCE_CHARS: usize = 256;

/// One issued source token, without its secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceToken {
    pub id: Uuid,
    pub org_id: String,
    /// Unique in the organization; recorded as the publisher of every
    /// notification the token publishes (`NotificationSource::ExternalService`).
    pub name: String,
    /// The kinds the token may publish.
    pub kinds: Vec<NotificationKind>,
    /// The recipient references the token may address, as sent in a
    /// session recipient's `reference` (`responsibility:main-manager`).
    pub recipients: Vec<String>,
    pub created_at: DateTime<Utc>,
}

impl SourceToken {
    /// Whether the token names `kind`.
    #[must_use]
    pub fn allows_kind(&self, kind: NotificationKind) -> bool {
        self.kinds.contains(&kind)
    }

    /// Whether the token names the recipient reference `reference`, exactly
    /// as it was issued.
    #[must_use]
    pub fn allows_recipient(&self, reference: &str) -> bool {
        self.recipients.iter().any(|allowed| allowed == reference)
    }
}

/// What the operator asks to issue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewSourceToken {
    pub name: String,
    pub kinds: Vec<NotificationKind>,
    pub recipients: Vec<String>,
}

impl NewSourceToken {
    /// Refuse a token that could never be used or whose name could not be
    /// shown safely: an empty or overlong name, a name outside
    /// `[A-Za-z0-9._-]`, no kind, no recipient, or a recipient that is empty,
    /// overlong or holds a control character.
    pub fn validate(&self) -> Result<(), String> {
        if self.name.is_empty() || self.name.chars().count() > MAX_NAME_CHARS {
            return Err(format!(
                "a source token's name has 1 to {MAX_NAME_CHARS} characters"
            ));
        }
        if !self
            .name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        {
            return Err(format!(
                "a source token's name holds only letters, digits, `.`, `_` and `-`: {:?}",
                self.name
            ));
        }
        if self.kinds.is_empty() {
            return Err("a source token names at least one kind (--kind)".to_string());
        }
        if self.recipients.is_empty() {
            return Err("a source token names at least one recipient (--recipient)".to_string());
        }
        // Only a kind the agent channel admits from outside the substrate
        // (Agent-Notification-Channel.md § 4: one with a bounded lifetime,
        // `AlertsDigest` today), and only for the holder of a responsibility
        // (ANC-AREQ3): a token for another kind, or for a session id or a
        // handle, could write into an agent's context what no admission
        // class covers, or outlive the duty it was issued for.
        if let Some(kind) = self.kinds.iter().find(|kind| kind.default_expiry().is_none()) {
            return Err(format!(
                "a source token may publish only kinds the agent channel admits from outside \
                 the substrate (`AlertsDigest`), not `{}`",
                super::notification_kind_as_str(*kind)
            ));
        }
        for reference in &self.recipients {
            if !reference.starts_with("responsibility:") {
                return Err(format!(
                    "a source token addresses `responsibility:<label>` references only, not \
                     {reference:?}"
                ));
            }
            if reference.is_empty()
                || reference.chars().count() > MAX_REFERENCE_CHARS
                || reference.chars().any(char::is_control)
            {
                return Err(format!(
                    "a recipient reference has 1 to {MAX_REFERENCE_CHARS} printable characters: \
                     {reference:?}"
                ));
            }
        }
        Ok(())
    }
}

/// A token just issued, and its secret: the only time the secret exists
/// outside the publisher.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceTokenCreation {
    #[serde(flatten)]
    pub token: SourceToken,
    /// `ahsrc_<43 base64url characters>`: 256 random bits.
    pub secret: String,
}

/// Lowercase hex SHA-256 of `secret`, the only form of it the store keeps.
/// The secret is 256 random bits, so a fast hash is enough: there is nothing
/// to brute-force.
pub(crate) fn hash_secret(secret: &str) -> String {
    hex::encode(Sha256::digest(secret.as_bytes()))
}

fn new_secret() -> String {
    use base64::Engine as _;
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    format!(
        "{SOURCE_TOKEN_PREFIX}{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
    )
}

const SELECT_COLUMNS: &str = "id, org_id, name, kinds, recipients, created_at";

/// Decode one `notification_source_tokens` row; a macro for the same reason
/// as `store::push`'s: the SQLite and PostgreSQL rows share no convenient
/// trait.
macro_rules! decode_token {
    ($row:expr) => {{
        let row = $row;
        let id: String = row.try_get("id")?;
        let kinds: String = row.try_get("kinds")?;
        let recipients: String = row.try_get("recipients")?;
        let created_at: String = row.try_get("created_at")?;
        Ok::<SourceToken, StoreError>(SourceToken {
            id: Uuid::parse_str(&id).map_err(|_| StoreError::UnknownEnum {
                column: "notification_source_tokens.id",
                value: id.clone(),
            })?,
            org_id: row.try_get("org_id")?,
            name: row.try_get("name")?,
            kinds: serde_json::from_str(&kinds)
                .map_err(|e| StoreError::Blob(format!("source token kinds: {e}")))?,
            recipients: serde_json::from_str(&recipients)
                .map_err(|e| StoreError::Blob(format!("source token recipients: {e}")))?,
            created_at: DateTime::parse_from_rfc3339(&created_at)
                .map(|t| t.with_timezone(&Utc))
                .map_err(|_| StoreError::UnknownEnum {
                    column: "notification_source_tokens.created_at",
                    value: created_at.clone(),
                })?,
        })
    }};
}

fn is_unique_violation(error: &sqlx::Error) -> bool {
    matches!(error, sqlx::Error::Database(db) if db.is_unique_violation())
}

impl NotificationStore {
    /// Issue a source token in `org_id`. The returned secret is not stored
    /// and cannot be shown again. A name already issued in the organization
    /// is [`StoreError::SourceTokenNameTaken`].
    pub async fn create_source_token(
        &self,
        org_id: &str,
        new: &NewSourceToken,
    ) -> Result<SourceTokenCreation, StoreError> {
        let token = SourceToken {
            id: Uuid::now_v7(),
            org_id: org_id.to_string(),
            name: new.name.clone(),
            kinds: new.kinds.clone(),
            recipients: new.recipients.clone(),
            created_at: Utc::now(),
        };
        let secret = new_secret();
        let kinds = serde_json::to_string(&token.kinds)
            .map_err(|e| StoreError::Blob(format!("source token kinds: {e}")))?;
        let recipients = serde_json::to_string(&token.recipients)
            .map_err(|e| StoreError::Blob(format!("source token recipients: {e}")))?;
        // One INSERT: the write is the statement's (and the implicit
        // transaction's) first, so SQLite takes the writer lock through the
        // busy handler.
        let inserted = match &self.routes {
            RouteBackend::Sqlite => sqlx::query(
                "INSERT INTO notification_source_tokens \
                 (id, org_id, name, token_hash, kinds, recipients, created_at) \
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(token.id.to_string())
            .bind(org_id)
            .bind(&token.name)
            .bind(hash_secret(&secret))
            .bind(&kinds)
            .bind(&recipients)
            .bind(token.created_at.to_rfc3339())
            .execute(&self.pool)
            .await
            .map(|_| ()),
            RouteBackend::Postgres(pg) => sqlx::query(
                "INSERT INTO notification_source_tokens \
                 (id, org_id, name, token_hash, kinds, recipients, created_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7)",
            )
            .bind(token.id.to_string())
            .bind(org_id)
            .bind(&token.name)
            .bind(hash_secret(&secret))
            .bind(&kinds)
            .bind(&recipients)
            .bind(token.created_at.to_rfc3339())
            .execute(pg)
            .await
            .map(|_| ()),
        };
        match inserted {
            Ok(()) => Ok(SourceTokenCreation { token, secret }),
            Err(error) if is_unique_violation(&error) => {
                Err(StoreError::SourceTokenNameTaken(new.name.clone()))
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Every source token of `org_id`, by name.
    pub async fn list_source_tokens(&self, org_id: &str) -> Result<Vec<SourceToken>, StoreError> {
        match &self.routes {
            RouteBackend::Sqlite => {
                let sql = format!(
                    "SELECT {SELECT_COLUMNS} FROM notification_source_tokens \
                     WHERE org_id = ? ORDER BY name"
                );
                let rows = sqlx::query(&sql).bind(org_id).fetch_all(&self.pool).await?;
                rows.iter().map(|row| decode_token!(row)).collect()
            }
            RouteBackend::Postgres(pg) => {
                let sql = format!(
                    "SELECT {SELECT_COLUMNS} FROM notification_source_tokens \
                     WHERE org_id = $1 ORDER BY name"
                );
                let rows = sqlx::query(&sql).bind(org_id).fetch_all(pg).await?;
                rows.iter().map(|row| decode_token!(row)).collect()
            }
        }
    }

    /// Revoke the token `name` of `org_id`: it no longer authenticates.
    /// Whether there was one. Notifications it published keep its name as
    /// their source.
    pub async fn revoke_source_token(&self, org_id: &str, name: &str) -> Result<bool, StoreError> {
        let affected = match &self.routes {
            RouteBackend::Sqlite => {
                sqlx::query("DELETE FROM notification_source_tokens WHERE org_id = ? AND name = ?")
                    .bind(org_id)
                    .bind(name)
                    .execute(&self.pool)
                    .await?
                    .rows_affected()
            }
            RouteBackend::Postgres(pg) => sqlx::query(
                "DELETE FROM notification_source_tokens WHERE org_id = $1 AND name = $2",
            )
            .bind(org_id)
            .bind(name)
            .execute(pg)
            .await?
            .rows_affected(),
        };
        Ok(affected > 0)
    }

    /// The token of `org_id` whose secret is `secret`, if any. A secret
    /// issued in another organization authenticates nothing here.
    pub async fn authenticate_source_token(
        &self,
        org_id: &str,
        secret: &str,
    ) -> Result<Option<SourceToken>, StoreError> {
        if !secret.starts_with(SOURCE_TOKEN_PREFIX) {
            return Ok(None);
        }
        let hash = hash_secret(secret);
        match &self.routes {
            RouteBackend::Sqlite => {
                let sql = format!(
                    "SELECT {SELECT_COLUMNS} FROM notification_source_tokens \
                     WHERE org_id = ? AND token_hash = ?"
                );
                let row =
                    sqlx::query(&sql).bind(org_id).bind(&hash).fetch_optional(&self.pool).await?;
                row.as_ref().map(|row| decode_token!(row)).transpose()
            }
            RouteBackend::Postgres(pg) => {
                let sql = format!(
                    "SELECT {SELECT_COLUMNS} FROM notification_source_tokens \
                     WHERE org_id = $1 AND token_hash = $2"
                );
                let row = sqlx::query(&sql).bind(org_id).bind(&hash).fetch_optional(pg).await?;
                row.as_ref().map(|row| decode_token!(row)).transpose()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn digest_token() -> NewSourceToken {
        NewSourceToken {
            name: "alert-digest".to_string(),
            kinds: vec![NotificationKind::AlertsDigest],
            recipients: vec!["responsibility:main-manager".to_string()],
        }
    }

    #[test]
    fn a_secret_is_prefixed_random_and_hashed_not_kept() {
        let first = new_secret();
        let second = new_secret();
        assert!(first.starts_with(SOURCE_TOKEN_PREFIX), "{first}");
        assert_ne!(first, second);
        assert_eq!(hash_secret(&first).len(), 64);
        assert_ne!(hash_secret(&first), first);
    }

    #[test]
    fn validation_refuses_unusable_tokens() {
        assert!(digest_token().validate().is_ok());
        for broken in [
            NewSourceToken {
                name: String::new(),
                ..digest_token()
            },
            NewSourceToken {
                name: "has space".to_string(),
                ..digest_token()
            },
            NewSourceToken {
                kinds: Vec::new(),
                ..digest_token()
            },
            NewSourceToken {
                recipients: Vec::new(),
                ..digest_token()
            },
            NewSourceToken {
                recipients: vec!["responsibility:bad\nref".to_string()],
                ..digest_token()
            },
            // Only kinds the agent channel admits from outside, and only to
            // a responsibility's holder.
            NewSourceToken {
                kinds: vec![NotificationKind::AlertsDigest, NotificationKind::General],
                ..digest_token()
            },
            NewSourceToken {
                recipients: vec!["m4:main-manager".to_string()],
                ..digest_token()
            },
        ] {
            assert!(broken.validate().is_err(), "{broken:?}");
        }
    }

    #[tokio::test]
    async fn a_token_authenticates_only_in_its_organization_until_revoked() {
        let dir = tempfile::tempdir().expect("tempdir");
        let url = format!("sqlite:{}", dir.path().join("t.sqlite").display());
        let store = NotificationStore::open_at_url(&url).await.expect("open store");
        let created = store.create_source_token("org-a", &digest_token()).await.expect("create");
        assert!(matches!(
            store.create_source_token("org-a", &digest_token()).await,
            Err(StoreError::SourceTokenNameTaken(_))
        ));
        let found = store
            .authenticate_source_token("org-a", &created.secret)
            .await
            .expect("authenticate")
            .expect("the token authenticates in its organization");
        assert_eq!(found, created.token);
        assert!(
            store
                .authenticate_source_token("org-b", &created.secret)
                .await
                .expect("authenticate")
                .is_none(),
            "a token authenticates nothing in another organization"
        );
        assert_eq!(
            store.list_source_tokens("org-a").await.expect("list").len(),
            1
        );
        assert!(store.list_source_tokens("org-b").await.expect("list").is_empty());
        assert!(store.revoke_source_token("org-a", "alert-digest").await.expect("revoke"));
        assert!(
            store
                .authenticate_source_token("org-a", &created.secret)
                .await
                .expect("authenticate")
                .is_none(),
            "a revoked token authenticates nothing"
        );
        assert!(!store.revoke_source_token("org-a", "alert-digest").await.expect("revoke"));
    }
}
