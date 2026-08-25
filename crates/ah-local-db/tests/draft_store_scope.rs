// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable draft CRUD and legacy tenant-scope regression coverage.

use ah_local_db::{Database, DraftRecord, DraftStore, TenantContext, TenantId};

fn record(id: &str, description: &str) -> DraftRecord {
    DraftRecord {
        id: id.to_string(),
        description: description.to_string(),
        repository: String::new(),
        branch: None,
        models: r#"{"format":"agent-harbor-rest-draft-v1","draft":{"prompt":"","repo":{"mode":"none"},"agents":[],"runtime":{"type":"local"},"delivery":{"mode":"patch"}}}"#.to_string(),
        created_at: "2026-08-25T09:00:00.000000Z".to_string(),
        updated_at: "2026-08-25T09:00:00.000000Z".to_string(),
        repository_id: None,
    }
}

#[tokio::test]
async fn draft_store_crud_and_legacy_tenant_scope_sqlite() {
    let db = Database::open_in_memory().await.expect("open SQLite");
    let repository_id_columns: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pragma_table_info('drafts') WHERE name = 'repository_id'",
    )
    .fetch_one(db.pool())
    .await
    .expect("inspect SQLite draft catalog");
    assert_eq!(
        repository_id_columns, 1,
        "SQLite keeps its catalog-link column"
    );

    let tenant_a = TenantContext::new(
        TenantId::new("10000000-0000-4000-8000-000000000001").expect("valid tenant A"),
    );
    let tenant_b = TenantContext::new(
        TenantId::new("20000000-0000-4000-8000-000000000002").expect("valid tenant B"),
    );
    let tenant_a_store = DraftStore::new(db.pool(), &tenant_a);
    let tenant_b_store = DraftStore::new(db.pool(), &tenant_b);

    tenant_a_store
        .insert(&record("draft-a", "tenant-a"))
        .await
        .expect("insert tenant A draft");
    tenant_b_store
        .insert(&record("draft-b", "tenant-b"))
        .await
        .expect("insert tenant B draft");

    assert_eq!(
        tenant_a_store
            .list()
            .await
            .expect("list tenant A")
            .into_iter()
            .map(|draft| draft.id)
            .collect::<Vec<_>>(),
        vec!["draft-a"]
    );
    assert!(tenant_b_store.get_by_id("draft-a").await.expect("cross-tenant get").is_none());
    assert!(
        tenant_b_store
            .update_with("draft-a", Ok)
            .await
            .expect("cross-tenant update")
            .is_none()
    );
    assert!(!tenant_b_store.delete_existing("draft-a").await.expect("cross-tenant delete"));

    let updated = tenant_a_store
        .update_with("draft-a", |mut draft| {
            assert_eq!(draft.created_at, "2026-08-25T09:00:00.000000Z");
            draft.description = "tenant-a-updated".to_string();
            draft.updated_at = "2026-08-25T09:01:00.000000Z".to_string();
            Ok(draft)
        })
        .await
        .expect("update tenant A")
        .expect("visible tenant A draft");
    assert_eq!(updated.description, "tenant-a-updated");
    assert_eq!(updated.created_at, "2026-08-25T09:00:00.000000Z");
    assert_eq!(updated.updated_at, "2026-08-25T09:01:00.000000Z");

    assert!(tenant_a_store.delete_existing("draft-a").await.expect("delete tenant A"));
    assert!(tenant_a_store.get_by_id("draft-a").await.expect("get deleted").is_none());
    assert!(tenant_b_store.get_by_id("draft-b").await.expect("tenant B remains").is_some());
}
