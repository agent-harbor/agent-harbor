// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Spend admission serialized by the database across server processes
//! (`specs/Task-Orchestration-SDK.md` § "Spend budget",
//! `specs/Spend-Circuit-Breakers.md` § "Boundary 2", Spend-Circuit-Breakers
//! M9).
//!
//! Two real servers (`DefaultServerDependencies`, read-only so no executor
//! picks a session up, and `Server::with_state`) run over ONE PostgreSQL
//! database in the hub's single-owner mode: a fresh database owned by a fresh
//! ordinary role, created on the cluster of `scripts/with-ephemeral-postgres.sh`
//! (`DATABASE_URL`, mandatory: its absence fails the test rather than passing
//! half of it). Each server keeps its own in-process admission locks (they are
//! per database handle), so nothing in the process serializes the two, as
//! nothing would serialize two processes: only the database can.
//!
//! Two `spawnSession` requests, one to each server, race against a ceiling
//! with room for exactly one reservation. Each race runs twice over:
//!
//! * released together by a barrier, three rounds, as the requests of two
//!   callers meet in production;
//! * with the test itself holding the admission lock's advisory key, so the
//!   race is decided by the lock alone: the test waits until PostgreSQL shows
//!   both requests waiting on that key (the vacuity guard: both requests
//!   reached admission, concurrently, and neither has read anything yet), then
//!   releases it.
//!
//! The ceiling is the task's own (two spawns into one task), then the
//! organization's daily cap (one spawn into each of two tasks). The control is
//! a ceiling with room for two, which admits both.
//!
//! SQLite serves one server process (`specs/Durable-Execution-State-and-HA.md`
//! § 9), whose in-process lock serializes it; `sdk_budget.rs` races spawns
//! there (`two_concurrent_spawns_against_room_for_one_admit_exactly_one`,
//! `test_manager_dispatch_enforces_department_and_role_caps_with_reservations`).
//!
//! No provider is reached and no agent is mocked: sessions are driven by
//! pushing the status events a real executor pushes, as `sdk_budget.rs` does.
//! Nothing is faked.

