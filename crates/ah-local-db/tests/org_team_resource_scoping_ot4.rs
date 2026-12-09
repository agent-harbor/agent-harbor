// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per Logging Guidelines: test code may use print macros for debugging output.
#![allow(clippy::disallowed_methods)]

//! OT4 verification: resource lists + create are scoped to the active team
//! (Org-Team.milestones.org OT4; Organizations-and-Teams.md §Implementation
//! Scope — resource scoping).
//!
//! `test_resource_lists_scoped_to_active_team` — for each team-owned resource
//! (workspace / repository-catalog / repo / session / task):
//!
//! 1. `list` under an active team returns the team's rows PLUS org-level
//!    (`team_id IS NULL`) rows visible to org operators — but NEVER another
//!    team's rows.
//! 2. `create` under an active team stamps that team onto the new row.
//! 3. `list` with no active team (the org-level view) returns every row in the
//!    org — today's behavior is preserved for non-team flows.
//!
//! Runs against the SQLite in-memory store (the `Store` direct path); the
//! PostgreSQL path applies the identical `team_id = ? OR team_id IS NULL`
//! predicate.

use ah_local_db::{
    CreateTaskParams, CreateWorkspaceParams, Database, RepoRecord, RepoStore,
    RepositoryCatalogRecord, RepositoryCatalogStore, SessionRecord, SessionStore, TaskFilter,
    TaskId, TaskStore, TeamId, TenantContext, TenantId, WorkspaceStore,
};
use sqlx::AnyPool;

const ORG: &str = "aaaaaaaa-0000-0000-0000-000000000001";
const TEAM_A: &str = "a1111111-0000-0000-0000-000000000001";
const TEAM_B: &str = "b2222222-0000-0000-0000-000000000002";

async fn seed_org(pool: &AnyPool, id: &str, slug: &str) {
    sqlx::query("INSERT INTO orgs (id, name, slug, status) VALUES (?, ?, ?, 'active')")
        .bind(id)
        .bind(slug)
        .bind(slug)
        .execute(pool)
        .await
        .unwrap();
}

async fn seed_team(pool: &AnyPool, id: &str, org_id: &str, slug: &str) {
    sqlx::query("INSERT INTO teams (id, org_id, name, slug, status) VALUES (?, ?, ?, ?, 'active')")
        .bind(id)
        .bind(org_id)
        .bind(slug)
        .bind(slug)
        .execute(pool)
        .await
        .unwrap();
}

fn tenant() -> TenantContext {
    TenantContext::new(TenantId::new(ORG).unwrap())
}

fn team(id: &str) -> Option<TeamId> {
    Some(TeamId::new(id).unwrap())
}

/// Minimal session record (only the fields the OT4 filter cares about are
/// meaningful; the rest are unset).
fn session_record(id: &str) -> SessionRecord {
    SessionRecord {
        id: id.to_string(),
        task_id: None,
        role: None,
        project_id: None,
        repo_id: None,
        workspace_id: None,
        agent_id: None,
        runtime_id: None,
        multiplexer_kind: None,
        mux_session: None,
        mux_window: None,
        pane_left: None,
        pane_right: None,
        pid_agent: None,
        status: "running".to_string(),
        log_path: None,
        workspace_path: None,
        started_at: "2026-07-23T00:00:00.000Z".to_string(),
        ended_at: None,
        agent_config: None,
        runtime_config: None,
        parent_session_ids: None,
        continues_from: None,
        forked_from_session_id: None,
        forked_from_moment_id: None,
        forked_from_snapshot_id: None,
        agentharborfs_branch_id: None,
        base_snapshot_id: None,
        head_snapshot_id: None,
        starting_point_selection_kind: None,
        starting_point_artifact_identity: None,
        starting_point_fallback_reason: None,
        associated_account: None,
        associated_provider: None,
        account_lineage: Vec::new(),
        effective_allowed_providers: None,
        effective_allowed_accounts: None,
        history_exposed_repositories: Vec::new(),
        priority: Default::default(),
        origin_front_end: Default::default(),
        workspace_facts: None,
        governing_data_sources: Vec::new(),
    }
}

fn repo_record(remote: &str) -> RepoRecord {
    RepoRecord {
        id: 0,
        vcs: "git".to_string(),
        root_path: Some(format!("/repos/{remote}")),
        remote_url: Some(format!("https://example.test/{remote}.git")),
        default_branch: Some("main".to_string()),
        created_at: "2026-07-23T00:00:00.000Z".to_string(),
    }
}

