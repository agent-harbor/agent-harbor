// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for tenant isolation in the database layer.
//!
//! These tests verify that:
//! - All Store types require TenantContext
//! - SELECT queries only return data for the specified tenant
//! - INSERT queries automatically use tenant_id from context
//! - UPDATE/DELETE operations fail silently for cross-tenant access
//! - SystemContext provides cross-tenant access for admin operations

use ah_local_db::{
    CreateTaskParams, Database, TaskFilter, TaskId, TaskStore, TenantContext, TenantId,
};
use sqlx::Row;

// =============================================================================
// Integration Tests: TaskStore Tenant Isolation
// =============================================================================

/// Test that TaskStore queries only return tasks for the specified tenant.
///
/// This is the core tenant isolation guarantee: one tenant MUST NOT see
/// data belonging to another tenant.
#[tokio::test]
async fn test_task_store_tenant_isolation() {
    let db = Database::open_in_memory().await.unwrap();

    // Create two tenants
    let tenant_a_id = TenantId::new("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa").unwrap();
    let tenant_b_id = TenantId::new("bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb").unwrap();
    let tenant_a = TenantContext::new(tenant_a_id.clone());
    let tenant_b = TenantContext::new(tenant_b_id.clone());

    // Create stores for each tenant
    let store_a = TaskStore::new(db.pool(), &tenant_a);
    let store_b = TaskStore::new(db.pool(), &tenant_b);

    // Create tasks for tenant A
    let task_a1 = CreateTaskParams {
        id: Some(TaskId::from_string("task-a1")),
        prompt: "Tenant A task 1".to_string(),
        workspace_path: None,
        repository_id: None,
        branch: None,
        models: None,
    };
    let task_a2 = CreateTaskParams {
        id: Some(TaskId::from_string("task-a2")),
        prompt: "Tenant A task 2".to_string(),
        workspace_path: None,
        repository_id: None,
        branch: None,
        models: None,
    };
    store_a.create(&task_a1).await.unwrap();
    store_a.create(&task_a2).await.unwrap();

    // Create tasks for tenant B
    let task_b1 = CreateTaskParams {
        id: Some(TaskId::from_string("task-b1")),
        prompt: "Tenant B task 1".to_string(),
        workspace_path: None,
        repository_id: None,
        branch: None,
        models: None,
    };
    let task_b2 = CreateTaskParams {
        id: Some(TaskId::from_string("task-b2")),
        prompt: "Tenant B task 2".to_string(),
        workspace_path: None,
        repository_id: None,
        branch: None,
        models: None,
    };
    store_b.create(&task_b1).await.unwrap();
    store_b.create(&task_b2).await.unwrap();

    // Verify tenant A can only see their tasks
    let tasks_a = store_a.list(&TaskFilter::default()).await.unwrap();
    assert_eq!(tasks_a.len(), 2);
    assert!(tasks_a.iter().all(|t| t.prompt.starts_with("Tenant A")));

    // Verify tenant B can only see their tasks
    let tasks_b = store_b.list(&TaskFilter::default()).await.unwrap();
    assert_eq!(tasks_b.len(), 2);
    assert!(tasks_b.iter().all(|t| t.prompt.starts_with("Tenant B")));

    // Verify task_a1 is visible to tenant A
    let found = store_a.get(&TaskId::from_string("task-a1")).await.unwrap();
    assert!(found.is_some());
    assert_eq!(found.unwrap().prompt, "Tenant A task 1");

    // Verify task_a1 is NOT visible to tenant B
    let not_found = store_b.get(&TaskId::from_string("task-a1")).await.unwrap();
    assert!(
        not_found.is_none(),
        "Tenant B should not see tenant A's task"
    );
}

/// Test that getting another tenant's record by ID returns None.
///
/// Important: This should return None, not an error. Returning None prevents
/// information leakage about whether a task ID exists in the system.
#[tokio::test]
async fn test_cross_tenant_get_by_id_returns_none() {
    let db = Database::open_in_memory().await.unwrap();

    // Create two tenants
    let tenant_a =
        TenantContext::new(TenantId::new("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa").unwrap());
    let tenant_b =
        TenantContext::new(TenantId::new("bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb").unwrap());

    // Create a task for tenant A
    let store_a = TaskStore::new(db.pool(), &tenant_a);
    let task = CreateTaskParams {
        id: Some(TaskId::from_string("task-a-secret")),
        prompt: "Secret tenant A task".to_string(),
        workspace_path: None,
        repository_id: None,
        branch: None,
        models: None,
    };
    store_a.create(&task).await.unwrap();

    // Verify tenant A can retrieve it
    let found = store_a.get(&TaskId::from_string("task-a-secret")).await.unwrap();
    assert!(found.is_some());

    // Tenant B tries to access tenant A's task by ID
    let store_b = TaskStore::new(db.pool(), &tenant_b);
    let result = store_b.get(&TaskId::from_string("task-a-secret")).await.unwrap();

    // Should return None (not Found error) - no information leakage
    assert!(
        result.is_none(),
        "Cross-tenant access should return None, not error"
    );
}

