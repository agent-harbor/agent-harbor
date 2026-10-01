// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the executor-features persistence layer (M8.d).
//!
//! Each test gets its own on-disk SQLite database (per-test `tempfile`
//! path) so the migrations apply on a fresh file every time and there is
//! no cross-test bleed via the in-memory shared cache. See M8.d milestone
//! plan note: "The sqlite per-test-file pattern is the convention (NOT
//! `:memory:`)."

use std::collections::BTreeMap;

use ah_domain_types::executor_features::{
    FeatureDescriptor, FeatureHealth, FeatureName, FeatureScope,
};
use ah_local_db::{Database, ExecutorFeaturesStore, PoolConfig};
use serde_json::json;
use tempfile::TempDir;

/// The organization every read below names. `replace_features` writes the
/// unstamped local inventory, which belongs to the one local fleet and so to
/// every organization-qualified statement.
const LOCAL_FLEET_ORG: &str = "local-fleet";

/// Open a brand-new on-disk SQLite database in a tempdir.
///
/// Returns the [`Database`] handle alongside the [`TempDir`] so the
/// caller can keep the directory alive for the test's lifetime. Dropping
/// the tempdir deletes the database file.
async fn fresh_db() -> (Database, TempDir) {
    let dir = tempfile::tempdir().expect("create tempdir");
    let path = dir.path().join("executor_features.sqlite");
    let url = format!("sqlite:{}", path.display());
    let db = Database::open(&url, &PoolConfig::default())
        .await
        .expect("open sqlite database");
    (db, dir)
}

fn descriptor(
    name: &str,
    version: &str,
    attrs: Vec<(&str, serde_json::Value)>,
    scope: FeatureScope,
    health: FeatureHealth,
) -> FeatureDescriptor {
    let mut bag = BTreeMap::new();
    for (k, v) in attrs {
        bag.insert(k.to_string(), v);
    }
    FeatureDescriptor {
        name: FeatureName::new(name).expect("valid feature name"),
        version: version.to_string(),
        attributes: bag,
        scope,
        health,
    }
}

/// Hello-features-persisted: a Hello carrying a 3-feature set lands in
/// the database with attributes, scope, and health intact.
#[tokio::test]
async fn hello_features_persisted_to_executor_features_table() {
    let (db, _dir) = fresh_db().await;
    let store = ExecutorFeaturesStore::new(db.pool());

    let features = vec![
        descriptor(
            "browser.automation",
            "1.2.0",
            vec![
                ("engines", json!(["chromium", "firefox"])),
                ("headed", json!(true)),
            ],
            FeatureScope::PerSessionAccount { max_concurrent: 4 },
            FeatureHealth::Available,
        ),
        descriptor(
            "vm.kvm",
            "1.0.0",
            vec![("nested_virt", json!(true)), ("kernel_min", json!("5.10"))],
            FeatureScope::SystemWide,
            FeatureHealth::Degraded {
                reason: "nested-virt disabled in BIOS".to_string(),
            },
        ),
        descriptor(
            "messaging.imessage",
            "1.0.0",
            vec![("account_email", json!("ops@example.com"))],
            FeatureScope::Singleton,
            FeatureHealth::Unavailable {
                reason: "accessibility permission revoked".to_string(),
            },
        ),
    ];

    store.replace_features("executor-1", &features).await.expect("replace_features");

    // Cross-check via raw SQL: every row should be present, the
    // attribute bytes should be valid JSON, and the health detail
    // should match the variant.
    use sqlx::Row;
    let rows = sqlx::query(
        r#"
        SELECT feature_name, feature_version, attributes,
               scope, health, health_detail
        FROM executor_features
        WHERE executor_id = ?
        ORDER BY feature_name ASC
        "#,
    )
    .bind("executor-1")
    .fetch_all(db.pool())
    .await
    .expect("fetch executor_features rows");
    assert_eq!(rows.len(), 3, "all three Hello features must be persisted");

    let names: Vec<String> =
        rows.iter().map(|r| r.try_get::<String, _>("feature_name").unwrap()).collect();
    assert_eq!(
        names,
        vec![
            "browser.automation".to_string(),
            "messaging.imessage".to_string(),
            "vm.kvm".to_string(),
        ]
    );

    // Versions intact.
    let versions: Vec<String> = rows
        .iter()
        .map(|r| r.try_get::<String, _>("feature_version").unwrap())
        .collect();
    assert_eq!(versions, vec!["1.2.0", "1.0.0", "1.0.0"]);

    // Attributes round-trip via JSON.
    let browser_attrs_bytes: Vec<u8> = rows[0].try_get("attributes").unwrap();
    let browser_attrs: BTreeMap<String, serde_json::Value> =
        serde_json::from_slice(&browser_attrs_bytes).expect("decode attribute JSON");
    assert_eq!(
        browser_attrs.get("engines"),
        Some(&json!(["chromium", "firefox"]))
    );
    assert_eq!(browser_attrs.get("headed"), Some(&json!(true)));

    // Scope encoded canonically.
    let scopes: Vec<String> =
        rows.iter().map(|r| r.try_get::<String, _>("scope").unwrap()).collect();
    assert_eq!(
        scopes,
        vec![
            "per_session_account:4".to_string(),
            "singleton".to_string(),
            "system_wide".to_string(),
        ]
    );

    // Health tag + detail.
    let health_tags: Vec<String> =
        rows.iter().map(|r| r.try_get::<String, _>("health").unwrap()).collect();
    assert_eq!(
        health_tags,
        vec!["available", "unavailable", "degraded"]
            .into_iter()
            .map(String::from)
            .collect::<Vec<_>>()
    );
    let health_details: Vec<Option<String>> = rows
        .iter()
        .map(|r| r.try_get::<Option<String>, _>("health_detail").unwrap())
        .collect();
    assert_eq!(health_details[0], None, "Available has no detail");
    assert_eq!(
        health_details[1],
        Some("accessibility permission revoked".to_string())
    );
    assert_eq!(
        health_details[2],
        Some("nested-virt disabled in BIOS".to_string())
    );
}