fn catalog_record(id: &str) -> RepositoryCatalogRecord {
    RepositoryCatalogRecord {
        id: id.to_string(),
        name: id.to_string(),
        path: format!("/catalog/{id}"),
        remote_url: None,
        current_branch: Some("main".to_string()),
        vcs_type: "git".to_string(),
        last_accessed: 0,
        state: "healthy".to_string(),
        created_at: 0,
        updated_at: 0,
    }
}

#[tokio::test]
async fn test_resource_lists_scoped_to_active_team() {
    let db = Database::open_in_memory().await.expect("open in-memory sqlite");
    let pool = db.pool();

    seed_org(pool, ORG, "org-a").await;
    seed_team(pool, TEAM_A, ORG, "alpha").await;
    seed_team(pool, TEAM_B, ORG, "bravo").await;

    let tenant = tenant();

    // ------------------------------------------------------------------ tasks
    // Create one row for team A, one for team B, one org-level (no team).
    TaskStore::new(pool, &tenant)
        .with_team(team(TEAM_A))
        .create(&CreateTaskParams {
            id: Some(TaskId("task-a".to_string())),
            prompt: "a".to_string(),
            workspace_path: None,
            created_by_user_id: None,
        })
        .await
        .unwrap();
    TaskStore::new(pool, &tenant)
        .with_team(team(TEAM_B))
        .create(&CreateTaskParams {
            id: Some(TaskId("task-b".to_string())),
            prompt: "b".to_string(),
            workspace_path: None,
            created_by_user_id: None,
        })
        .await
        .unwrap();
    TaskStore::new(pool, &tenant)
        .create(&CreateTaskParams {
            id: Some(TaskId("task-org".to_string())),
            prompt: "org".to_string(),
            workspace_path: None,
            created_by_user_id: None,
        })
        .await
        .unwrap();

    let task_store = TaskStore::new(pool, &tenant);
    assert_eq!(
        task_store.team_scope(&TaskId("task-a".to_string())).await.unwrap(),
        Some(team(TEAM_A)),
        "child-resource creators must recover a team task's authoritative scope"
    );
    assert_eq!(
        task_store.team_scope(&TaskId("task-org".to_string())).await.unwrap(),
        Some(None),
        "an org-level task must remain distinguishable from a missing task"
    );
    assert_eq!(
        task_store.team_scope(&TaskId("task-missing".to_string())).await.unwrap(),
        None,
        "missing tasks must not collapse into org-level ownership"
    );

    // Team A sees its own row + the org-level row, NOT team B's.
    let team_a_tasks: Vec<String> = TaskStore::new(pool, &tenant)
        .with_team(team(TEAM_A))
        .list(&TaskFilter::default())
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.id.0)
        .collect();
    assert!(team_a_tasks.contains(&"task-a".to_string()));
    assert!(team_a_tasks.contains(&"task-org".to_string()));
    assert!(
        !team_a_tasks.contains(&"task-b".to_string()),
        "team A must not see team B's task: {team_a_tasks:?}"
    );

    // The org-level view (no active team) sees everything in the org.
    let all_tasks = TaskStore::new(pool, &tenant).list(&TaskFilter::default()).await.unwrap();
    assert_eq!(
        all_tasks.len(),
        3,
        "org operator sees every task in the org"
    );

    // ------------------------------------------------------------- workspaces
    WorkspaceStore::new(pool, &tenant)
        .with_team(team(TEAM_A))
        .insert(&CreateWorkspaceParams {
            name: "ws-a".to_string(),
            external_id: None,
        })
        .await
        .unwrap();
    WorkspaceStore::new(pool, &tenant)
        .with_team(team(TEAM_B))
        .insert(&CreateWorkspaceParams {
            name: "ws-b".to_string(),
            external_id: None,
        })
        .await
        .unwrap();
    WorkspaceStore::new(pool, &tenant)
        .insert(&CreateWorkspaceParams {
            name: "ws-org".to_string(),
            external_id: None,
        })
        .await
        .unwrap();

    let team_a_ws: Vec<String> = WorkspaceStore::new(pool, &tenant)
        .with_team(team(TEAM_A))
        .list()
        .await
        .unwrap()
        .into_iter()
        .map(|w| w.name)
        .collect();
    assert!(team_a_ws.contains(&"ws-a".to_string()));
    assert!(team_a_ws.contains(&"ws-org".to_string()));
    assert!(
        !team_a_ws.contains(&"ws-b".to_string()),
        "team A must not see team B's workspace: {team_a_ws:?}"
    );
    assert_eq!(
        WorkspaceStore::new(pool, &tenant).list().await.unwrap().len(),
        3,
        "org operator sees every workspace"
    );

    // -------------------------------------------------------------- repos
    RepoStore::new(pool, &tenant)
        .with_team(team(TEAM_A))
        .insert(&repo_record("r-a"))
        .await
        .unwrap();
    RepoStore::new(pool, &tenant)
        .with_team(team(TEAM_B))
        .insert(&repo_record("r-b"))
        .await
        .unwrap();
    RepoStore::new(pool, &tenant).insert(&repo_record("r-org")).await.unwrap();

    let team_a_repos = RepoStore::new(pool, &tenant).with_team(team(TEAM_A)).list().await.unwrap();
    assert_eq!(
        team_a_repos.len(),
        2,
        "team A sees its repo + the org-level repo, not team B's: {team_a_repos:?}"
    );
    assert_eq!(
        RepoStore::new(pool, &tenant).list().await.unwrap().len(),
        3,
        "org operator sees every repo"
    );

    // -------------------------------------------------- repository catalog
    RepositoryCatalogStore::new(pool, &tenant)
        .with_team(team(TEAM_A))
        .insert(&catalog_record("cat-a"))
        .await
        .unwrap();
    RepositoryCatalogStore::new(pool, &tenant)
        .with_team(team(TEAM_B))
        .insert(&catalog_record("cat-b"))
        .await
        .unwrap();
    RepositoryCatalogStore::new(pool, &tenant)
        .insert(&catalog_record("cat-org"))
        .await
        .unwrap();

    let team_a_cat: Vec<String> = RepositoryCatalogStore::new(pool, &tenant)
        .with_team(team(TEAM_A))
        .list()
        .await
        .unwrap()
        .into_iter()
        .map(|c| c.id)
        .collect();
    assert!(team_a_cat.contains(&"cat-a".to_string()));
    assert!(team_a_cat.contains(&"cat-org".to_string()));
    assert!(
        !team_a_cat.contains(&"cat-b".to_string()),
        "team A must not see team B's catalog entry: {team_a_cat:?}"
    );
    assert_eq!(
        RepositoryCatalogStore::new(pool, &tenant).list().await.unwrap().len(),
        3,
        "org operator sees every catalog entry"
    );

    // ------------------------------------------------------------- sessions
    SessionStore::new(pool, &tenant)
        .with_team(team(TEAM_A))
        .insert(&session_record("sess-a"))
        .await
        .unwrap();
    SessionStore::new(pool, &tenant)
        .with_team(team(TEAM_B))
        .insert(&session_record("sess-b"))
        .await
        .unwrap();
    SessionStore::new(pool, &tenant)
        .insert(&session_record("sess-org"))
        .await
        .unwrap();

    let team_a_sessions: Vec<String> = SessionStore::new(pool, &tenant)
        .with_team(team(TEAM_A))
        .list()
        .await
        .unwrap()
        .into_iter()
        .map(|s| s.id)
        .collect();
    assert!(team_a_sessions.contains(&"sess-a".to_string()));
    assert!(team_a_sessions.contains(&"sess-org".to_string()));
    assert!(
        !team_a_sessions.contains(&"sess-b".to_string()),
        "team A must not see team B's session: {team_a_sessions:?}"
    );
    assert_eq!(
        SessionStore::new(pool, &tenant).list().await.unwrap().len(),
        3,
        "org operator sees every session"
    );

    // The active team is stamped on create: team B's session carries TEAM_B.
    let owning_team = SessionStore::team_id_for_session(pool, "sess-b").await.unwrap();
    assert_eq!(
        owning_team.as_deref(),
        Some(TEAM_B),
        "create stamps the active team onto the new row"
    );
    // The org-level session has no team stamp.
    assert_eq!(
        SessionStore::team_id_for_session(pool, "sess-org").await.unwrap(),
        None,
        "no active team ⇒ org-level (team_id NULL)"
    );
}
