// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! HSS6's ingestion route, `POST /api/v1/chat-history/import`, on a SQLite
//! hub (`specs/Hub-Synced-Session-Search.md` § "The ingestion route",
//! "Tests"; HSS-AREQ10). The cases, and every stand-in with its reason, are
//! in `common/chat_history_import.rs`; the same cases run on a single-owner
//! PostgreSQL hub in `chat_history_import_route_pg.rs`.

#[path = "common/chat_history_import.rs"]
mod chat_import;

use chat_import::Backend;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn chat_import_route_imports_a_bundle_once_and_a_dry_run_writes_nothing() {
    chat_import::imports_a_bundle_once(Backend::Sqlite).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn chat_import_route_refuses_another_vaults_bundle() {
    chat_import::refuses_another_vaults_bundle(Backend::Sqlite).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn chat_import_route_refuses_a_session_capability_token() {
    chat_import::refuses_a_session_capability_token(Backend::Sqlite).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn chat_import_route_is_scoped_to_the_tenant_and_member() {
    chat_import::is_scoped_to_the_tenant_and_member(Backend::Sqlite).await;
    chat_import::multi_tenant_answers_501_before_reading_the_body().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn chat_import_route_refuses_an_oversized_body() {
    chat_import::refuses_an_oversized_body(Backend::Sqlite).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn chat_import_route_limits_requests_per_credential() {
    chat_import::limits_requests_per_credential(Backend::Sqlite).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn chat_import_route_refuses_another_media_type() {
    chat_import::refuses_another_media_type(Backend::Sqlite).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn chat_import_route_accepts_a_bundle_over_two_mib() {
    chat_import::accepts_a_bundle_over_two_mib(Backend::Sqlite).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn chat_import_route_answers_503_while_the_index_opens() {
    chat_import::answers_503_while_the_index_opens().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn chat_import_route_answers_503_without_the_history_key() {
    chat_import::answers_503_without_the_history_key().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn chat_import_route_keeps_500_for_a_store_failure() {
    chat_import::keeps_500_for_a_store_failure(Backend::Sqlite).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn chat_import_route_refuses_a_rest_credential_without_rest_auth() {
    chat_import::refuses_a_rest_credential_without_rest_auth().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn chat_import_route_records_the_uploader() {
    chat_import::records_the_uploader(Backend::Sqlite).await;
}
