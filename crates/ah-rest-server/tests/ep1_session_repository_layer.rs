// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Enabled-Practices **EP1**: a session's configuration resolution selects the
//! **database repository layer** of the repository its task runs in, so a
//! repository-scope enablement reaches the session
//! (`specs/Configuration.md` §"Database layers";
//! `specs/Enabled-Practices.md` §"Where the WebUI writes").
//!
//! - [`test_task_repository_reaches_session_configuration`] goes through the
//!   production task-creation handler: a task whose `workspace_path` is a
//!   catalog repository's root records that repository on its session, and
//!   `GET /api/v1/sessions/{id}/configuration` answers the repository-scope
//!   value with its `db-repo` origin; a task outside every catalog repository
//!   resolves no repository layer.
//! - [`test_session_scope_selects_the_repository_layer_on_both_engines`] runs
//!   the same resolution (`session_config_scope` → `DbLayerSelectors::for_session`
//!   → `resolve_database_configuration`) over a SQLite file and over the
//!   ephemeral PostgreSQL the `just test-*` recipes provide (`DATABASE_URL`).
//!
//! # Mocks
//!
//! The first test's server runs on `MockServerDependencies`: the mock session
//! store and task controller keep a created session from launching an agent,
//! which this test does not need — task creation, the session row and session
//! resolution all run in the production handlers over the real (in-memory
//! SQLite) database. The second test uses no mock; on PostgreSQL it connects as
//! the ephemeral cluster's superuser, for which the org-context provider a
//! hosted server signs with has nothing to establish
//! ([`SuperuserOrgContext`]).

#[path = "common/failure_log.rs"]
mod failure_log;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::{
    ConfigFragmentsStore, Database, FragmentScope, NewConfigFragment, PoolConfig, PostgresConfig,
    RepoRecord, RepoStore, SessionRecord, SslMode, TenantContext,
};
use ah_rest_api_contract::{
    CreateTaskRequest, CreateTaskResponse, ExtensionOptionsScope, ExtensionsWithEntry,
    OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType, SessionConfiguration,
    SetExtensionDefaultsRequest,
};
use ah_rest_server::state::AppState;
use ah_rest_server::{Server, ServerConfig, mock_dependencies::MockServerDependencies};
use failure_log::FailureLog;
use reqwest::Client;

async fn spawn_mock_server() -> (String, AppState) {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("test bind addr"),
        enable_cors: true,
        ..Default::default()
    };
    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let state = deps.into_state();
    let state_for_test = state.clone();
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind server");
    let base_url = format!("http://{}", bound.local_addr());
    tokio::spawn(async move {
        bound.serve().await.expect("server run");
    });
    let healthz = format!("{base_url}/api/v1/healthz");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(resp) = Client::new().get(&healthz).send().await {
            if resp.status().is_success() {
                break;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "server never became healthy"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    (base_url, state_for_test)
}

fn task_request(workspace_path: &str) -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: Some("project-ep1".into()),
        prompt: "ep1 repository layer".to_string(),
        repo: RepoConfig {
            mode: RepoMode::None,
            url: None,
            branch: None,
            commit: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Disabled,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: Some(workspace_path.to_string()),
        working_copy_mode: None,
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "sonnet".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: Some("Claude".to_string()),
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        extensions: None,
        manager: None,
        labels: HashMap::new(),
        webhooks: Vec::new(),
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
        origin: None,
        sub_session_launch: None,
        priority: None,
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    }
}

fn repo_record(root: &std::path::Path) -> RepoRecord {
    RepoRecord {
        id: 0,
        vcs: "git".to_string(),
        root_path: Some(root.to_string_lossy().to_string()),
        remote_url: Some("https://git.example.invalid/ep1/app.git".to_string()),
        default_branch: Some("main".to_string()),
        created_at: chrono::Utc::now().to_rfc3339(),
    }
}

