// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah server import-census`: how many imported sessions a server holds per
//! origin (`specs/Fleet-Session-Archive.md` §3 "The server's census of
//! imports", FSA8).
//!
//! FSA8 reconciles each host's own census of its native sessions with what
//! the fleet server holds. The server side is a count of `imported_sessions`
//! rows grouped by `org_id`, `origin_node`, `origin_host` and `agent`, with
//! the sum of `native_len`. The hub's `daemon.sqlite` is encrypted at rest,
//! so `sqlite3` cannot count it; this command opens the file as
//! `backup-database` does — declared a daemon's database, its key loaded
//! read-only from the host's key storage, on a read-only connection — and
//! changes nothing. It has no REST route (operator decision, 2026-12-01).

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use clap::Args;
use serde::Serialize;

use super::backup_database::connect_daemon_database_read_only;

/// The schema name of the `--json` output.
pub const IMPORT_CENSUS_SCHEMA: &str = "ah.server-import-census.v1";

/// Arguments of `ah server import-census`.
#[derive(Args, Debug, Clone)]
pub struct ImportCensusArgs {
    /// The `daemon.sqlite` to count. Required: a census never guesses which
    /// database it reads.
    #[arg(long, value_name = "PATH")]
    pub db_path: PathBuf,
    /// Print the census as JSON (`ah.server-import-census.v1`) instead of a
    /// table.
    #[arg(long)]
    pub json: bool,
}

/// The imported sessions of one origin and agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ImportCensusRow {
    /// The tenant the sessions belong to.
    pub org_id: String,
    /// The executor id of the importing machine.
    pub origin_node: String,
    /// The importing machine's host name; empty when the import named none.
    pub origin_host: String,
    /// The agent the sessions were recorded by.
    pub agent: String,
    /// How many sessions.
    pub sessions: i64,
    /// The sum of their covered native bytes (`native_len`).
    pub native_bytes: i64,
}

/// The sums over every row.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct ImportCensusTotal {
    /// How many imported sessions in all.
    pub sessions: i64,
    /// Their covered native bytes in all.
    pub native_bytes: i64,
}

/// A server's census of its imported sessions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ImportCensus {
    /// Always [`IMPORT_CENSUS_SCHEMA`].
    pub schema: &'static str,
    /// One row per `org_id`, `origin_node`, `origin_host` and `agent`, in
    /// that order.
    pub rows: Vec<ImportCensusRow>,
    /// The sums over `rows`.
    pub total: ImportCensusTotal,
}

impl ImportCensusArgs {
    /// Print the census.
    #[allow(clippy::disallowed_methods)] // user-facing result (specs/Logging-Guidelines.md)
    pub async fn run(self) -> Result<()> {
        let census = import_census(&self.db_path).await?;
        if self.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&census).context("serialising the census")?
            );
        } else {
            print!("{}", render_table(&census));
        }
        Ok(())
    }
}

/// Count the imported sessions in the daemon database at `database`.
///
/// A database without an `imported_sessions` table (no import ever reached
/// it, or its schema predates imports) has an empty census.
///
/// # Errors
///
/// When the file is missing, it is encrypted and no daemon key can be loaded
/// for it, or a query fails.
pub async fn import_census(database: &Path) -> Result<ImportCensus> {
    use sqlx::{Connection as _, Row as _};
    let database = std::path::absolute(database).unwrap_or_else(|_| database.to_path_buf());
    if !database.is_file() {
        bail!("no database at {}", database.display());
    }
    let mut connection = connect_daemon_database_read_only(&database).await?;
    let counted = async {
        let has_table: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'imported_sessions'",
        )
        .fetch_one(&mut connection)
        .await?;
        if has_table == 0 {
            return Ok(Vec::new());
        }
        sqlx::query(
            "SELECT org_id, origin_node, COALESCE(origin_host, '') AS origin_host, agent, \
             COUNT(*) AS sessions, COALESCE(SUM(native_len), 0) AS native_bytes \
             FROM imported_sessions \
             GROUP BY 1, 2, 3, 4 ORDER BY 1, 2, 3, 4",
        )
        .fetch_all(&mut connection)
        .await?
        .iter()
        .map(|row| {
            Ok(ImportCensusRow {
                org_id: row.try_get("org_id")?,
                origin_node: row.try_get("origin_node")?,
                origin_host: row.try_get("origin_host")?,
                agent: row.try_get("agent")?,
                sessions: row.try_get("sessions")?,
                native_bytes: row.try_get("native_bytes")?,
            })
        })
        .collect::<sqlx::Result<Vec<_>>>()
    }
    .await;
    // The census is read; a failure to close a read-only connection loses
    // nothing, so it does not fail the command.
    let _ = connection.close().await;
    let rows =
        counted.with_context(|| format!("counting the imports in {}", database.display()))?;
    let total = rows.iter().fold(ImportCensusTotal::default(), |total, row| {
        ImportCensusTotal {
            sessions: total.sessions + row.sessions,
            native_bytes: total.native_bytes + row.native_bytes,
        }
    });
    Ok(ImportCensus {
        schema: IMPORT_CENSUS_SCHEMA,
        rows,
        total,
    })
}

/// The census as a tab-separated table with a header and a total line, for
/// an operator to read or `cut`.
#[must_use]
pub fn render_table(census: &ImportCensus) -> String {
    let mut out = String::from("org_id\torigin_node\torigin_host\tagent\tsessions\tnative_bytes\n");
    for row in &census.rows {
        out.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\n",
            row.org_id, row.origin_node, row.origin_host, row.agent, row.sessions, row.native_bytes
        ));
    }
    out.push_str(&format!(
        "total\t\t\t\t{}\t{}\n",
        census.total.sessions, census.total.native_bytes
    ));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_has_a_header_every_row_and_the_total() {
        let census = ImportCensus {
            schema: IMPORT_CENSUS_SCHEMA,
            rows: vec![ImportCensusRow {
                org_id: "org-a".into(),
                origin_node: "node-1".into(),
                origin_host: String::new(),
                agent: "claude".into(),
                sessions: 2,
                native_bytes: 150,
            }],
            total: ImportCensusTotal {
                sessions: 2,
                native_bytes: 150,
            },
        };
        assert_eq!(
            render_table(&census),
            "org_id\torigin_node\torigin_host\tagent\tsessions\tnative_bytes\n\
             org-a\tnode-1\t\tclaude\t2\t150\n\
             total\t\t\t\t2\t150\n"
        );
    }
}