/// Hello-features-replace-prior: full re-announce semantics. After
/// `replace_features([A, B])` followed by `replace_features([B, C])`,
/// the executor's stored set is exactly `[B, C]` — `A` is gone, `B` is
/// updated, `C` is new. Matches §6.8 "Hello receipt" semantics.
#[tokio::test]
async fn hello_features_replace_prior() {
    let (db, _dir) = fresh_db().await;
    let store = ExecutorFeaturesStore::new(db.pool());

    let a = descriptor(
        "browser.automation",
        "1.0.0",
        vec![("engines", json!(["chromium"]))],
        FeatureScope::SystemWide,
        FeatureHealth::Available,
    );
    let b_v1 = descriptor(
        "vm.kvm",
        "1.0.0",
        vec![("nested_virt", json!(false))],
        FeatureScope::SystemWide,
        FeatureHealth::Available,
    );

    store
        .replace_features("executor-1", &[a.clone(), b_v1.clone()])
        .await
        .expect("first replace");

    // Sanity: A and B v1 present.
    let initial = store
        .list_for_executor_of_org("executor-1", LOCAL_FLEET_ORG)
        .await
        .expect("list initial");
    assert_eq!(initial.len(), 2);
    assert!(initial.iter().any(|f| f.name.as_str() == "browser.automation"));
    assert!(initial.iter().any(|f| f.name.as_str() == "vm.kvm"));

    // Second announce: B's version bumps to 1.1.0 with new attributes,
    // and a new feature C arrives. A must be removed.
    let b_v2 = descriptor(
        "vm.kvm",
        "1.1.0",
        vec![("nested_virt", json!(true)), ("kernel_min", json!("5.15"))],
        FeatureScope::SystemWide,
        FeatureHealth::Available,
    );
    let c = descriptor(
        "container.docker",
        "1.0.0",
        vec![("socket_reachable", json!(true))],
        FeatureScope::SystemWide,
        FeatureHealth::Available,
    );
    store
        .replace_features("executor-1", &[b_v2.clone(), c.clone()])
        .await
        .expect("second replace");

    let after = store
        .list_for_executor_of_org("executor-1", LOCAL_FLEET_ORG)
        .await
        .expect("list after");
    assert_eq!(
        after.len(),
        2,
        "exactly B and C remain after the second replace"
    );

    let names: Vec<String> = after.iter().map(|f| f.name.as_str().to_string()).collect();
    assert!(
        !names.contains(&"browser.automation".to_string()),
        "feature A (browser.automation) must be removed by the second replace"
    );
    assert!(
        names.contains(&"container.docker".to_string()),
        "C must be inserted"
    );
    assert!(names.contains(&"vm.kvm".to_string()), "B must remain");

    // B's payload must reflect the update, not the prior version.
    let b_stored = after.iter().find(|f| f.name.as_str() == "vm.kvm").expect("B present");
    assert_eq!(b_stored.version, "1.1.0", "B version must be updated");
    assert_eq!(b_stored.attributes.get("nested_virt"), Some(&json!(true)));
    assert_eq!(b_stored.attributes.get("kernel_min"), Some(&json!("5.15")));
}

