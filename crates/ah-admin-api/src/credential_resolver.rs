// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Narrow hosted authority for resolving an API key before its org is known.
//!
//! A request-role PostgreSQL connection cannot inspect `api_keys` before an
//! organization context exists: forced RLS correctly makes that circular lookup
//! return no rows. Hosted deployments solve only that lookup with a distinct,
//! non-owner maintenance/JIT identity. This type deliberately exposes neither
//! its pool nor a generic maintenance transaction. Its only database operation
//! is a read-only, transaction-local maintenance SELECT returning candidates
//! which the portal then authenticates with Argon2.

use crate::tenants::AdminApiError;
use ah_platform_api::{
    hosted_boot::open_pool_as_role,
    schema::PgNames,
    security::{
        assert_connected_principal_safe_in, assert_hosted_db_safe_in, set_maintenance_context,
    },
};
use sqlx::{AnyPool, Row};
use std::fmt;

/// A credential-free name for why the resolver pool could not be opened.
///
/// The driver error itself is never surfaced: its text can echo connection
/// parameters. The cause is still worth naming, because the remedies differ
/// and because a caller (or test) must be able to tell an authorization
/// refusal, which retrying cannot repair, from a connection that merely timed
/// out under load. `42501` is PostgreSQL's `insufficient_privilege`, the
/// SQLSTATE of a refused `SET ROLE`; see
/// <https://www.postgresql.org/docs/current/errcodes-appendix.html>.
fn resolver_pool_failure_cause(
    error: &ah_platform_api::hosted_boot::HostedServingBootError,
) -> &'static str {
    use ah_platform_api::hosted_boot::HostedServingBootError;
    match error {
        HostedServingBootError::Database(sqlx::Error::Database(database))
            if database.code().as_deref() == Some("42501") =>
        {
            "the role switch was refused"
        }
        HostedServingBootError::Database(sqlx::Error::PoolTimedOut) => {
            "timed out waiting for a connection"
        }
        HostedServingBootError::Config(_) => "the role or schema name is not a safe identifier",
        _ => "the database connection failed",
    }
}

/// One stored API-key candidate sharing the presented key's display prefix.
///
/// This remains crate-private because an unverified candidate carries no
/// authentication authority. Only `portal::auth` may turn it into an actor,
/// and only after verifying the complete presented secret with Argon2.
pub(crate) struct ApiKeyCredentialCandidate {
    pub(crate) org_id: String,
    pub(crate) key_id: String,
    pub(crate) key_hash: String,
}

/// Database-local identity used to bind the maintenance resolver to its request pool.
///
/// PostgreSQL role and schema names are cluster-global configuration, not proof
/// that two URLs selected the same database. The database name and catalog OID
/// are observed through each restricted pool so a correctly prepared but wrong
/// database cannot become the pre-org credential source.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct HostedDatabaseIdentity {
    database_name: String,
    database_oid: i64,
}

/// Validated SELECT-only authority for hosted pre-org API-key lookup.
///
/// Construction connects through the platform's prepared-serving role setup,
/// proves the active identity is exactly [`PgNames::maintenance`], rejects a
/// privileged or cross-plane login, and authenticates the complete forced-RLS
/// catalog. The connection URL is never retained separately, logged, or exposed.
#[derive(Clone)]
pub struct HostedApiKeyCredentialResolver {
    pool: AnyPool,
    names: PgNames,
    session_user: String,
    current_user: String,
    database_identity: HostedDatabaseIdentity,
}

impl fmt::Debug for HostedApiKeyCredentialResolver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostedApiKeyCredentialResolver")
            .field("authority", &"pre-org-api-key-select-only")
            .field("active_role", &self.current_user)
            .field("session_user", &self.session_user)
            .field("pool", &"[REDACTED]")
            .finish()
    }
}

