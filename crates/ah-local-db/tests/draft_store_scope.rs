// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable draft CRUD and OT4 scope regression coverage.

use ah_local_db::{Database, DraftRecord, DraftStore, TeamId, TenantContext, TenantId};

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

async fn exercise_backend(db: &Database, suffix: &str) {
    let org_a = TenantContext::new(
        TenantId::new(format!("10000000-0000-4000-8000-{suffix:0>12}")).expect("valid org A"),
    );
    let org_b = TenantContext::new(
        TenantId::new(format!("20000000-0000-4000-8000-{suffix:0>12}")).expect("valid org B"),
    );
    let team_a =
        TeamId::new(format!("30000000-0000-4000-8000-{suffix:0>12}")).expect("valid team A");
    let team_b =
        TeamId::new(format!("40000000-0000-4000-8000-{suffix:0>12}")).expect("valid team B");

    let org_store = DraftStore::for_database(db, &org_a);
    let team_a_store = DraftStore::for_database(db, &org_a).with_team(Some(team_a.clone()));
    let team_b_store = DraftStore::for_database(db, &org_a).with_team(Some(team_b.clone()));
    let foreign_org_store = DraftStore::for_database(db, &org_b);

    let org_id = format!("draft-org-{suffix}");
    let team_a_id = format!("draft-team-a-{suffix}");
    let team_b_id = format!("draft-team-b-{suffix}");
    let foreign_id = format!("draft-foreign-{suffix}");
    org_store.insert(&record(&org_id, "org")).await.expect("insert org draft");
    team_a_store
        .insert(&record(&team_a_id, "team-a"))
        .await
        .expect("insert team A draft");
    team_b_store
        .insert(&record(&team_b_id, "team-b"))
        .await
        .expect("insert team B draft");
    foreign_org_store
        .insert(&record(&foreign_id, "foreign"))
        .await
        .expect("insert foreign draft");

    let team_a_ids = team_a_store
        .list()
        .await
        .expect("list team A")
        .into_iter()
        .map(|draft| draft.id)
        .collect::<Vec<_>>();
    assert!(team_a_ids.contains(&org_id));
    assert!(team_a_ids.contains(&team_a_id));
    assert!(!team_a_ids.contains(&team_b_id));
    assert!(!team_a_ids.contains(&foreign_id));

    let org_ids = org_store
        .list()
        .await
        .expect("list org")
        .into_iter()
        .map(|draft| draft.id)
        .collect::<Vec<_>>();
    assert!(org_ids.contains(&org_id));
    assert!(org_ids.contains(&team_a_id));
    assert!(org_ids.contains(&team_b_id));
    assert!(!org_ids.contains(&foreign_id));

    assert!(team_a_store.get_by_id(&team_a_id).await.expect("get own").is_some());
    assert!(team_b_store.get_by_id(&team_a_id).await.expect("get cross-team").is_none());
    assert!(foreign_org_store.get_by_id(&team_a_id).await.expect("get cross-org").is_none());

    let updated = team_a_store
        .update_with(&team_a_id, |mut draft| {
            assert_eq!(draft.created_at, "2026-08-25T09:00:00.000000Z");
            draft.description = "team-a-updated".to_string();
            draft.updated_at = "2026-08-25T09:01:00.000000Z".to_string();
            Ok(draft)
        })
        .await
        .expect("update own")
        .expect("visible draft");
    assert_eq!(updated.description, "team-a-updated");
    assert_eq!(updated.created_at, "2026-08-25T09:00:00.000000Z");
    assert_eq!(updated.updated_at, "2026-08-25T09:01:00.000000Z");
    assert!(team_b_store.update_with(&team_a_id, Ok).await.expect("hidden update").is_none());
    assert!(!team_b_store.delete_existing(&team_a_id).await.expect("hidden delete"));
    assert!(team_a_store.delete_existing(&team_a_id).await.expect("own delete"));
    assert!(team_a_store.get_by_id(&team_a_id).await.expect("get deleted").is_none());

    assert!(org_store.delete_existing(&org_id).await.expect("cleanup org"));
    assert!(org_store.delete_existing(&team_b_id).await.expect("cleanup team B"));
    assert!(foreign_org_store.delete_existing(&foreign_id).await.expect("cleanup foreign"));
}

#[tokio::test]
async fn draft_store_crud_and_scope_sqlite() {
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
    let unique = uuid::Uuid::new_v4().simple().to_string();
    exercise_backend(&db, &unique[..12]).await;
}
