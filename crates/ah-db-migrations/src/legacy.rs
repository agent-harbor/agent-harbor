// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Recreating legacy databases: the SQLite file nuke and the PostgreSQL
//! drop-and-recreate, each loud but automatic.

use crate::config::{LegacyEvidence, MigrationConfig, SchemaGeneration};
use crate::error::{Error, Result};
use crate::runner::postgres_schema_generation;
use sqlx::postgres::PgConnectOptions;
use sqlx::{ConnectOptions, Connection, Executor, PgConnection};
use std::fmt;
use std::path::Path;

// ---------------------------------------------------------------------------
// SQLite
// ---------------------------------------------------------------------------

/// Sibling files SQLite may keep next to a database file: the write-ahead log
/// and shared-memory index of WAL mode, and the rollback journal of the legacy
/// DELETE journal mode. A legacy database is removed together with all of them
/// so no stale WAL frames can be replayed into the recreated file.
/// See <https://www.sqlite.org/tempfiles.html>.
pub const SQLITE_SIBLING_SUFFIXES: [&str; 3] = ["-wal", "-shm", "-journal"];

/// Delete a legacy SQLite database file and its [`SQLITE_SIBLING_SUFFIXES`].
///
/// Call it with no connection open on the file and with whatever lock
/// serializes concurrent openers held — and never delete that lock file
/// here: a consumer's lock sibling (`ah-local-db` uses `<db>.migrate.lock`) is
/// not database state, and unlinking it while held would let a later opener
/// create a fresh lock file and race the recreation. Logs every path it
/// removed at `warn`, because a user-visible database vanishing must never be
/// silent even though it is expected and intended. Missing files are not an
/// error (a DELETE-journal database has no `-wal`).
pub fn delete_legacy_sqlite_database(db_path: &Path, evidence: &LegacyEvidence) -> Result<()> {
    let file_name = db_path.file_name().and_then(|name| name.to_str()).ok_or_else(|| {
        Error::Config(format!(
            "SQLite database path {} has no file name",
            db_path.display()
        ))
    })?;
    let mut candidates = vec![db_path.to_path_buf()];
    candidates.extend(
        SQLITE_SIBLING_SUFFIXES
            .iter()
            .map(|suffix| db_path.with_file_name(format!("{file_name}{suffix}"))),
    );
    tracing::warn!(
        database = %db_path.display(),
        reason = %evidence,
        "deleting legacy SQLite database: it was migrated by a retired migration runner and is \
         recreated from the first migration (docs/Database-Migrations.md)"
    );
    let mut deleted = Vec::new();
    for candidate in candidates {
        match std::fs::remove_file(&candidate) {
            Ok(()) => deleted.push(candidate.display().to_string()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(Error::io(
                    format!(
                        "failed to delete legacy SQLite database file {}",
                        candidate.display()
                    ),
                    error,
                ));
            }
        }
    }
    tracing::warn!(deleted = ?deleted, "legacy SQLite database files deleted");
    Ok(())
}

// ---------------------------------------------------------------------------
// PostgreSQL
// ---------------------------------------------------------------------------

/// Identity of a PostgreSQL database as needed to recreate it faithfully.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostgresDatabaseIdentity {
    pub name: String,
    pub owner: String,
    pub encoding: String,
    pub lc_collate: String,
    pub lc_ctype: String,
}

impl PostgresDatabaseIdentity {
    fn quoted_name(&self) -> String {
        quote_ident(&self.name)
    }

    /// The exact statements that drop and recreate this database. They are
    /// what the runner executes, and what the operator is told to run when the
    /// runner's role may not.
    pub fn recreate_statements(&self) -> [String; 3] {
        [
            format!(
                "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = {} \
                 AND pid <> pg_backend_pid();",
                quote_literal(&self.name)
            ),
            format!("DROP DATABASE {} WITH (FORCE);", self.quoted_name()),
            format!(
                "CREATE DATABASE {} WITH OWNER {} TEMPLATE template0 ENCODING {} LC_COLLATE {} \
                 LC_CTYPE {};",
                self.quoted_name(),
                quote_ident(&self.owner),
                quote_literal(&self.encoding),
                quote_literal(&self.lc_collate),
                quote_literal(&self.lc_ctype),
            ),
        ]
    }
}

fn quote_ident(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('"', "\"\""))
}

fn quote_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// The error an operator sees when the runner's role may not recreate the
/// database: names the database, why it is legacy, and the exact SQL to run.
fn postgres_recreate_privilege_error(
    identity: &PostgresDatabaseIdentity,
    evidence: &LegacyEvidence,
    error: impl fmt::Display,
) -> Error {
    Error::Privilege(format!(
        "PostgreSQL database {} is a legacy database ({evidence}) and must be dropped and \
         recreated from the first migration, but this role could not do it: {error}. Run the \
         following as a superuser (or the database owner with pg_signal_backend) while \
         connected to the maintenance database, then start again:\n{}",
        quote_ident(&identity.name),
        identity.recreate_statements().join("\n")
    ))
}