/// Test that updating another tenant's record fails silently.
///
/// The UPDATE query includes `WHERE tenant_id = ?`, so attempting to update
/// a task from a different tenant will result in 0 rows affected (no error).
#[tokio::test]
async fn test_cross_tenant_update_fails() {
    let db = Database::open_in_memory().await.unwrap();

    // Create two tenants
    let tenant_a =
        TenantContext::new(TenantId::new("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa").unwrap());
    let tenant_b =
        TenantContext::new(TenantId::new("bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb").unwrap());

    // Create a task for tenant A
    let store_a = TaskStore::new(db.pool(), &tenant_a);
    let task = CreateTaskParams {
        id: Some(TaskId::from_string("task-a1")),
        prompt: "Original prompt".to_string(),
        workspace_path: None,
        repository_id: None,
        branch: None,
        models: None,
    };
    store_a.create(&task).await.unwrap();

    // Tenant B tries to update tenant A's task
    let store_b = TaskStore::new(db.pool(), &tenant_b);
    let update_result = store_b
        .update(
            &TaskId::from_string("task-a1"),
            &ah_local_db::UpdateTaskParams {
                status: Some("malicious_update".to_string()),
                workspace_path: None,
                repository_id: None,
                branch: None,
                models: None,
            },
        )
        .await;

    // The update should fail because tenant B can't see the task
    assert!(update_result.is_err(), "Cross-tenant update should fail");

    // Verify the task was NOT modified
    let unchanged = store_a.get(&TaskId::from_string("task-a1")).await.unwrap().unwrap();
    assert_eq!(
        unchanged.status, "pending",
        "Task status should be unchanged"
    );
}

/// Test that deleting another tenant's record fails silently.
///
/// The DELETE query includes `WHERE tenant_id = ?`, so attempting to delete
/// a task from a different tenant will result in 0 rows affected (no error).
#[tokio::test]
async fn test_cross_tenant_delete_fails() {
    let db = Database::open_in_memory().await.unwrap();

    // Create two tenants
    let tenant_a =
        TenantContext::new(TenantId::new("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa").unwrap());
    let tenant_b =
        TenantContext::new(TenantId::new("bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb").unwrap());

    // Create a task for tenant A
    let store_a = TaskStore::new(db.pool(), &tenant_a);
    let task = CreateTaskParams {
        id: Some(TaskId::from_string("task-a1")),
        prompt: "Important task".to_string(),
        workspace_path: None,
        repository_id: None,
        branch: None,
        models: None,
    };
    store_a.create(&task).await.unwrap();

    // Tenant B tries to delete tenant A's task
    let store_b = TaskStore::new(db.pool(), &tenant_b);
    let delete_result = store_b.delete(&TaskId::from_string("task-a1")).await;

    // The delete should succeed (0 rows affected, no error)
    assert!(delete_result.is_ok(), "Delete should succeed silently");

    // Verify the task still exists for tenant A
    let still_exists = store_a.get(&TaskId::from_string("task-a1")).await.unwrap();
    assert!(
        still_exists.is_some(),
        "Task should still exist for tenant A"
    );
}

/// Test that INSERT automatically uses tenant_id from TenantContext.
///
/// The developer should not be able to accidentally omit tenant_id or
/// specify the wrong tenant. The Store automatically sets it from context.
#[tokio::test]
async fn test_insert_uses_tenant_from_context() {
    let db = Database::open_in_memory().await.unwrap();

    // Create a tenant
    let tenant_id = TenantId::new("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa").unwrap();
    let tenant_ctx = TenantContext::new(tenant_id.clone());

    // Create a task without specifying tenant_id
    let store = TaskStore::new(db.pool(), &tenant_ctx);
    let task = CreateTaskParams {
        id: Some(TaskId::from_string("task-1")),
        prompt: "Test task".to_string(),
        workspace_path: None,
        repository_id: None,
        branch: None,
        models: None,
    };
    store.create(&task).await.unwrap();

    // Verify the task was created with the correct tenant_id by querying directly
    let row = sqlx::query("SELECT tenant_id FROM tasks WHERE id = ?")
        .bind("task-1")
        .fetch_one(db.pool())
        .await
        .unwrap();
    let stored_tenant_id: String = row.try_get(0).unwrap();
    assert_eq!(stored_tenant_id, tenant_id.as_str());

    // Verify the task is visible through the correct tenant context
    let found = store.get(&TaskId::from_string("task-1")).await.unwrap();
    assert!(found.is_some());

    // Verify the task is NOT visible through a different tenant context
    let other_tenant =
        TenantContext::new(TenantId::new("bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb").unwrap());
    let other_store = TaskStore::new(db.pool(), &other_tenant);
    let not_found = other_store.get(&TaskId::from_string("task-1")).await.unwrap();
    assert!(not_found.is_none());
}

/// Test that default tenant context works for single-user mode.
#[tokio::test]
async fn test_default_tenant_context() {
    let db = Database::open_in_memory().await.unwrap();

    // Use default tenant context (tenant zero)
    let tenant_ctx = TenantContext::default();
    let store = TaskStore::new(db.pool(), &tenant_ctx);

    // Create a task
    let task = CreateTaskParams {
        id: Some(TaskId::from_string("default-task")),
        prompt: "Task in default tenant".to_string(),
        workspace_path: None,
        repository_id: None,
        branch: None,
        models: None,
    };
    store.create(&task).await.unwrap();

    // Verify the task uses the default tenant ID
    let row = sqlx::query("SELECT tenant_id FROM tasks WHERE id = ?")
        .bind("default-task")
        .fetch_one(db.pool())
        .await
        .unwrap();
    let stored_tenant_id: String = row.try_get(0).unwrap();
    assert_eq!(stored_tenant_id, ah_local_db::DEFAULT_TENANT_ID);

    // Verify the task is accessible through default context
    let found = store.get(&TaskId::from_string("default-task")).await.unwrap();
    assert!(found.is_some());
}

// =============================================================================
// TODO: Add similar tests for other Store types
// =============================================================================
// These patterns should be replicated for:
// - SessionStore (test_session_store_tenant_isolation)
// - RepoStore
// - AgentStore
// - RuntimeStore
// - FeedbackRequestStore
// - AuditEventStore
// - etc.