/// A task in a catalog repository resolves that repository's DB repo layer;
/// a task outside every catalog repository resolves none.
///
/// Vacuity guard: the repository-scope value is stored under the repository's
/// id, and the session row records that id.
#[tokio::test]
async fn test_task_repository_reaches_session_configuration() {
    let mut log = FailureLog::new("ep1-session-repository-layer", "http");
    let (base_url, state) = spawn_mock_server().await;
    let root = tempfile::tempdir().expect("repository root");
    let elsewhere = tempfile::tempdir().expect("an unregistered directory");
    let tenant = TenantContext::default();
    let repo_id = RepoStore::for_database(state.db.as_ref(), &tenant)
        .insert(&repo_record(root.path()))
        .await
        .expect("register the repository");

    let client = Client::new();
    let response = client
        .put(format!("{base_url}/api/v1/extensions/defaults"))
        .json(&SetExtensionDefaultsRequest {
            scope: ExtensionOptionsScope::Repo,
            workspace_id: None,
            repo_id: Some(repo_id),
            add: vec![ExtensionsWithEntry {
                name: "ep1-repo-practice".to_string(),
                version: None,
                options: None,
            }],
            remove: Vec::new(),
        })
        .send()
        .await
        .expect("PUT extras defaults");
    assert!(response.status().is_success(), "{}", response.status());
    let stored: Vec<(String, String)> = sqlx::query_as(
        "SELECT scope_key, fragment_name FROM config_fragments WHERE scope = 'repo'",
    )
    .fetch_all(state.db.pool())
    .await
    .expect("stored repository values");
    log.record(format_args!("stored: {stored:?}"));
    assert_eq!(
        stored,
        vec![(repo_id.to_string(), "extensions".to_string())],
        "vacuity"
    );

    let create = |path: String| {
        let client = client.clone();
        let base_url = base_url.clone();
        async move {
            let created: CreateTaskResponse = client
                .post(format!("{base_url}/api/v1/tasks"))
                .json(&task_request(&path))
                .send()
                .await
                .expect("create task")
                .json()
                .await
                .expect("create task JSON");
            created.session_ids.first().cloned().expect("a session")
        }
    };
    let configuration = |session: String| {
        let client = client.clone();
        let base_url = base_url.clone();
        async move {
            let response = client
                .get(format!(
                    "{base_url}/api/v1/sessions/{session}/configuration"
                ))
                .send()
                .await
                .expect("GET session configuration");
            assert!(response.status().is_success(), "{}", response.status());
            response.json::<SessionConfiguration>().await.expect("configuration JSON")
        }
    };

    let in_repo = create(root.path().to_string_lossy().to_string()).await;
    let recorded: Option<i64> = sqlx::query_scalar("SELECT repo_id FROM sessions WHERE id = ?")
        .bind(&in_repo)
        .fetch_one(state.db.pool())
        .await
        .expect("read the session row");
    assert_eq!(
        recorded,
        Some(repo_id),
        "the session records its repository"
    );
    let resolved = configuration(in_repo).await;
    log.record(format_args!("in-repo configuration: {resolved:?}"));
    assert_eq!(
        resolved.document.pointer("/extensions/ep1-repo-practice/enabled"),
        Some(&serde_json::Value::Bool(true)),
        "the repository-scope enablement reaches the session"
    );
    assert_eq!(
        resolved.origins.get("extensions.ep1-repo-practice.enabled").map(String::as_str),
        Some("db-repo")
    );

    let outside = create(elsewhere.path().to_string_lossy().to_string()).await;
    let recorded: Option<i64> = sqlx::query_scalar("SELECT repo_id FROM sessions WHERE id = ?")
        .bind(&outside)
        .fetch_one(state.db.pool())
        .await
        .expect("read the session row");
    assert_eq!(recorded, None);
    let resolved = configuration(outside).await;
    assert_eq!(
        resolved.document.pointer("/extensions/ep1-repo-practice"),
        None
    );
}

/// The ephemeral cluster's superuser has no row-level security to establish an
/// org context for (see the module documentation).
#[derive(Debug)]
struct SuperuserOrgContext;

#[async_trait::async_trait]
impl ah_local_db::TenantTransactionContext for SuperuserOrgContext {
    async fn establish(
        &self,
        _tx: &mut sqlx::Transaction<'_, sqlx::Any>,
        _org_id: &str,
    ) -> Result<(), sqlx::Error> {
        Ok(())
    }
}