async fn postgres_database_identity(
    connection: &mut PgConnection,
) -> Result<PostgresDatabaseIdentity> {
    let (name, owner, encoding, lc_collate, lc_ctype): (String, String, String, String, String) =
        sqlx::query_as(
            "SELECT datname::text, pg_get_userbyid(datdba)::text, \
                    pg_encoding_to_char(encoding)::text, datcollate::text, datctype::text \
             FROM pg_database WHERE datname = current_database()",
        )
        .fetch_one(&mut *connection)
        .await
        .map_err(|error| {
            Error::database("failed to read the PostgreSQL database identity", error)
        })?;
    Ok(PostgresDatabaseIdentity {
        name,
        owner,
        encoding,
        lc_collate,
        lc_ctype,
    })
}

async fn close(connection: PgConnection, context: &str) -> Result<()> {
    connection.close().await.map_err(|error| Error::database(context, error))
}

/// Detect a legacy PostgreSQL database behind `options` and, if it is one, drop
/// and recreate it so the consumer's first migration can be applied to it.
///
/// Returns the evidence when a database was recreated and `None` when the
/// database was left untouched (fresh or current). A database that already has
/// the consumer's tracking table is never dropped.
///
/// Recreation connects to the maintenance database (`postgres`, or `template1`
/// when the target itself is `postgres`, matching `createdb`), terminates the
/// other sessions of the target, and issues `DROP DATABASE .. WITH (FORCE)` /
/// `CREATE DATABASE` preserving owner, encoding and locale. Every failure on
/// that path is reported as [`Error::Privilege`] with the exact statements an
/// operator can run instead.
///
/// Callers must not hold any connection to the target database while this
/// runs (an open connection would make `DROP DATABASE` fail), which is why
/// consumers call it before building their pools.
pub async fn recreate_legacy_postgres_database(
    options: &PgConnectOptions,
    config: &MigrationConfig<'_>,
) -> Result<Option<LegacyEvidence>> {
    config.validate()?;
    let mut target = options
        .connect()
        .await
        .map_err(|error| Error::database("failed to connect to PostgreSQL", error))?;
    let generation = postgres_schema_generation(&mut target, config).await?;
    let SchemaGeneration::Legacy(evidence) = generation else {
        close(target, "failed to close PostgreSQL connection").await?;
        return Ok(None);
    };
    let identity = postgres_database_identity(&mut target).await?;
    close(target, "failed to close PostgreSQL connection").await?;

    tracing::warn!(
        database = %identity.name,
        owner = %identity.owner,
        reason = %evidence,
        "dropping and recreating legacy PostgreSQL database: it was migrated by a retired \
         migration runner and is recreated from the first migration \
         (docs/Database-Migrations.md)"
    );

    let maintenance_database = if identity.name == "postgres" {
        "template1"
    } else {
        "postgres"
    };
    let maintenance_options = options.clone().database(maintenance_database);
    let mut maintenance = maintenance_options.connect().await.map_err(|error| {
        postgres_recreate_privilege_error(
            &identity,
            &evidence,
            format!("cannot connect to the maintenance database `{maintenance_database}`: {error}"),
        )
    })?;
    let statements = identity.recreate_statements();
    let result = async {
        for statement in &statements {
            maintenance.execute(sqlx::raw_sql(statement.as_str())).await.map_err(|error| {
                postgres_recreate_privilege_error(
                    &identity,
                    &evidence,
                    format!("`{statement}` failed: {error}"),
                )
            })?;
        }
        Ok::<(), Error>(())
    }
    .await;
    let closed = close(maintenance, "failed to close maintenance connection").await;
    result?;
    closed?;

    tracing::warn!(
        database = %identity.name,
        "legacy PostgreSQL database dropped and recreated empty; applying the first migration"
    );
    Ok(Some(evidence))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recreate_statements_quote_every_identifier_and_literal() {
        let identity = PostgresDatabaseIdentity {
            name: "ah\"db".into(),
            owner: "own'er".into(),
            encoding: "UTF8".into(),
            lc_collate: "C".into(),
            lc_ctype: "en_US.UTF-8".into(),
        };
        let [terminate, drop, create] = identity.recreate_statements();
        assert_eq!(
            terminate,
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = 'ah\"db' AND \
             pid <> pg_backend_pid();"
        );
        assert_eq!(drop, "DROP DATABASE \"ah\"\"db\" WITH (FORCE);");
        assert_eq!(
            create,
            "CREATE DATABASE \"ah\"\"db\" WITH OWNER \"own'er\" TEMPLATE template0 ENCODING \
             'UTF8' LC_COLLATE 'C' LC_CTYPE 'en_US.UTF-8';"
        );
    }

    #[test]
    fn privilege_error_carries_the_three_statements() {
        let identity = PostgresDatabaseIdentity {
            name: "billing".into(),
            owner: "billing".into(),
            encoding: "UTF8".into(),
            lc_collate: "C".into(),
            lc_ctype: "C".into(),
        };
        let evidence = LegacyEvidence::LegacyTrackingTable("_sqlx_migrations".into());
        let error = postgres_recreate_privilege_error(&identity, &evidence, "permission denied");
        assert!(matches!(error, Error::Privilege(_)));
        let text = error.to_string();
        for statement in identity.recreate_statements() {
            assert!(text.contains(&statement), "{text}");
        }
        assert!(text.contains("permission denied"), "{text}");
        assert!(text.contains("_sqlx_migrations"), "{text}");
    }
}
