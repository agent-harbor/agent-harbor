// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! HSS6: `ah chat-history sync` against a single-user hub over SQLite
//! (`specs/Hub-Synced-Session-Search.md` § "`ah chat-history sync`";
//! `milestones/2026-11-23-Hub-Synced-Session-Search.milestones.org`, HSS6,
//! verification entries `chat_sync_idempotence` and
//! `chat_sync_batches_resume_after_a_failed_batch`). The cases, the setup and
//! every stand-in with its reason are in `common/chat_history_hub_sync.rs`;
//! `chat_sync_idempotence` runs on a single-owner PostgreSQL hub too, in
//! `chat_history_hub_sync_pg.rs`.
//!
//! Linux only: the device keeps its history key in a file, which only Linux
//! allows; elsewhere it would need the OS keystore, which a test must not
//! touch.

#![cfg(target_os = "linux")]

#[path = "../../ah-rest-server/tests/common/chat_history_import.rs"]
mod chat_import;
#[path = "common/failure_log.rs"]
mod failure_log;
#[path = "common/chat_history_hub_sync.rs"]
mod hub_sync;

use chat_import::{Backend, TestVault};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn chat_sync_idempotence() {
    hub_sync::chat_sync_idempotence(Backend::Sqlite).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn chat_sync_batches_resume_after_a_failed_batch() {
    hub_sync::batches_resume_after_a_failed_batch(Backend::Sqlite).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn chat_sync_dry_run_writes_no_acknowledgement() {
    hub_sync::dry_run_writes_no_acknowledgement(Backend::Sqlite).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn chat_sync_without_a_hub_fails_no_hub() {
    hub_sync::no_hub(&TestVault::create()).await;
}
