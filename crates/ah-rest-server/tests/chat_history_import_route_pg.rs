// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! HSS6's ingestion route, `POST /api/v1/chat-history/import`, on a
//! single-owner PostgreSQL hub (`specs/Hub-Synced-Session-Search.md` § "The
//! ingestion route", "Tests"; `specs/Encrypted-Chat-History-Database.md`
//! § "A single-owner hub on PostgreSQL serves them"). The cases, and every
//! stand-in with its reason, are in `common/chat_history_import.rs`; the
//! same cases run on a SQLite hub in `chat_history_import_route.rs`.
//!
//! PostgreSQL is mandatory: each case makes a fresh database and role on the
//! cluster `DATABASE_URL` names (`scripts/with-ephemeral-postgres.sh`) and
//! fails without one rather than passing vacuously.

#[path = "common/chat_history_import.rs"]
mod chat_import;

use chat_import::{Backend, OwnedPostgres};

/// Run `case` against a hub over a fresh single-owner database, and drop the
/// database afterwards.
async fn on_postgres<F, Fut>(case: F)
where
    F: FnOnce(Backend) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let database = OwnedPostgres::create().await;
    case(Backend::SingleOwnerPostgres(database.url.clone())).await;
    database.drop_it().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn chat_import_route_imports_a_bundle_once_and_a_dry_run_writes_nothing() {
    on_postgres(chat_import::imports_a_bundle_once).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn chat_import_route_refuses_another_vaults_bundle() {
    on_postgres(chat_import::refuses_another_vaults_bundle).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn chat_import_route_refuses_a_session_capability_token() {
    on_postgres(chat_import::refuses_a_session_capability_token).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn chat_import_route_is_scoped_to_the_tenant_and_member() {
    on_postgres(chat_import::is_scoped_to_the_tenant_and_member).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn chat_import_route_refuses_an_oversized_body() {
    on_postgres(chat_import::refuses_an_oversized_body).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn chat_import_route_limits_requests_per_credential() {
    on_postgres(chat_import::limits_requests_per_credential).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn chat_import_route_refuses_another_media_type() {
    on_postgres(chat_import::refuses_another_media_type).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn chat_import_route_accepts_a_bundle_over_two_mib() {
    on_postgres(chat_import::accepts_a_bundle_over_two_mib).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn chat_import_route_keeps_500_for_a_store_failure() {
    on_postgres(chat_import::keeps_500_for_a_store_failure).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn chat_import_route_records_the_uploader() {
    on_postgres(chat_import::records_the_uploader).await;
}
