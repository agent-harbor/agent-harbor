// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the M8.e `apply_health_diff_of_org` persistence path.
//!
//! These tests prove the end-to-end data flow expected by the
//! M8.e server-side heartbeat handler:
//!
//! * Heartbeat carries a `FeatureHealthDiff` referencing N feature
//!   names; the server calls
//!   `store.apply_health_diff_of_org(executor, org, &diff)` with the
//!   organization the connection's SVID authorizes;
//!   only the named rows' `health` + `health_detail` columns mutate.
//! * Applying the same diff a second time changes 0 rows
//!   (idempotency contract).
//!
//! Each test gets its own on-disk SQLite database (per-test `tempfile`
//! path) so the migrations apply on a fresh file every time and there
//! is no cross-test bleed via the in-memory shared cache — matching the
//! M8.d convention documented at
//! `tests/executor_features_persistence.rs`.

use std::collections::BTreeMap;

use ah_domain_types::executor_features::{
    FeatureDescriptor, FeatureHealth, FeatureHealthDiff, FeatureName, FeatureScope,
    feature_set_hash,
};
use ah_local_db::{Database, ExecutorFeaturesStore, PoolConfig};
use tempfile::TempDir;

/// The organization the diffs below name. `replace_features` writes the
/// unstamped local inventory, which belongs to the one local fleet and so to
/// every organization-qualified statement.
const LOCAL_FLEET_ORG: &str = "local-fleet";

/// Open a brand-new on-disk SQLite database in a tempdir. Mirrors the
/// helper in `executor_features_persistence.rs`.
async fn fresh_db() -> (Database, TempDir) {
    let dir = tempfile::tempdir().expect("create tempdir");
    let path = dir.path().join("executor_features.sqlite");
    let url = format!("sqlite:{}", path.display());
    let db = Database::open(&url, &PoolConfig::default())
        .await
        .expect("open sqlite database");
    (db, dir)
}

fn descriptor(name: &str, version: &str, health: FeatureHealth) -> FeatureDescriptor {
    FeatureDescriptor {
        name: FeatureName::new(name).expect("valid feature name"),
        version: version.to_string(),
        attributes: BTreeMap::new(),
        scope: FeatureScope::SystemWide,
        health,
    }
}

/// Read the raw `(health, health_detail)` pair for a single executor
/// feature row. Used to assert the SQL-level state after a diff apply
/// (rather than re-decoding through `list_for_executor_of_org`).
async fn read_raw_health(
    db: &Database,
    executor_id: &str,
    feature_name: &str,
) -> (String, Option<String>) {
    use sqlx::Row;
    let row = sqlx::query(
        r#"
        SELECT health, health_detail
        FROM executor_features
        WHERE executor_id = ? AND feature_name = ?
        "#,
    )
    .bind(executor_id)
    .bind(feature_name)
    .fetch_one(db.pool())
    .await
    .expect("fetch row");
    let health: String = row.try_get("health").expect("health column");
    let detail: Option<String> = row.try_get("health_detail").expect("health_detail column");
    (health, detail)
}

/// Health-diff happy path: a 1-of-3 flip updates exactly that one
/// row's `health` + `health_detail`; the other two rows are byte-for-
/// byte untouched at the SQL level.
#[tokio::test]
async fn health_diff_flips_single_feature_only() {
    let (db, _dir) = fresh_db().await;
    let store = ExecutorFeaturesStore::new(db.pool());

    let features = vec![
        descriptor("browser.automation", "1.0.0", FeatureHealth::Available),
        descriptor("vm.kvm", "1.0.0", FeatureHealth::Available),
        descriptor("container.docker", "1.0.0", FeatureHealth::Available),
    ];
    store.replace_features("executor-1", &features).await.unwrap();

    // Sanity: all three rows start Available with NULL detail.
    for name in ["browser.automation", "vm.kvm", "container.docker"] {
        let (h, d) = read_raw_health(&db, "executor-1", name).await;
        assert_eq!(h, "available", "initial state for {name}");
        assert_eq!(d, None, "Available rows store NULL health_detail");
    }

    let diff = FeatureHealthDiff::new().with_change(
        FeatureName::new("vm.kvm").unwrap(),
        FeatureHealth::Degraded {
            reason: "nested-virt disabled".to_string(),
        },
    );

    let rows = store
        .apply_health_diff_of_org("executor-1", LOCAL_FLEET_ORG, &diff)
        .await
        .expect("apply");
    assert_eq!(rows, 1, "exactly one row flipped");

    // vm.kvm is now Degraded with the diff's reason.
    let (h, d) = read_raw_health(&db, "executor-1", "vm.kvm").await;
    assert_eq!(h, "degraded");
    assert_eq!(d, Some("nested-virt disabled".to_string()));

    // The other two rows must be completely unchanged at the SQL level.
    let (h, d) = read_raw_health(&db, "executor-1", "browser.automation").await;
    assert_eq!(h, "available");
    assert_eq!(d, None);
    let (h, d) = read_raw_health(&db, "executor-1", "container.docker").await;
    assert_eq!(h, "available");
    assert_eq!(d, None);
}

