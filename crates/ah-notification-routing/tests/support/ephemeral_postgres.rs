// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A database of its own, per test, in the throwaway PostgreSQL cluster
//! `scripts/with-ephemeral-postgres.sh` starts and names in `DATABASE_URL`.
//!
//! The tests refuse to pass when it is unset rather than skipping: a
//! PostgreSQL test that passes without a PostgreSQL proves nothing.

// Each test binary that includes this module uses a different part of it.
#![allow(dead_code)]

use sqlx::postgres::PgConnectOptions;
use sqlx::{ConnectOptions, Connection};
use std::str::FromStr;

fn admin_url() -> String {
    std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name a real PostgreSQL (scripts/with-ephemeral-postgres.sh); refusing \
         a vacuous pass",
    )
}

/// A fresh, empty database in the cluster, and the URL that reaches it.
pub async fn fresh_database(prefix: &str) -> String {
    let name = format!("{prefix}_{}", uuid::Uuid::new_v4().simple());
    let mut admin = PgConnectOptions::from_str(&admin_url())
        .expect("parse DATABASE_URL")
        .connect()
        .await
        .expect("connect as the cluster superuser");
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(&mut admin)
        .await
        .expect("create the test database");
    admin.close().await.expect("close");
    PgConnectOptions::from_str(&admin_url())
        .expect("parse DATABASE_URL")
        .database(&name)
        .to_url_lossy()
        .to_string()
}

/// One connection to `url`, outside every store, for reading the tables
/// directly.
pub async fn connect(url: &str) -> sqlx::PgConnection {
    PgConnectOptions::from_str(url)
        .expect("parse url")
        .connect()
        .await
        .expect("connect")
}
