// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The throwaway PostgreSQL cluster the store's PostgreSQL tests run against.
//!
//! `DATABASE_URL` names it: the cluster `scripts/with-ephemeral-postgres.sh`
//! starts, or any local cluster whose role may create databases. Each test makes
//! a database of its own in it, so tests never share rows. The tests refuse to
//! pass when `DATABASE_URL` is unset rather than skipping, because a skipped
//! PostgreSQL test would let a backend that was never exercised count as green.

use sqlx::postgres::PgConnectOptions;
use sqlx::{ConnectOptions, Connection};
use std::str::FromStr;

/// The URL of the cluster's administrative role, from `DATABASE_URL`.
pub fn admin_url() -> String {
    std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name a real PostgreSQL (scripts/with-ephemeral-postgres.sh); refusing \
         a vacuous pass",
    )
}

/// A fresh database of its own in the cluster: its name, and the URL that
/// reaches it.
pub async fn fresh_database() -> (String, String) {
    let name = format!("nr_{}", uuid::Uuid::new_v4().simple());
    let mut admin = PgConnectOptions::from_str(&admin_url())
        .expect("parse DATABASE_URL")
        .connect()
        .await
        .expect("connect as the cluster superuser");
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(&mut admin)
        .await
        .expect("create db");
    admin.close().await.expect("close");
    let url = PgConnectOptions::from_str(&admin_url())
        .expect("parse DATABASE_URL")
        .database(&name)
        .to_url_lossy()
        .to_string();
    (name, url)
}