/// Idempotency contract: applying the same diff twice changes zero
/// rows on the second apply (the store's WHERE clause excludes rows
/// already at the target health).
#[tokio::test]
async fn health_diff_apply_twice_changes_zero_rows_second_time() {
    let (db, _dir) = fresh_db().await;
    let store = ExecutorFeaturesStore::new(db.pool());

    let features = vec![
        descriptor("browser.automation", "1.0.0", FeatureHealth::Available),
        descriptor("vm.kvm", "1.0.0", FeatureHealth::Available),
        descriptor("container.docker", "1.0.0", FeatureHealth::Available),
    ];
    store.replace_features("executor-1", &features).await.unwrap();

    let diff = FeatureHealthDiff::new()
        .with_change(
            FeatureName::new("browser.automation").unwrap(),
            FeatureHealth::Degraded {
                reason: "chromium binary missing".to_string(),
            },
        )
        .with_change(
            FeatureName::new("vm.kvm").unwrap(),
            FeatureHealth::Unavailable {
                reason: "kvm module not loaded".to_string(),
            },
        );

    let first = store
        .apply_health_diff_of_org("executor-1", LOCAL_FLEET_ORG, &diff)
        .await
        .expect("first apply");
    assert_eq!(first, 2, "first apply must update both rows");

    let second = store
        .apply_health_diff_of_org("executor-1", LOCAL_FLEET_ORG, &diff)
        .await
        .expect("second apply");
    assert_eq!(
        second, 0,
        "second apply must be a no-op (idempotency: rows already at target health)"
    );

    // State after both applies matches the diff.
    let (h, d) = read_raw_health(&db, "executor-1", "browser.automation").await;
    assert_eq!(h, "degraded");
    assert_eq!(d, Some("chromium binary missing".to_string()));
    let (h, d) = read_raw_health(&db, "executor-1", "vm.kvm").await;
    assert_eq!(h, "unavailable");
    assert_eq!(d, Some("kvm module not loaded".to_string()));

    // The unmodified row is still Available with NULL detail.
    let (h, d) = read_raw_health(&db, "executor-1", "container.docker").await;
    assert_eq!(h, "available");
    assert_eq!(d, None);
}

/// A diff that flips a row Degraded then back to Available restores
/// `health_detail` to NULL — exercising the Available branch of the
/// store's two-SQL-statement encoding.
#[tokio::test]
async fn health_diff_round_trip_through_degraded_back_to_available() {
    let (db, _dir) = fresh_db().await;
    let store = ExecutorFeaturesStore::new(db.pool());

    let features = vec![descriptor(
        "browser.automation",
        "1.0.0",
        FeatureHealth::Available,
    )];
    store.replace_features("executor-1", &features).await.unwrap();

    // Forward: Available → Degraded.
    let forward = FeatureHealthDiff::new().with_change(
        FeatureName::new("browser.automation").unwrap(),
        FeatureHealth::Degraded {
            reason: "transient".to_string(),
        },
    );
    let n = store
        .apply_health_diff_of_org("executor-1", LOCAL_FLEET_ORG, &forward)
        .await
        .unwrap();
    assert_eq!(n, 1);
    let (h, d) = read_raw_health(&db, "executor-1", "browser.automation").await;
    assert_eq!(h, "degraded");
    assert_eq!(d, Some("transient".to_string()));

    // Reverse: Degraded → Available. health_detail must drop back to NULL.
    let reverse = FeatureHealthDiff::new().with_change(
        FeatureName::new("browser.automation").unwrap(),
        FeatureHealth::Available,
    );
    let n = store
        .apply_health_diff_of_org("executor-1", LOCAL_FLEET_ORG, &reverse)
        .await
        .unwrap();
    assert_eq!(n, 1);
    let (h, d) = read_raw_health(&db, "executor-1", "browser.automation").await;
    assert_eq!(h, "available");
    assert_eq!(
        d, None,
        "restoring Available must set health_detail back to NULL"
    );

    // Idempotency for the Available case too: applying the same
    // reverse diff again should change zero rows.
    let n = store
        .apply_health_diff_of_org("executor-1", LOCAL_FLEET_ORG, &reverse)
        .await
        .unwrap();
    assert_eq!(
        n, 0,
        "reapplying the Available diff must not change any rows"
    );
}

