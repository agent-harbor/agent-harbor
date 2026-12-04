// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Connects to PostgreSQL the way the hub does and reports the session.
//!
//! The hub opens its single-owner PostgreSQL database from `AH_HUB_POSTGRES_URL`
//! through `AnyConnectOptions::from_str(url)` and `AnyPoolOptions::connect_with`
//! (`crates/ah-local-db/src/connection.rs`, `Database::connect_existing_postgres`
//! and `Database::open`). The NixOS module gives it a URL with no password,
//! `sslmode=verify-full` and `sslrootcert=<CA>`, and the password in
//! `PGPASSWORD`. psql honours all of that by libpq's rules; this probe shows
//! that sqlx does too (t_hub_pg_failover, plan FHA-M6).
//!
//! Usage: `hub-db-sqlx-probe <url>`. Prints `<current_user> ssl=<bool>` and
//! exits 0 on success; prints the sqlx error and exits 1 otherwise.

use std::str::FromStr;

use sqlx::AnyConnection;
use sqlx::any::AnyConnectOptions;
use sqlx::{ConnectOptions, Connection, Row};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let Some(url) = std::env::args().nth(1) else {
        eprintln!("usage: hub-db-sqlx-probe <postgresql url>");
        std::process::exit(2);
    };
    match probe(&url).await {
        Ok(line) => println!("{line}"),
        Err(error) => {
            eprintln!("hub-db-sqlx-probe: {error}");
            std::process::exit(1);
        }
    }
}

async fn probe(url: &str) -> Result<String, sqlx::Error> {
    sqlx::any::install_default_drivers();
    // The hub's pool opens its connections from these same options; one
    // connection opened directly reports the TLS or authentication error
    // itself, where a pool would report only that its acquire timed out.
    let options = AnyConnectOptions::from_str(url)?;
    let mut conn: AnyConnection = options.connect().await?;
    let row = sqlx::query(
        "SELECT current_user::text AS who, ssl::text AS ssl \
         FROM pg_stat_ssl WHERE pid = pg_backend_pid()",
    )
    .fetch_one(&mut conn)
    .await?;
    let who: String = row.try_get("who")?;
    let ssl: String = row.try_get("ssl")?;
    conn.close().await?;
    Ok(format!("{who} ssl={ssl}"))
}