/// List-for-executor must return the same `FeatureDescriptor`s that were
/// stored. The check is set-equality (the store sorts by name, so the
/// order is deterministic but not necessarily the input order).
#[tokio::test]
async fn list_for_executor_round_trips_features() {
    let (db, _dir) = fresh_db().await;
    let store = ExecutorFeaturesStore::new(db.pool());

    let mut features = vec![
        descriptor(
            "browser.automation",
            "1.2.0",
            vec![
                ("engines", json!(["chromium", "firefox"])),
                ("headed", json!(true)),
                ("cdp_screencast", json!(false)),
            ],
            FeatureScope::PerSessionAccount { max_concurrent: 3 },
            FeatureHealth::Available,
        ),
        descriptor(
            "vm.kvm",
            "1.0.0",
            vec![("nested_virt", json!(true)), ("kernel_min", json!("5.10"))],
            FeatureScope::SystemWide,
            FeatureHealth::Degraded {
                reason: "missing /dev/kvm permissions".to_string(),
            },
        ),
        descriptor(
            "gpu.cuda",
            "2.0.0",
            vec![
                ("device_count", json!(2)),
                ("driver_version", json!("550.54.15")),
            ],
            FeatureScope::Singleton,
            FeatureHealth::Available,
        ),
    ];

    store.replace_features("executor-1", &features).await.expect("replace_features");

    let mut listed = store
        .list_for_executor_of_org("executor-1", LOCAL_FLEET_ORG)
        .await
        .expect("list_for_executor");

    // Compare as sets (the store sorts by name; the input order was
    // different, so we sort both sides before equality).
    features.sort_by(|a, b| a.name.as_str().cmp(b.name.as_str()));
    listed.sort_by(|a, b| a.name.as_str().cmp(b.name.as_str()));
    assert_eq!(
        listed, features,
        "list_for_executor must round-trip the stored set"
    );
}

/// Find-executors-by-feature with the `healthy_only` filter:
///   * X advertises browser.automation Available
///   * Y advertises browser.automation Degraded
///   * Z advertises vm.kvm Available
///
/// `healthy_only=true` → only X
/// `healthy_only=false` → X + Y
/// Non-advertising executor never appears.
#[tokio::test]
async fn find_executors_by_feature_with_healthy_filter() {
    let (db, _dir) = fresh_db().await;
    let store = ExecutorFeaturesStore::new(db.pool());

    let browser_available = descriptor(
        "browser.automation",
        "1.0.0",
        vec![("engines", json!(["chromium"]))],
        FeatureScope::SystemWide,
        FeatureHealth::Available,
    );
    let browser_degraded = descriptor(
        "browser.automation",
        "1.0.0",
        vec![("engines", json!(["chromium"]))],
        FeatureScope::SystemWide,
        FeatureHealth::Degraded {
            reason: "headless mode unavailable".to_string(),
        },
    );
    let kvm = descriptor(
        "vm.kvm",
        "1.0.0",
        vec![("nested_virt", json!(true))],
        FeatureScope::SystemWide,
        FeatureHealth::Available,
    );

    store
        .replace_features("executor-x", std::slice::from_ref(&browser_available))
        .await
        .unwrap();
    store
        .replace_features("executor-y", std::slice::from_ref(&browser_degraded))
        .await
        .unwrap();
    store.replace_features("executor-z", std::slice::from_ref(&kvm)).await.unwrap();

    let browser_name = FeatureName::new("browser.automation").unwrap();
    let healthy = store
        .find_executors_by_feature(&browser_name, true)
        .await
        .expect("find healthy");
    assert_eq!(
        healthy,
        vec!["executor-x".to_string()],
        "only the Available executor counts under healthy_only=true"
    );

    let any = store.find_executors_by_feature(&browser_name, false).await.expect("find any");
    assert_eq!(
        any,
        vec!["executor-x".to_string(), "executor-y".to_string()],
        "healthy_only=false includes degraded advertisements"
    );

    // Non-matching feature returns empty.
    let messaging = FeatureName::new("messaging.imessage").unwrap();
    let no_one = store.find_executors_by_feature(&messaging, false).await.expect("find none");
    assert!(
        no_one.is_empty(),
        "no executor advertises messaging.imessage"
    );
}