use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::{ConfigFragmentsStore, Database, FragmentScope, NewConfigFragment};
use ah_rest_api_contract::{
    BudgetUnit, CreateTaskRequest, CreateTaskResponse, OutputConfig, RepoConfig, RepoMode,
    RuntimeConfig, RuntimeType, SessionEvent, SessionStatus, TaskBudget,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{
    Server, ServerConfig, budget, dependencies::DefaultServerDependencies, models::SessionStore,
    sdk_auth::SdkTokenIssuer,
};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::task::JoinHandle;

/// The role every racing spawn asks for, and its token reservation.
const ROLE: &str = "reviewer";

fn estimate() -> f64 {
    budget::role_estimate_tokens(ROLE)
}

// ---------------------------------------------------------------------------
// The shared PostgreSQL database

/// A hub database on PostgreSQL as the open server runs on it (single-owner
/// mode): a fresh database owned by a fresh ordinary role
/// (`NOSUPERUSER NOBYPASSRLS`), so nothing another test writes into the
/// cluster's default organization can reach this one's caps or reservations.
struct OwnedPostgres {
    name: String,
    /// The URL the servers and the test connect with, as the owner role.
    url: String,
}

impl OwnedPostgres {
    fn admin_url() -> String {
        let url = std::env::var("DATABASE_URL").expect(
            "DATABASE_URL must name the ephemeral PostgreSQL the test recipes provide; \
             refusing a vacuous pass",
        );
        assert!(
            url.starts_with("postgres"),
            "DATABASE_URL must be PostgreSQL, got {url}"
        );
        url
    }

    async fn connect(url: &str, connections: u32) -> sqlx::AnyPool {
        sqlx::any::install_default_drivers();
        sqlx::any::AnyPoolOptions::new()
            .max_connections(connections)
            .acquire_timeout(Duration::from_secs(20))
            .connect(url)
            .await
            .unwrap_or_else(|error| panic!("connect to {url}: {error}"))
    }

    async fn create() -> Self {
        let admin_url = Self::admin_url();
        let name = format!("m9_{}", uuid::Uuid::new_v4().simple());
        let admin = Self::connect(&admin_url, 1).await;
        for statement in [
            format!("CREATE ROLE {name} LOGIN NOSUPERUSER NOBYPASSRLS"),
            format!("CREATE DATABASE {name} OWNER {name}"),
        ] {
            sqlx::query(&statement).execute(&admin).await.expect(&statement);
        }
        admin.close().await;
        let authority = admin_url
            .split_once("://")
            .and_then(|(_, rest)| rest.split_once('@'))
            .and_then(|(_, rest)| rest.split_once('/'))
            .map(|(authority, _)| authority.to_string())
            .expect("DATABASE_URL has the shape postgres://user@host:port/db");
        Self {
            url: format!("postgres://{name}@{authority}/{name}"),
            name,
        }
    }

    async fn drop_it(&self) {
        let admin = Self::connect(&Self::admin_url(), 1).await;
        let _ = sqlx::query(&format!(
            "DROP DATABASE IF EXISTS {} WITH (FORCE)",
            self.name
        ))
        .execute(&admin)
        .await;
        let _ = sqlx::query(&format!("DROP ROLE IF EXISTS {}", self.name)).execute(&admin).await;
        admin.close().await;
    }
}

// ---------------------------------------------------------------------------
// Servers

struct RunningServer {
    base_url: String,
    sdk_issuer: Arc<SdkTokenIssuer>,
    session_store: Arc<dyn SessionStore>,
    db: Arc<Database>,
    handle: JoinHandle<()>,
}

impl RunningServer {
    /// A server over the PostgreSQL database at `url`, with its per-host state
    /// (the SQLite file the single-owner mode keeps the notification inbox in)
    /// and recordings under `dir`.
    async fn start(url: &str, dir: &Path) -> Self {
        std::fs::create_dir_all(dir).expect("server dir");
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
            recordings_dir: Some(dir.join("recordings")),
            enable_cors: true,
            ..ServerConfig::default()
        }
        .with_single_owner_postgres(url)
        .expect("single-owner PostgreSQL configuration");
        let per_host = dir.join("per-host.sqlite").to_string_lossy().to_string();
        let deps = DefaultServerDependencies::new_read_only_single_owner_postgres(
            config.clone(),
            per_host,
        )
        .await
        .expect("server dependencies over the shared PostgreSQL database");
        let (state, _abort_handles) = deps.into_state_with_abort_handles();
        let sdk_issuer = Arc::clone(&state.sdk_tokens);
        let session_store = Arc::clone(&state.session_store);
        let db = Arc::clone(&state.db);
        let server = Box::pin(Server::with_state(config, state)).await.expect("server");
        let bound = server.bind().await.expect("bind");
        let base_url = format!("http://{}", bound.local_addr());
        let handle = tokio::spawn(async move {
            bound.serve().await.expect("server should run");
        });
        let http = Client::new();
        let healthz = format!("{base_url}/api/v1/healthz");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            if let Ok(response) = http.get(&healthz).send().await {
                if response.status().is_success() {
                    break;
                }
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "server did not become healthy at {healthz}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Self {
            base_url,
            sdk_issuer,
            session_store,
            db,
            handle,
        }
    }

    fn api_url(&self, path: &str) -> String {
        format!("{}/api/v1{path}", self.base_url)
    }

    fn manager_token(&self, task_id: &str) -> String {
        self.sdk_issuer.mint_manager_token(task_id).expect("mint manager token")
    }

    /// Create a task whose token ceiling is `ceiling` (uncapped for `None`),
    /// and settle its startup session, which the read-only server never runs
    /// and which would otherwise hold its whole reservation.
    async fn create_task(&self, workspace: &Path, ceiling: Option<f64>) -> String {
        std::fs::create_dir_all(workspace).expect("workspace");
        let client = RestClient::from_url(&self.base_url, AuthConfig::default()).expect("client");
        let created: CreateTaskResponse = client
            .create_task(&task_request(workspace, ceiling))
            .await
            .expect("create task");
        self.end_all_sessions(&created.task_id).await;
        created.task_id
    }

    /// The task's sessions as `(id, role)`, read through this server.
    async fn sessions(&self, task_id: &str) -> Vec<(String, String)> {
        let sessions: Value = Client::new()
            .get(self.api_url(&format!("/tasks/{task_id}/sessions")))
            .send()
            .await
            .expect("list sessions")
            .json()
            .await
            .expect("sessions body");
        sessions["sessions"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .map(|session| {
                (
                    session["id"].as_str().unwrap_or_default().to_string(),
                    session["role"].as_str().unwrap_or_default().to_string(),
                )
            })
            .collect()
    }

    /// The task's sessions of [`ROLE`].
    async fn spawned(&self, task_id: &str) -> Vec<String> {
        self.sessions(task_id)
            .await
            .into_iter()
            .filter(|(_, role)| role == ROLE)
            .map(|(id, _)| id)
            .collect()
    }

    /// Finish every session of the task, as its executor would: none of them
    /// holds a reservation afterwards.
    async fn end_all_sessions(&self, task_id: &str) {
        for (session_id, _) in self.sessions(task_id).await {
            self.session_store
                .add_session_event(
                    &session_id,
                    SessionEvent::status(
                        SessionStatus::Completed,
                        chrono::Utc::now().timestamp_millis() as u64,
                    ),
                )
                .await
                .expect("push terminal session status");
        }
    }

    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

fn task_request(workspace: &Path, ceiling: Option<f64>) -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: ceiling.map(|total| TaskBudget {
            unit: BudgetUnit::Tokens,
            total,
        }),
        org_id: None,
        project_id: None,
        prompt: "a campaign two servers admit work into".to_string(),
        repo: RepoConfig {
            mode: RepoMode::None,
            url: None,
            branch: None,
            commit: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: Some(workspace.to_string_lossy().to_string()),
        working_copy_mode: Some("in_place".to_string()),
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
            display_name: Some("Claude Sonnet".to_string()),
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

/// Replace the organization database layer's spend caps with `document`. Every
/// server reads the layer at each admission.
async fn install_org_caps(db: &Database, document: Value) {
    let org = ah_local_db::TenantContext::default().org_id().as_str().to_string();
    ConfigFragmentsStore::for_database(db)
        .upsert_fragment(
            &org,
            &NewConfigFragment {
                scope: FragmentScope::Org,
                scope_key: String::new(),
                fragment_name: "m9-caps".to_string(),
                document,
                enforced: Vec::new(),
                updated_by: None,
            },
        )
        .await
        .expect("install the organization's caps");
}

// ---------------------------------------------------------------------------
// The race

/// One spawn of a race: which server receives it, for which task, with which
/// token.
struct Spawn<'a> {
    server: &'a RunningServer,
    task_id: String,
    token: String,
}

/// What a racing spawn answered, and when it was in flight.
#[derive(Debug)]
struct Answer {
    status: StatusCode,
    body: Value,
    sent: tokio::time::Instant,
    answered: tokio::time::Instant,
}

/// The waiters PostgreSQL shows on the advisory key of lock `name`: backends
/// whose `pg_advisory_xact_lock` on it is not granted yet. The key is
/// `hashtextextended(name, 0)`, which `pg_locks` shows split into its high
/// (`classid`) and low (`objid`) 32 bits with `objsubid` 1.
async fn waiters_on(pool: &sqlx::AnyPool, name: &str) -> i64 {
    sqlx::query_scalar::<sqlx::Any, i64>(
        "SELECT COUNT(*) FROM pg_catalog.pg_locks l, \
         (SELECT pg_catalog.hashtextextended($1, 0) AS k) key \
         WHERE l.locktype = 'advisory' AND NOT l.granted AND l.objsubid = 1 \
         AND l.database = (SELECT oid FROM pg_catalog.pg_database \
                           WHERE datname = pg_catalog.current_database()) \
         AND l.classid::bigint = ((key.k >> 32) & 4294967295) \
         AND l.objid::bigint = (key.k & 4294967295)",
    )
    .bind(name)
    .fetch_one(pool)
    .await
    .expect("read pg_locks")
}

/// Race `spawns`, released together by a barrier.
///
/// With `hold`, the test first takes the advisory key of lock `hold` itself
/// (a session-level lock on a connection of its own, which conflicts with the
/// servers' transaction-level locks on the same key), sends both spawns, waits
/// until PostgreSQL shows both waiting on that key, and only then releases it.
async fn race(spawns: [Spawn<'_>; 2], pool: &sqlx::AnyPool, hold: Option<&str>) -> Vec<Answer> {
    let mut holder = match hold {
        Some(name) => {
            let mut connection = pool.acquire().await.expect("a connection for the lock holder");
            sqlx::query("SELECT pg_catalog.pg_advisory_lock(pg_catalog.hashtextextended($1, 0))")
                .bind(name)
                .execute(&mut *connection)
                .await
                .expect("the test takes the admission lock");
            Some((name, connection))
        }
        None => None,
    };
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let racers: Vec<JoinHandle<Answer>> = spawns
        .iter()
        .enumerate()
        .map(|(index, spawn)| {
            let url = spawn.server.api_url(&format!("/tasks/{}/sub-sessions", spawn.task_id));
            let token = spawn.token.clone();
            let barrier = Arc::clone(&barrier);
            tokio::spawn(async move {
                let client = Client::new();
                barrier.wait().await;
                let sent = tokio::time::Instant::now();
                let response = client
                    .post(url)
                    .header("Authorization", format!("AhSdkToken {token}"))
                    .json(&json!({ "role": ROLE, "prompt": format!("Review the diff ({index}).") }))
                    .send()
                    .await
                    .expect("the spawn request reaches its server");
                let status = response.status();
                let body: Value = response.json().await.unwrap_or(Value::Null);
                Answer {
                    status,
                    body,
                    sent,
                    answered: tokio::time::Instant::now(),
                }
            })
        })
        .collect();
    if let Some((name, connection)) = holder.as_mut() {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            let waiting = waiters_on(pool, name).await;
            if waiting == 2 {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                let _ = sqlx::query(
                    "SELECT pg_catalog.pg_advisory_unlock(pg_catalog.hashtextextended($1, 0))",
                )
                .bind(*name)
                .execute(&mut **connection)
                .await;
                panic!(
                    "both spawns must reach admission and wait on the lock {name} while the test \
                     holds it; {waiting} did"
                );
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        sqlx::query("SELECT pg_catalog.pg_advisory_unlock(pg_catalog.hashtextextended($1, 0))")
            .bind(*name)
            .execute(&mut **connection)
            .await
            .expect("the test releases the admission lock");
    }
    let mut answers = Vec::with_capacity(2);
    for racer in racers {
        answers.push(racer.await.expect("racer"));
    }
    answers
}

/// Both requests were in flight at once: each was sent before the other was
/// answered.
fn assert_concurrent(answers: &[Answer], what: &str) {
    assert!(
        answers[0].sent < answers[1].answered && answers[1].sent < answers[0].answered,
        "{what}: the two spawns must be in flight at the same time: {answers:?}"
    );
}

/// Exactly one spawn was admitted (`201`) and the other refused with `429
/// budget_exhausted`, the admitted sibling's reservation counted; the refusal
/// is returned.
fn one_admitted(answers: &[Answer], what: &str) -> Value {
    let admitted = answers.iter().filter(|a| a.status == StatusCode::CREATED).count();
    let refused: Vec<&Answer> =
        answers.iter().filter(|a| a.status == StatusCode::TOO_MANY_REQUESTS).collect();
    assert_eq!(
        (admitted, refused.len()),
        (1, 1),
        "{what}: a ceiling with room for one reservation admits exactly one spawn and refuses \
         the other: {answers:?}"
    );
    let refusal = refused[0].body.clone();
    assert_eq!(refusal["error"], "budget_exhausted", "{what}: {refusal}");
    assert_eq!(
        refusal["reserved"].as_f64(),
        Some(estimate()),
        "{what}: the admitted sibling's reservation is counted, whichever server admitted it: \
         {refusal}"
    );
    assert_eq!(
        refusal["available"].as_f64(),
        Some(estimate() / 2.0),
        "{what}: {refusal}"
    );
    assert_eq!(
        refusal["required"].as_f64(),
        Some(estimate()),
        "{what}: {refusal}"
    );
    refusal
}

fn all_admitted(answers: &[Answer], what: &str) {
    assert!(
        answers.iter().all(|a| a.status == StatusCode::CREATED),
        "{what}: a ceiling with room for two reservations admits both spawns: {answers:?}"
    );
}

// ---------------------------------------------------------------------------
// The test

/// Two servers over one PostgreSQL database admit exactly one of two
/// concurrent spawns against a ceiling with room for one, the task's own and
/// then the organization's, and both against a ceiling with room for two.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_two_server_processes_admit_one_session_against_a_ceiling_with_room_for_one() {
    let postgres = OwnedPostgres::create().await;
    let temp = tempfile::tempdir().expect("temp dir");
    // Started one after the other: each migrates the database as it opens it.
    let first = Box::pin(RunningServer::start(&postgres.url, &temp.path().join("a"))).await;
    let second = Box::pin(RunningServer::start(&postgres.url, &temp.path().join("b"))).await;
    let pool = OwnedPostgres::connect(&postgres.url, 3).await;
    let org = ah_local_db::TenantContext::default().org_id().as_str().to_string();
    let workspace = temp.path().join("workspace");
    let mut tasks: Vec<String> = Vec::new();

    // 1. The task's own ceiling, room for one reviewer: two spawns into one
    //    task, one through each server.
    for round in 0..4 {
        let hold = round == 3;
        let task_id = first.create_task(&workspace, Some(estimate() * 1.5)).await;
        tasks.push(task_id.clone());
        let lock = ah_local_db::spend_admission_lock::task_lock_name(&org, &task_id);
        let answers = race(
            [
                Spawn {
                    server: &first,
                    task_id: task_id.clone(),
                    token: first.manager_token(&task_id),
                },
                Spawn {
                    server: &second,
                    task_id: task_id.clone(),
                    token: second.manager_token(&task_id),
                },
            ],
            &pool,
            hold.then_some(lock.as_str()),
        )
        .await;
        let what = format!("task ceiling, round {round} (lock held by the test: {hold})");
        assert_concurrent(&answers, &what);
        let refusal = one_admitted(&answers, &what);
        assert!(
            refusal.get("scope").is_none(),
            "{what}: the task's own ceiling refuses, not a hierarchical cap: {refusal}"
        );
        // One session exists, and both servers see it.
        for server in [&first, &second] {
            assert_eq!(
                server.spawned(&task_id).await.len(),
                1,
                "{what}: exactly one reviewer session exists"
            );
        }
    }

    // Control: room for two reviewers admits both.
    let task_id = first.create_task(&workspace, Some(estimate() * 2.5)).await;
    tasks.push(task_id.clone());
    let lock = ah_local_db::spend_admission_lock::task_lock_name(&org, &task_id);
    let answers = race(
        [
            Spawn {
                server: &first,
                task_id: task_id.clone(),
                token: first.manager_token(&task_id),
            },
            Spawn {
                server: &second,
                task_id: task_id.clone(),
                token: second.manager_token(&task_id),
            },
        ],
        &pool,
        Some(&lock),
    )
    .await;
    all_admitted(&answers, "task ceiling with room for two");
    assert_eq!(first.spawned(&task_id).await.len(), 2);

    // 2. The organization's daily cap, room for one reviewer: one spawn into
    //    each of two uncapped tasks of the organization, one through each
    //    server. Every earlier session is finished first, so none holds a
    //    reservation against the organization.
    for task_id in &tasks {
        first.end_all_sessions(task_id).await;
    }
    install_org_caps(
        &first.db,
        json!({ "spend": { "daily_tokens": (estimate() * 1.5) as u64 } }),
    )
    .await;
    let org_lock = ah_local_db::spend_admission_lock::org_lock_name(&org);
    for round in 0..4 {
        let hold = round == 3;
        let one = first.create_task(&workspace, None).await;
        let other = first.create_task(&workspace, None).await;
        let answers = race(
            [
                Spawn {
                    server: &first,
                    task_id: one.clone(),
                    token: first.manager_token(&one),
                },
                Spawn {
                    server: &second,
                    task_id: other.clone(),
                    token: second.manager_token(&other),
                },
            ],
            &pool,
            hold.then_some(org_lock.as_str()),
        )
        .await;
        let what = format!("organization cap, round {round} (lock held by the test: {hold})");
        assert_concurrent(&answers, &what);
        let refusal = one_admitted(&answers, &what);
        assert_eq!(refusal["scope"], "org", "{what}: {refusal}");
        assert_eq!(refusal["window"], "daily", "{what}: {refusal}");
        let sessions = second.spawned(&one).await.len() + second.spawned(&other).await.len();
        assert_eq!(
            sessions, 1,
            "{what}: exactly one reviewer session exists across the two tasks"
        );
        // The admitted session finishes, so the next round starts with the
        // organization's cap free again.
        first.end_all_sessions(&one).await;
        first.end_all_sessions(&other).await;
    }

    // Control: room for two reviewers admits both.
    install_org_caps(
        &first.db,
        json!({ "spend": { "daily_tokens": (estimate() * 2.5) as u64 } }),
    )
    .await;
    let one = first.create_task(&workspace, None).await;
    let other = first.create_task(&workspace, None).await;
    let answers = race(
        [
            Spawn {
                server: &first,
                task_id: one.clone(),
                token: first.manager_token(&one),
            },
            Spawn {
                server: &second,
                task_id: other.clone(),
                token: second.manager_token(&other),
            },
        ],
        &pool,
        Some(&org_lock),
    )
    .await;
    all_admitted(&answers, "organization cap with room for two");

    pool.close().await;
    first.stop().await;
    second.stop().await;
    postgres.drop_it().await;
}
