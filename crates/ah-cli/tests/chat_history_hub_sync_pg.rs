// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! HSS6: `ah chat-history sync` against a single-owner PostgreSQL hub
//! (`specs/Hub-Synced-Session-Search.md` § "`ah chat-history sync`";
//! `specs/Encrypted-Chat-History-Database.md` § "A single-owner hub on
//! PostgreSQL serves them"). The verification entry `chat_sync_idempotence`
//! names both backends; the case, the setup and every stand-in with its
//! reason are in `common/chat_history_hub_sync.rs`, and the SQLite run is in
//! `chat_history_hub_sync.rs`.
//!
//! PostgreSQL is mandatory: the case makes a fresh database and role on the
//! cluster `DATABASE_URL` names (`scripts/with-ephemeral-postgres.sh`, which
//! the `just test-*` recipes run under) and fails without one rather than
//! passing vacuously.
//!
//! Linux only, as the SQLite suite: the device keeps its history key in a
//! file.

#![cfg(target_os = "linux")]

#[path = "../../ah-rest-server/tests/common/chat_history_import.rs"]
mod chat_import;
#[path = "common/failure_log.rs"]
mod failure_log;
#[path = "common/chat_history_hub_sync.rs"]
mod hub_sync;

use chat_import::{Backend, OwnedPostgres};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn chat_sync_idempotence() {
    let database = OwnedPostgres::create().await;
    hub_sync::chat_sync_idempotence(Backend::SingleOwnerPostgres(database.url.clone())).await;
    database.drop_it().await;
}
