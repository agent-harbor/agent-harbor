// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per Logging Guidelines: test code may use print macros for debugging output.
#![allow(clippy::disallowed_methods)]

//! CFG3 verification tests for the database configuration source
//! (Configuration-System Reform §CFG3; Configuration.md §"Database
//! Configuration Source").
//!
//! - `test_config_fragments_roundtrip_sqlite_and_postgres` — a named fragment
//!   writes and reads back with its document and pins on both backends. The
//!   SQLite half always runs; the Postgres half runs only when `DATABASE_URL`
//!   points at a reachable Postgres (the established `*_pg`/`test_postgres`
//!   gating), and is a genuine FAILURE — not a skip — once a URL is configured.
//! - `test_layer_document_is_disjoint_union_of_fragments` — a layer's effective
//!   document is the union of its named fragments, with each fragment's pins
//!   preserved.

use ah_local_db::{
    ConfigFragmentsStore, Database, FragmentScope, NewConfigFragment,
    connection::{PoolConfig, PostgresConfig, SslMode},
};
use std::env;

const ORG: &str = "11111111-1111-1111-1111-111111111111";

/// PostgreSQL URL from the environment, or None when not configured — the only
/// legitimate skip. Mirrors `tests/test_postgres.rs`.
fn get_postgres_url() -> Option<String> {
    let url = env::var("DATABASE_URL").ok()?;
    if url.starts_with("postgres://") || url.starts_with("postgresql://") {
        Some(url)
    } else {
        None
    }
}

/// Exercise the full CRUD + document/pin roundtrip against a fresh store.
async fn exercise_roundtrip(store: &ConfigFragmentsStore<'_>) {
    // Unique fragment name per invocation so reruns against a reused Postgres
    // container do not collide on the identity primary key.
    let frag_name = format!("org-{}", uniq());

    // Absent → None.
    assert!(
        store
            .get_fragment(ORG, FragmentScope::Org, "", &frag_name)
            .await
            .unwrap()
            .is_none()
    );

    // Upsert a document with pins.
    let document = serde_json::json!({
        "org": { "name": "Acme", "region": "us-east" }
    });
    let enforced = vec!["org.name".to_string(), "org.region".to_string()];
    store
        .upsert_fragment(
            ORG,
            &NewConfigFragment {
                scope: FragmentScope::Org,
                scope_key: String::new(),
                fragment_name: frag_name.clone(),
                document: document.clone(),
                enforced: enforced.clone(),
                updated_by: Some("admin".to_string()),
            },
        )
        .await
        .expect("upsert fragment");

    // Reads back with its document and pins intact.
    let got = store
        .get_fragment(ORG, FragmentScope::Org, "", &frag_name)
        .await
        .unwrap()
        .expect("fragment present after upsert");
    assert_eq!(got.document, document, "document roundtrips");
    assert_eq!(got.enforced, enforced, "pins roundtrip");
    assert_eq!(got.version, 1);
    assert_eq!(got.updated_by.as_deref(), Some("admin"));
    assert!(!got.updated_at.is_empty(), "updated_at recorded");

    // Cleanup so a reused Postgres container stays tidy.
    assert!(store.delete_fragment(ORG, FragmentScope::Org, "", &frag_name).await.unwrap());
}

#[tokio::test]
async fn test_config_fragments_roundtrip_sqlite_and_postgres() {
    // --- SQLite half (always runs) ---
    let db = Database::open_in_memory().await.expect("open in-memory sqlite");
    let store = ConfigFragmentsStore::new(db.pool());
    exercise_roundtrip(&store).await;
    db.close().await;

    // --- Postgres half (gated on DATABASE_URL; fail-not-skip once configured) ---
    let Some(url) = get_postgres_url() else {
        eprintln!(
            "Skipping Postgres half: DATABASE_URL not set (SQLite half passed). \
             Set DATABASE_URL to a reachable Postgres to run it."
        );
        return;
    };
    let config = PostgresConfig {
        pool: PoolConfig {
            min_connections: 1,
            max_connections: 5,
            connect_timeout: 10,
            ..Default::default()
        },
        ssl_mode: SslMode::Prefer,
        require_ssl: false,
        ..Default::default()
    };
    let pg = Database::open_postgres(&url, &config).await.unwrap_or_else(|e| {
        panic!(
            "DATABASE_URL is set ({url}) but opening/migrating Postgres failed: {e}. \
             A configured Postgres URL that cannot be opened/migrated is a test \
             FAILURE, not a skip (the config_fragments migration must apply)."
        )
    });
    let pg_store = ConfigFragmentsStore::new(pg.pool());
    exercise_roundtrip(&pg_store).await;
    pg.close().await;
}

#[tokio::test]
async fn test_layer_document_is_disjoint_union_of_fragments() {
    let db = Database::open_in_memory().await.expect("open in-memory sqlite");
    let store = ConfigFragmentsStore::new(db.pool());

    // Two namespace-disjoint fragments in the same org/team layer, each owning a
    // distinct top-level subtree and carrying its own pins.
    store
        .upsert_fragment(
            ORG,
            &NewConfigFragment {
                scope: FragmentScope::Org,
                scope_key: String::new(),
                fragment_name: "org".to_string(),
                document: serde_json::json!({ "org": { "name": "Acme" } }),
                enforced: vec!["org.name".to_string()],
                updated_by: None,
            },
        )
        .await
        .unwrap();
    store
        .upsert_fragment(
            ORG,
            &NewConfigFragment {
                scope: FragmentScope::Org,
                scope_key: String::new(),
                fragment_name: "billing".to_string(),
                document: serde_json::json!({ "billing": { "plan": "pro" } }),
                enforced: vec!["billing.plan".to_string()],
                updated_by: None,
            },
        )
        .await
        .unwrap();

    let (document, pins) =
        store.assemble_layer_document(ORG, FragmentScope::Org, "").await.unwrap();

    // The effective document is the union of both fragments' documents.
    assert_eq!(document["org"]["name"], "Acme");
    assert_eq!(document["billing"]["plan"], "pro");

    // Each fragment's pins are preserved in the union (order = fragment_name).
    assert!(pins.contains(&"org.name".to_string()));
    assert!(pins.contains(&"billing.plan".to_string()));
    assert_eq!(pins.len(), 2, "no duplicate pins");

    db.close().await;
}

/// Process-unique suffix so repeated runs against the same Postgres database do
/// not collide on the identity primary key.
fn uniq() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};
    static N: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    format!("{nanos}-{}", N.fetch_add(1, Ordering::Relaxed))
}