impl HostedApiKeyCredentialResolver {
    /// Connect and validate a dedicated hosted maintenance/JIT login.
    ///
    /// No migration or repair routine is reachable here. A failure after the
    /// pool opens closes it before returning, so rejected credentials/catalogs
    /// cannot leave a privileged-looking backend retained by the process.
    pub async fn connect(
        maintenance_database_url: &str,
        names: PgNames,
    ) -> Result<Self, AdminApiError> {
        let _qualified_api_keys = qualified_api_keys(&names.schema)?;
        // The role switch is deliberately delegated to the reviewed platform
        // prepared-serving boundary. Product code never accepts an owner URL or
        // authors SET ROLE itself; the assertions below validate both the safe
        // JIT login (session_user) and exact maintenance role (current_user).
        let pool = open_pool_as_role(
            maintenance_database_url,
            4,
            &names.maintenance,
            &names.schema,
        )
        .await
        .map_err(|error| {
            AdminApiError::Configuration(format!(
                "could not open the dedicated API-key credential resolver pool: {}; database credentials are redacted",
                resolver_pool_failure_cause(&error)
            ))
        })?;

        let validation = async {
            let principal = assert_connected_principal_safe_in(&pool, &names, &names.maintenance)
                .await
                .map_err(|error| {
                    AdminApiError::Configuration(format!(
                        "could not validate the API-key credential resolver principal: {error}"
                    ))
                })?;
            if !principal.is_safe() {
                return Err(AdminApiError::Configuration(principal.describe()));
            }

            // The reviewed role switch is safe only across two distinct
            // identities: a narrowly privileged LOGIN authenticates the DSN,
            // then every checked-out connection becomes the exact NOLOGIN
            // maintenance role.  The generic principal assertion proves both
            // identities are non-privileged, but intentionally does not impose
            // LOGIN topology because request pools connect directly.  Pin the
            // resolver's stricter topology here so a drifted directly-loginable
            // maintenance role cannot become product authority.
            let login_posture = sqlx::query(
                "SELECT session_identity.rolcanlogin AS session_can_login, \
                        active_identity.rolcanlogin AS current_can_login \
                 FROM pg_catalog.pg_roles session_identity, \
                      pg_catalog.pg_roles active_identity \
                 WHERE session_identity.rolname = $1 AND active_identity.rolname = $2",
            )
            .bind(&principal.session_user)
            .bind(&principal.current_user)
            .fetch_optional(&pool)
            .await?
            .ok_or_else(|| {
                AdminApiError::Configuration(
                    "could not validate the API-key credential resolver LOGIN topology"
                        .to_string(),
                )
            })?;
            let session_can_login: bool = login_posture.try_get("session_can_login")?;
            let current_can_login: bool = login_posture.try_get("current_can_login")?;
            if principal.session_user == principal.current_user
                || !session_can_login
                || current_can_login
            {
                return Err(AdminApiError::Configuration(
                    "API-key credential resolver requires a distinct safe JIT LOGIN as session_user and the exact NOLOGIN maintenance role as current_user"
                        .to_string(),
                ));
            }

            let catalog = assert_hosted_db_safe_in(&pool, &names).await.map_err(|error| {
                AdminApiError::Configuration(format!(
                    "could not validate the API-key credential resolver security catalog: {error}"
                ))
            })?;
            if !catalog.is_safe() {
                return Err(AdminApiError::Configuration(catalog.describe()));
            }

            let database_identity = hosted_database_identity(&pool).await?;

            Ok((
                principal.session_user,
                principal.current_user,
                database_identity,
            ))
        }
        .await;

        match validation {
            Ok((session_user, current_user, database_identity)) => Ok(Self {
                pool,
                names,
                session_user,
                current_user,
                database_identity,
            }),
            Err(error) => {
                pool.close().await;
                Err(error)
            }
        }
    }

    pub(crate) fn names(&self) -> &PgNames {
        &self.names
    }

    pub(crate) fn session_user(&self) -> &str {
        &self.session_user
    }

    pub(crate) fn database_identity(&self) -> &HostedDatabaseIdentity {
        &self.database_identity
    }

    #[cfg(test)]
    pub(crate) fn current_role(&self) -> &str {
        &self.current_user
    }

    #[cfg(test)]
    pub(crate) fn is_closed(&self) -> bool {
        self.pool.is_closed()
    }

    /// Fetch prefix-matching candidates in one read-only maintenance transaction.
    ///
    /// The maintenance flag and transaction are both gone before Argon2 runs.
    /// Consequently no credential verification, org lifecycle check, write, or
    /// downstream handler can accidentally inherit cross-org maintenance state.
    pub(crate) async fn candidates_for_prefix(
        &self,
        prefix: &str,
    ) -> Result<Vec<ApiKeyCredentialCandidate>, AdminApiError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("SET TRANSACTION READ ONLY").execute(tx.as_mut()).await?;
        set_maintenance_context(&mut tx).await?;

        let sql = format!(
            "SELECT id::text AS id, org_id::text AS org_id, key_hash \
             FROM {} \
             WHERE key_prefix = $1",
            qualified_api_keys(&self.names.schema)?,
        );
        let rows = sqlx::query(&sql).bind(prefix).fetch_all(tx.as_mut()).await?;
        tx.commit().await?;

        rows.into_iter()
            .map(|row| {
                Ok(ApiKeyCredentialCandidate {
                    org_id: row.try_get("org_id")?,
                    key_id: row.try_get("id")?,
                    key_hash: row.try_get("key_hash")?,
                })
            })
            .collect::<Result<Vec<_>, sqlx::Error>>()
            .map_err(AdminApiError::from)
    }

    /// Close every connection owned by this resolver.
    pub async fn close(&self) {
        self.pool.close().await;
    }
}

pub(crate) async fn hosted_database_identity(
    pool: &AnyPool,
) -> Result<HostedDatabaseIdentity, AdminApiError> {
    let row = sqlx::query(
        "SELECT current_database()::text AS database_name, oid::bigint AS database_oid \
         FROM pg_catalog.pg_database \
         WHERE datname = current_database()",
    )
    .fetch_one(pool)
    .await?;
    Ok(HostedDatabaseIdentity {
        database_name: row.try_get("database_name")?,
        database_oid: row.try_get("database_oid")?,
    })
}

fn qualified_api_keys(schema: &str) -> Result<String, AdminApiError> {
    let valid = !schema.is_empty()
        && schema.len() <= 63
        && schema
            .chars()
            .next()
            .is_some_and(|character| character.is_ascii_alphabetic() || character == '_')
        && schema
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '_');
    if !valid {
        return Err(AdminApiError::Configuration(
            "API-key credential resolver data schema is not a safe SQL identifier".to_string(),
        ));
    }
    Ok(format!("\"{schema}\".\"api_keys\""))
}