/// Hosted-Tenant-Isolation M6 (Batch 11c): an attested executor id is the
/// cloud instance id, which is not unique across organizations, and the
/// inventory key includes the organization. So two organizations can each
/// hold an inventory under one executor id, and every statement that names
/// the executor outside a signed transaction must name the organization too.
///
/// Org A's heartbeat diff updates org A's rows only, each organization's hash
/// is the hash of its own inventory, and each organization's listing is its
/// own. When these functions keyed on the executor id alone, org A's diff
/// degraded org B's `vm.kvm` too, the hash covered both inventories (so no
/// heartbeat hash could ever match it), and the listing merged them.
#[tokio::test]
async fn health_diff_hash_and_listing_stay_within_their_own_org() {
    let (db, _dir) = fresh_db().await;
    let store = ExecutorFeaturesStore::new(db.pool());

    let org_a = vec![descriptor("vm.kvm", "1.0.0", FeatureHealth::Available)];
    let org_b = vec![
        descriptor("os.linux", "1.0.0", FeatureHealth::Available),
        descriptor("vm.kvm", "1.0.0", FeatureHealth::Available),
    ];
    store.replace_features_for_org("i-0shared", "org-a", &org_a).await.unwrap();
    store.replace_features_for_org("i-0shared", "org-b", &org_b).await.unwrap();

    let names = |features: Vec<FeatureDescriptor>| -> Vec<String> {
        features.into_iter().map(|feature| feature.name.as_str().to_string()).collect()
    };
    assert_eq!(
        names(store.list_for_executor_of_org("i-0shared", "org-a").await.unwrap()),
        vec!["vm.kvm".to_string()],
        "org A's listing is org A's inventory only"
    );
    assert_eq!(
        names(store.list_for_executor_of_org("i-0shared", "org-b").await.unwrap()),
        vec!["os.linux".to_string(), "vm.kvm".to_string()],
        "org B's listing is org B's inventory only"
    );
    assert_eq!(
        store.get_feature_set_hash_of_org("i-0shared", "org-a").await.unwrap(),
        Some(feature_set_hash(&org_a)),
        "org A's hash is the hash org A's executor reports"
    );
    assert_eq!(
        store.get_feature_set_hash_of_org("i-0shared", "org-b").await.unwrap(),
        Some(feature_set_hash(&org_b)),
        "org B's hash is the hash org B's executor reports"
    );
    assert_eq!(
        store.get_feature_set_hash_of_org("i-0shared", "org-c").await.unwrap(),
        None,
        "an organization with no inventory under the id has no hash"
    );

    // Org A's executor reports its kvm degraded.
    let diff = FeatureHealthDiff::new().with_change(
        FeatureName::new("vm.kvm").unwrap(),
        FeatureHealth::Degraded {
            reason: "org A's /dev/kvm is gone".to_string(),
        },
    );
    let updated = store.apply_health_diff_of_org("i-0shared", "org-a", &diff).await.unwrap();
    assert_eq!(updated, 1, "exactly org A's vm.kvm row is updated");

    let health = |features: Vec<FeatureDescriptor>| -> Vec<(String, FeatureHealth)> {
        features
            .into_iter()
            .map(|feature| (feature.name.as_str().to_string(), feature.health))
            .collect()
    };
    assert_eq!(
        health(store.list_for_executor_of_org("i-0shared", "org-a").await.unwrap()),
        vec![(
            "vm.kvm".to_string(),
            FeatureHealth::Degraded {
                reason: "org A's /dev/kvm is gone".to_string()
            }
        )],
        "org A's row carries the diff"
    );
    assert_eq!(
        health(store.list_for_executor_of_org("i-0shared", "org-b").await.unwrap()),
        vec![
            ("os.linux".to_string(), FeatureHealth::Available),
            ("vm.kvm".to_string(), FeatureHealth::Available),
        ],
        "org B's inventory under the same executor id is untouched by org A's diff"
    );
    assert_eq!(
        store.get_feature_set_hash_of_org("i-0shared", "org-b").await.unwrap(),
        Some(feature_set_hash(&org_b)),
        "org B's hash does not move when org A's executor reports a health change"
    );
    assert_ne!(
        store.get_feature_set_hash_of_org("i-0shared", "org-a").await.unwrap(),
        Some(feature_set_hash(&org_a)),
        "org A's hash follows its own diff"
    );
}