/// Simulated-executor Hello → store flow (M8.d integration shape).
///
/// Standalone proof that the persistence layer accepts exactly the shape
/// of data a real `Hello` message carries: this test synthesizes the
/// extended `Hello` (via the public protocol API in `ah-connectivity`),
/// extracts its `features` vec, and passes it to `replace_features`.
/// The result matches what list_for_executor reads back, and the
/// `feature_set_hash` advertised on the Hello equals the hash recomputed
/// over the stored set after round-trip.
///
/// This stands in for the "Server-side: persist on receive" deliverable
/// at the data-flow level. The full wire-up site
/// (`ah-cli::agent::access_point::handle_executor_connection`) is
/// documented as a gap in the M8.d milestone status entry: it requires
/// threading a `Database` handle into `AccessPointArgs`, which is a
/// cross-cutting refactor deferred to a follow-up.
#[tokio::test]
async fn simulated_hello_to_store_persists_features() {
    use ah_connectivity::control_messages::{AuthzContext, Hello};
    use ah_domain_types::executor_features::feature_set_hash;

    let (db, _dir) = fresh_db().await;
    let store = ExecutorFeaturesStore::new(db.pool());

    let features = vec![
        descriptor(
            "browser.automation",
            "1.2.0",
            vec![("engines", json!(["chromium"])), ("headed", json!(true))],
            FeatureScope::SystemWide,
            FeatureHealth::Available,
        ),
        descriptor(
            "vm.kvm",
            "1.0.0",
            vec![("nested_virt", json!(true))],
            FeatureScope::SystemWide,
            FeatureHealth::Available,
        ),
        descriptor(
            "container.docker",
            "1.0.0",
            vec![("socket_reachable", json!(true))],
            FeatureScope::SystemWide,
            FeatureHealth::Available,
        ),
    ];

    // Build the Hello the way an executor's enrollment code would: the
    // public API constructor + `with_features` auto-computes the hash.
    let hello = Hello::new(
        "executor-sim",
        AuthzContext::new("11111111-1111-1111-1111-111111111111"),
    )
    .with_features(features.clone());

    let advertised_hash = hello.feature_set_hash;
    assert_eq!(
        advertised_hash,
        feature_set_hash(&features),
        "Hello::with_features must populate the canonical hash"
    );

    // Server-side equivalent of "persist on receive".
    store
        .replace_features(&hello.executor_id, &hello.features)
        .await
        .expect("replace_features for simulated Hello");

    // Round-trip: stored set's hash matches what the executor advertised.
    let stored = store
        .list_for_executor_of_org("executor-sim", LOCAL_FLEET_ORG)
        .await
        .expect("list_for_executor");
    assert_eq!(stored.len(), features.len());
    let stored_hash = feature_set_hash(&stored);
    assert_eq!(
        stored_hash, advertised_hash,
        "feature_set_hash recomputed over stored rows must match the executor's advertised value"
    );
}

