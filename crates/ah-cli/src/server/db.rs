// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah server db migrate`: copy a hub's SQLite database (SQLCipher included)
//! into PostgreSQL, keep it in step with deltas, verify both sides, and copy
//! back for a rollback (`specs/Durable-Execution-State-and-HA.md` § 10,
//! FHA-AREQ5; plan `milestones/2026-12-01-Hub-HA-On-PostgreSQL.milestones.org`,
//! FHA-M5).
//!
//! The work is [`ah_local_db::hub_migrate`]'s; this is its command line. The
//! SQLite file is opened through the server's own keyed connect, so an
//! encrypted `daemon.sqlite` needs the daemon key the server would use: the
//! keychain entry, or the key file beside the database (a copy on a bench host
//! needs that file copied beside it, mode 0600, and deleted with the copy).
//!
//! The PostgreSQL URL must not carry a password: a command line is readable by
//! every user of the host (`/proc/<pid>/cmdline`). The driver reads
//! `PGPASSWORD`, or `PGPASSFILE`/`~/.pgpass`
//! (<https://www.postgresql.org/docs/17/libpq-pgpass.html>), as the hub does.

use std::collections::BTreeSet;
use std::path::PathBuf;

use anyhow::{Context as _, Result, bail};
use chrono::{DateTime, Utc};
use clap::{Args, Subcommand};

use ah_local_db::hub_migrate::{Direction, MigrateOptions, MigrateReport, migrate};

/// Arguments of `ah server db`.
#[derive(Args, Debug, Clone)]
pub struct DbArgs {
    #[command(subcommand)]
    pub command: DbCommands,
}

/// `ah server db` subcommands.
#[derive(Subcommand, Debug, Clone)]
pub enum DbCommands {
    /// Copy the hub's SQLite database into PostgreSQL (or back with
    /// `--reverse`), verify it, and report each table.
    Migrate(MigrateArgs),
}

/// Arguments of `ah server db migrate`.
#[derive(Args, Debug, Clone)]
pub struct MigrateArgs {
    /// The hub's SQLite database (`daemon.sqlite`), or a copy of it. Read-only
    /// for a copy into PostgreSQL; written by `--reverse`.
    #[arg(long, value_name = "PATH")]
    pub from: PathBuf,
    /// The PostgreSQL database, as a URL without a password
    /// (`postgres://user@host:5432/db?sslmode=verify-full&sslrootcert=...`);
    /// the password comes from `PGPASSWORD` or `~/.pgpass`.
    #[arg(long, value_name = "URL")]
    pub to: String,
    /// Copy only the rows written at or after this instant (RFC 3339) in the
    /// tables whose rule allows it; every other table is compared in full.
    /// Deletes always reach the target.
    #[arg(long, value_name = "RFC3339")]
    pub delta_since: Option<DateTime<Utc>>,
    /// After the copy, compare every table's row count and content hash on
    /// both sides; any difference fails the command.
    #[arg(long)]
    pub verify: bool,
    /// Copy PostgreSQL back into the SQLite database (the rollback).
    #[arg(long)]
    pub reverse: bool,
    /// Tables whose rows the operator knowingly leaves behind: SQLite tables
    /// PostgreSQL has no table for, and tables SDS30 dropped from SQLite that
    /// PostgreSQL holds rows of. Comma-separated.
    #[arg(long, value_name = "TABLE,...", value_delimiter = ',')]
    pub accept_unmigrated: Vec<String>,
    /// The most rows one write carries.
    #[arg(long, value_name = "ROWS", default_value_t = 500)]
    pub batch_rows: usize,
    /// Print the report as JSON.
    #[arg(long)]
    pub json: bool,
}

impl DbArgs {
    /// Run the subcommand.
    pub async fn run(self) -> Result<()> {
        match self.command {
            DbCommands::Migrate(args) => args.run().await,
        }
    }
}

/// Refuse a PostgreSQL URL that carries a password (see the module docs).
fn refuse_password_in_url(url: &str) -> Result<()> {
    let parsed = url::Url::parse(url).with_context(|| "--to is not a URL")?;
    if !matches!(parsed.scheme(), "postgres" | "postgresql") {
        bail!("--to must be a postgres:// or postgresql:// URL");
    }
    if parsed.password().is_some()
        || parsed.query_pairs().any(|(key, _)| key.eq_ignore_ascii_case("password"))
    {
        bail!(
            "--to carries a password, which every user of this host can read on the command line; \
             give it in PGPASSWORD or ~/.pgpass instead"
        );
    }
    Ok(())
}