/// `session_config_scope` reads the session's repository and
/// `DbLayerSelectors::for_session` selects its DB repo layer, on SQLite and
/// on PostgreSQL; a session without a repository selects none.
#[tokio::test]
async fn test_session_scope_selects_the_repository_layer_on_both_engines() {
    let mut log = FailureLog::new("ep1-session-repository-layer", "engines");
    let dir = tempfile::tempdir().expect("tempdir");
    let sqlite = Database::open_sqlite_path(&dir.path().join("ep1.sqlite"), &PoolConfig::default())
        .await
        .expect("open SQLite");
    check_engine(&mut log, "sqlite", Arc::new(sqlite)).await;

    let url = std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name the ephemeral PostgreSQL the `just test-*` recipes provide; \
         refusing a vacuous pass",
    );
    assert!(
        url.starts_with("postgres"),
        "DATABASE_URL must be PostgreSQL: {url}"
    );
    let config = PostgresConfig {
        pool: PoolConfig {
            min_connections: 1,
            max_connections: 4,
            connect_timeout: 10,
            ..Default::default()
        },
        ssl_mode: SslMode::Prefer,
        require_ssl: false,
        ..Default::default()
    };
    let postgres = Database::open_postgres(&url, &config)
        .await
        .expect("postgres opens and migrates")
        .with_tenant_transaction_context(Arc::new(SuperuserOrgContext));
    check_engine(&mut log, "postgres", Arc::new(postgres)).await;
}

async fn check_engine(log: &mut FailureLog, backend: &str, db: Arc<Database>) {
    // The default organization: it exists on both engines (PostgreSQL keys
    // `repos.org_id` to `orgs`); the repository and sessions are fresh.
    let org = ah_local_db::DEFAULT_TENANT_ID.to_string();
    let tenant = TenantContext::default();
    let root = tempfile::tempdir().expect("repository root");
    let repo_id = RepoStore::for_database(db.as_ref(), &tenant)
        .insert(&repo_record(root.path()))
        .await
        .expect("register the repository");
    let sessions = ah_local_db::SessionStore::for_database(db.as_ref(), &tenant);
    let mut in_repo = SessionRecord::new(
        format!("ep1-in-repo-{}", uuid::Uuid::new_v4().simple()),
        "queued",
        "2026-10-17T00:00:00Z",
    );
    in_repo.repo_id = Some(repo_id);
    sessions.insert(&in_repo).await.expect("insert the in-repository session");
    let unbound = SessionRecord::new(
        format!("ep1-unbound-{}", uuid::Uuid::new_v4().simple()),
        "queued",
        "2026-10-17T00:00:00Z",
    );
    sessions.insert(&unbound).await.expect("insert the unbound session");
    ConfigFragmentsStore::for_database(db.as_ref())
        .upsert_fragment(
            &org,
            &NewConfigFragment {
                scope: FragmentScope::Repo,
                scope_key: repo_id.to_string(),
                fragment_name: "extensions".to_string(),
                document: serde_json::json!({ "extensions": { "ep1-repo-practice": { "enabled": true } } }),
                enforced: Vec::new(),
                updated_by: None,
            },
        )
        .await
        .expect("store the repository-scope value");

    let scope = ah_rest_server::config::session_config_scope(db.as_ref(), &org, &in_repo.id)
        .await
        .expect("read the session's scope")
        .expect("the session exists");
    log.record(format_args!("{backend} scope: {scope:?}"));
    assert_eq!(scope.repo_key, Some(repo_id.to_string()), "{backend}");
    let resolved = ah_rest_server::config::resolve_database_configuration(
        db.as_ref(),
        &ah_rest_server::config::DbLayerSelectors::for_session(&scope),
    )
    .await
    .expect("resolve");
    assert_eq!(
        resolved.provenance.winner.get("extensions.ep1-repo-practice.enabled"),
        Some(&config_core::Scope::DbRepo),
        "{backend}"
    );

    let scope = ah_rest_server::config::session_config_scope(db.as_ref(), &org, &unbound.id)
        .await
        .expect("read the session's scope")
        .expect("the session exists");
    assert_eq!(scope.repo_key, None, "{backend}");
    let resolved = ah_rest_server::config::resolve_database_configuration(
        db.as_ref(),
        &ah_rest_server::config::DbLayerSelectors::for_session(&scope),
    )
    .await
    .expect("resolve");
    assert!(
        resolved.json.pointer("/extensions/ep1-repo-practice").is_none(),
        "{backend}"
    );
}