/// Clear-for-executor wipes the executor's advertisements and is
/// idempotent on a never-seen executor.
#[tokio::test]
async fn clear_for_executor_removes_all_rows() {
    let (db, _dir) = fresh_db().await;
    let store = ExecutorFeaturesStore::new(db.pool());

    let features = vec![
        descriptor(
            "browser.automation",
            "1.0.0",
            vec![],
            FeatureScope::SystemWide,
            FeatureHealth::Available,
        ),
        descriptor(
            "vm.kvm",
            "1.0.0",
            vec![],
            FeatureScope::SystemWide,
            FeatureHealth::Available,
        ),
    ];
    store.replace_features("executor-1", &features).await.unwrap();
    assert_eq!(
        store
            .list_for_executor_of_org("executor-1", LOCAL_FLEET_ORG)
            .await
            .unwrap()
            .len(),
        2
    );

    store.clear_for_executor("executor-1").await.unwrap();
    assert!(
        store
            .list_for_executor_of_org("executor-1", LOCAL_FLEET_ORG)
            .await
            .unwrap()
            .is_empty(),
        "clear_for_executor must remove every row for the executor"
    );

    // Idempotent: clearing a never-seen executor is a no-op.
    store
        .clear_for_executor("executor-never-seen")
        .await
        .expect("clear on missing executor must not error");
}

/// Every `(org_id, feature_name)` row stored for `executor_id`, sorted; an
/// unstamped row reports its organization as `-`.
async fn stamped_rows(db: &Database, executor_id: &str) -> Vec<(String, String)> {
    let rows = sqlx::query(
        "SELECT COALESCE(org_id, '-') AS org, feature_name FROM executor_features \
         WHERE executor_id = ? ORDER BY org, feature_name",
    )
    .bind(executor_id)
    .fetch_all(db.pool())
    .await
    .expect("read the stored inventory rows");
    rows.iter()
        .map(|row| {
            use sqlx::Row;
            (
                row.try_get::<String, _>("org").expect("org"),
                row.try_get::<String, _>("feature_name").expect("feature_name"),
            )
        })
        .collect()
}

/// Batch 11b: one cloud instance id re-enrolled into another organization
/// while the first organization's rows are still stored (its gateway crashed
/// before the disconnect clear). The inventory key includes the organization,
/// so the second organization's `Hello` write succeeds — it used to collide on
/// the `(executor_id, feature_name)` key — and never touches the first
/// organization's rows; each organization's clear removes only its own.
#[tokio::test]
async fn stamped_inventories_of_two_orgs_coexist_under_one_executor_id() {
    let (db, _dir) = fresh_db().await;
    let store = ExecutorFeaturesStore::new(db.pool());
    let linux = descriptor(
        "os.linux",
        "1.0.0",
        vec![],
        FeatureScope::SystemWide,
        FeatureHealth::Available,
    );
    let kvm = descriptor(
        "vm.kvm",
        "1.0.0",
        vec![],
        FeatureScope::SystemWide,
        FeatureHealth::Available,
    );

    store
        .replace_features_for_org("i-0shared", "org-a", &[linux.clone(), kvm.clone()])
        .await
        .expect("org A's gateway writes its inventory");
    store
        .replace_features_for_org("i-0shared", "org-b", std::slice::from_ref(&linux))
        .await
        .expect("org B's inventory of the same instance id must not collide with org A's rows");
    assert_eq!(
        stamped_rows(&db, "i-0shared").await,
        vec![
            ("org-a".to_string(), "os.linux".to_string()),
            ("org-a".to_string(), "vm.kvm".to_string()),
            ("org-b".to_string(), "os.linux".to_string()),
        ]
    );

    // Org B re-announces a different set: only org B's rows change.
    store
        .replace_features_for_org("i-0shared", "org-b", std::slice::from_ref(&kvm))
        .await
        .expect("org B re-announces");
    store
        .clear_for_executor_of_org("i-0shared", "org-a")
        .await
        .expect("org A clears");
    assert_eq!(
        stamped_rows(&db, "i-0shared").await,
        vec![("org-b".to_string(), "vm.kvm".to_string())],
        "each organization's replace and clear touch only its own rows"
    );

    // Unstamped (local) rows stay unique per (executor_id, feature_name).
    let duplicate = store.replace_features("local-executor", &[linux.clone(), linux]).await;
    assert!(
        duplicate.is_err(),
        "an unstamped inventory must not hold one feature twice: {duplicate:?}"
    );
    assert!(stamped_rows(&db, "local-executor").await.is_empty());
}