impl MigrateArgs {
    /// Run the copy and print its report.
    #[allow(clippy::disallowed_methods)] // user-facing result (specs/Logging-Guidelines.md)
    pub async fn run(self) -> Result<()> {
        refuse_password_in_url(&self.to)?;
        let options = MigrateOptions {
            delta_since: self.delta_since,
            verify: self.verify,
            accept_unmigrated: self.accept_unmigrated.iter().cloned().collect::<BTreeSet<_>>(),
            batch_rows: self.batch_rows.max(1),
            ..Default::default()
        };
        let direction = if self.reverse {
            Direction::PostgresToSqlite
        } else {
            Direction::SqliteToPostgres
        };
        let report = migrate(&self.from, &self.to, direction, &options)
            .await
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        if self.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&report_json(&report, direction))?
            );
        } else {
            print!("{}", report_text(&report, direction));
        }
        Ok(())
    }
}

fn report_json(report: &MigrateReport, direction: Direction) -> serde_json::Value {
    serde_json::json!({
        "direction": match direction {
            Direction::SqliteToPostgres => "sqlite-to-postgres",
            Direction::PostgresToSqlite => "postgres-to-sqlite",
        },
        "elapsed_ms": report.elapsed.as_millis() as u64,
        "tables": report.tables.iter().map(|t| serde_json::json!({
            "table": t.table,
            "rule": t.rule,
            "written": t.written,
            "deleted": t.deleted,
            "elapsed_ms": t.elapsed.as_millis() as u64,
            "resumed": t.resumed,
            "verified_rows": t.verified_rows,
        })).collect::<Vec<_>>(),
        "target_only": report.target_only.iter().map(|(t, rows)| serde_json::json!({"table": t, "rows": rows})).collect::<Vec<_>>(),
        "left_behind": report.left_behind.iter().map(|(t, rows)| serde_json::json!({"table": t, "rows": rows})).collect::<Vec<_>>(),
        "absent_from_sqlite": report.absent_from_sqlite.iter().map(|(t, rows)| serde_json::json!({"table": t, "rows": rows})).collect::<Vec<_>>(),
    })
}

fn report_text(report: &MigrateReport, direction: Direction) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{} in {:.1} s",
        match direction {
            Direction::SqliteToPostgres => "SQLite -> PostgreSQL",
            Direction::PostgresToSqlite => "PostgreSQL -> SQLite",
        },
        report.elapsed.as_secs_f64()
    );
    let _ = writeln!(
        out,
        "{:<44} {:>10} {:>8} {:>9} {:>10}  rule",
        "table", "written", "deleted", "ms", "verified"
    );
    for table in &report.tables {
        let _ = writeln!(
            out,
            "{:<44} {:>10} {:>8} {:>9} {:>10}  {}{}",
            table.table,
            table.written,
            table.deleted,
            table.elapsed.as_millis(),
            table.verified_rows.map_or_else(|| "-".to_string(), |rows| rows.to_string()),
            table.rule,
            if table.resumed {
                " (finished by an earlier run)"
            } else {
                ""
            }
        );
    }
    for (table, rows) in &report.left_behind {
        let _ = writeln!(
            out,
            "left behind (--accept-unmigrated): {table}, {rows} rows"
        );
    }
    for (table, rows) in &report.absent_from_sqlite {
        let _ = writeln!(
            out,
            "absent from SQLite, skipped: {table}, {rows} rows on PostgreSQL"
        );
    }
    for (table, rows) in &report.target_only {
        let _ = writeln!(out, "filled by another step: {table}, {rows} rows");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_url_with_a_password_is_refused_and_one_without_is_accepted() {
        assert!(refuse_password_in_url("postgres://hub:secret@db.example:5432/hub").is_err());
        assert!(refuse_password_in_url("postgres://hub@db.example/hub?password=secret").is_err());
        assert!(refuse_password_in_url("mysql://hub@db/hub").is_err());
        refuse_password_in_url("postgres://hub@db.example:5432/hub?sslmode=verify-full").unwrap();
    }
}
