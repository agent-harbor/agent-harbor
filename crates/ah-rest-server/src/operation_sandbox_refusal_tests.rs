// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An operation whose task names a sandbox setting the operation's launcher
//! is not given is refused by that setting's name before its program starts,
//! whichever way the operation came to be: one test for each way in. The
//! decision is one function, [`crate::operation_execution::sandbox_spec`], and
//! the table of settings is tested beside it.
//!
//! Each test goes through the real routes and the real executor: the task is
//! created by the body of `POST /api/v1/tasks`, the operation by the
//! `POST …/operations` handler (which admits its execution session and gives it
//! the copy of the task's sandbox), and the queued session is started by a real
//! [`TaskExecutor`] whose session store has read nothing but the database.
//! For a setting that an operation is no longer created with, the queued
//! session's row is given it first.
//! The operation's stored record is what a person reads, so that is what is
//! checked: failed, with the setting's name, and the program's mark absent.
//!
//! **Mocks, and why.** `MockServerDependencies` supplies the parts of the
//! server state these routes do not decide anything with (its task controller
//! starts no agent, so a task's own agent session stays queued); its session
//! store is replaced by the real database-backed one.
//!
//! Falsifying mutation, for every test here: `sandbox_spec` does not call
//! `settings_an_operation_drops`. For the hidden and the overlaid places of the
//! server's route and of the hosted one, another: it drops the refusals of
//! `path_lists_refusal`.
//!
//! @tag ah-rest-server
//! @spec specs/Graph-Workflows.md

use std::path::PathBuf;
use std::sync::Arc;

use ah_local_db::{TaskOperationStore, TeamContext, TenantContext};
use ah_rest_api_contract::workflow::{
    ContractErrorCode, OperationScope, OperationStatus, ScriptInterpreter, bytes_digest,
    operation_id,
};
use ah_rest_api_contract::{
    LaunchCaller, LaunchCallerKind, SessionForkPoint, SessionStatus, SnapshotReference,
};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde_json::{Value, json};

use crate::admission::TaskLaunchOrigin;
use crate::error::ServerError;
use crate::executor::TaskExecutor;
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::models::DatabaseSessionStore;
use crate::operation_execution::{ExecutionTarget, sandbox_spec};
use crate::operation_registry::RegisteredWorkflowCommand;
use crate::sdk_auth::SdkAuthContext;
use crate::state::AppState;
use crate::task_operations::StoredOperation;

/// The one registered workflow command.
const COMMAND: &str = "leave-a-mark";

/// A single-user server that runs its own sessions, over a real database.
struct Server {
    state: AppState,
    tenant: TenantContext,
    dir: tempfile::TempDir,
}

impl Server {
    async fn start() -> Self {
        let mut state =
            crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig::default())
                .await
                .expect("mock dependencies")
                .into_state();
        state.session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&state.db)));
        let tenant = TenantContext::default();
        sqlx::query(
            "INSERT INTO orgs (id, name, slug, status) VALUES (?, 'Operations', 'operations', \
             'active') ON CONFLICT(id) DO NOTHING",
        )
        .bind(tenant.org_id().as_str())
        .execute(state.db.pool())
        .await
        .expect("the organization");

        let dir = tempfile::tempdir().expect("a directory");
        std::fs::create_dir(dir.path().join("workspace")).expect("the workspace");
        let program = dir.path().join("leave-a-mark.sh");
        let mark = dir.path().join("mark");
        std::fs::write(&program, leave_a_mark(&mark)).expect("the command's program");
        state.config.operations.workflow_commands.insert(
            COMMAND.to_string(),
            RegisteredWorkflowCommand {
                program,
                interpreter: Some(ScriptInterpreter::Sh),
                args: Vec::new(),
                description: None,
                idempotent: false,
                timeout: None,
                input_schema: None,
                output_schema: None,
            },
        );
        Self { state, tenant, dir }
    }

    fn mark(&self) -> PathBuf {
        self.dir.path().join("mark")
    }

    /// Create a task with one agent and `sandbox`; its id.
    async fn task(&self, sandbox: Value, origin: TaskLaunchOrigin) -> String {
        let body = json!({
            "prompt": "a task whose operations are under test",
            "repo": { "mode": "none" },
            "runtime": { "type": "local" },
            "workspace_path": self.dir.path().join("workspace"),
            "working_copy_mode": "in_place",
            "agents": [{
                "type": "claude",
                "version": "latest",
                "count": 1,
                "settings": { "model": "sonnet" },
            }],
            "output": { "format": "text", "flavor": "native" },
            "sandbox": sandbox,
        })
        .to_string();
        let (_, created) = crate::handlers::tasks::create_task_from_body(
            self.state.clone(),
            self.tenant.clone(),
            TeamContext::new(self.tenant.clone(), None),
            AuthenticatedTenantPrincipal {
                user_id: None,
                role: Some("owner".to_string()),
            },
            body.as_bytes(),
            origin,
        )
        .await
        .expect("the task is created");
        created.task_id
    }

    /// `POST /api/v1/tasks/{task}/operations`, as the task's manager.
    async fn post(&self, task: &str, body: &Value) -> StatusCode {
        crate::handlers::operations::create_operation(
            Extension(self.tenant.clone()),
            Extension(SdkAuthContext {
                task_id: task.to_string(),
                org_id: Some(self.tenant.org_id().as_str().to_string()),
                active_team_id: None,
                subject: format!("manager:{task}"),
                role: "manager".to_string(),
                origin: None,
                session_id: None,
            }),
            State(self.state.clone()),
            Path(task.to_string()),
            Json(body.clone()),
        )
        .await
        .expect("the operation is recorded")
        .status()
    }

    /// The operation's record, read from the database without advancing it.
    async fn stored(&self, task: &str, key: &str) -> StoredOperation {
        let id = operation_id(task, &OperationScope::default(), key);
        let row = TaskOperationStore::new(self.state.db.as_ref(), &self.tenant)
            .get(task, &id)
            .await
            .expect("read the operation")
            .expect("the operation");
        StoredOperation::from_row(row).expect("a readable record")
    }

    /// Start the operation's queued execution session with an executor that
    /// knows only the database, as the one of a restarted server does. A caller
    /// looks at the operation's record before it looks at this answer: a program
    /// that was started must fail the test there, however its start ended.
    async fn execute(&self, session_id: &str) -> anyhow::Result<()> {
        let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&self.state.db)));
        TaskExecutor::new(Arc::clone(&self.state.db), store, None)
            .with_operation_execution(
                Arc::new(self.state.config.operations.clone()),
                self.state.config.operation_execution_lease,
            )
            .start_task(session_id)
            .await
    }

    /// Create the operation `body` in `task`, start it, and check that it was
    /// refused with every one of `refusals`, which name the settings, before its
    /// program ran.
    async fn refused(&self, task: &str, key: &str, body: Value, refusals: &[String]) {
        assert_eq!(self.post(task, &body).await, StatusCode::CREATED);
        let queued = self.stored(task, key).await;
        let session = queued.record.session_id.clone().expect("its execution session");
        assert_eq!(queued.record.status, OperationStatus::Running);
        let started = self.execute(&session).await;
        self.assert_refused(task, key, &session, refusals).await;
        started.expect("a refusal settles the operation; it is not an executor error");
    }

    async fn assert_refused(&self, task: &str, key: &str, session: &str, refusals: &[String]) {
        let record = self.stored(task, key).await.record;
        // A program that was started instead leaves no error here (yet), or
        // another one: both fail on this line, by the setting's name.
        let error = record.error.as_ref();
        assert!(
            error.is_some_and(|error| {
                refusals.iter().all(|refusal| error.detail.contains(refusal))
            }),
            "{key} must be refused by the name of each setting ({refusals:?}): {error:?}"
        );
        assert_eq!(
            error.map(|error| error.error),
            Some(ContractErrorCode::ExecutionFailed)
        );
        assert_eq!(record.status, OperationStatus::Failed);
        assert_eq!(record.attempts, 1, "a refusal is not tried again");
        let ended = DatabaseSessionStore::new(Arc::clone(&self.state.db));
        let ended = crate::models::SessionStore::get_session(&ended, session)
            .await
            .expect("read the execution session")
            .expect("the execution session");
        assert_eq!(ended.session.status, SessionStatus::Failed);
        assert!(!self.mark().exists(), "the program ran");
    }

    /// Give the queued execution session `id` the settings `sandbox`, as an
    /// operation has them that was queued before the server refused to create
    /// one in a task with limits (`crate::task_limits`). They stand in the
    /// session's row, and its start asks [`sandbox_spec`] alone about them.
    async fn queued_with(&self, id: &str, sandbox: Value) {
        let raw: String = sqlx::query_scalar("SELECT runtime_config FROM sessions WHERE id = ?")
            .bind(id)
            .fetch_one(self.state.db.pool())
            .await
            .expect("the execution session's row");
        let mut config: Value = serde_json::from_str(&raw).expect("its configuration");
        config["sandbox"] = sandbox;
        let written = sqlx::query("UPDATE sessions SET runtime_config = ? WHERE id = ?")
            .bind(config.to_string())
            .bind(id)
            .execute(self.state.db.pool())
            .await
            .expect("write the execution session's row");
        assert_eq!(written.rows_affected(), 1, "session {id} is stored");
    }
}

/// The refusal of a setting an operation's launcher is not given.
fn unsupported(setting: &str) -> String {
    format!(
        "{setting} is not supported for an operation: the task sets it, but a script or a \
         registered workflow command would run without it, so the operation was not started"
    )
}

/// A program that leaves `mark` behind when it runs.
fn leave_a_mark(mark: &std::path::Path) -> String {
    format!(": > '{}'\n", mark.display())
}

fn script(server: &Server, key: &str) -> Value {
    let content = leave_a_mark(&server.mark());
    json!({
        "contractVersion": 1,
        "kind": "script",
        "key": key,
        "asset": {
            "path": "scripts/leave-a-mark.sh",
            "digest": bytes_digest(content.as_bytes()),
            "interpreter": "sh",
            "content": content,
        },
    })
}

/// By the server's route, for a task created by hand: every setting, each by
/// its own name. An operation is no longer created in a task that sets one of
/// the task's limits, so those are the settings of operations already queued.
/// The control is an ordinary task, with everything the server itself fills in:
/// the rule accepts its operation's session.
#[tokio::test]
#[serial_test::parallel(env)]
async fn an_operation_started_by_the_server_is_refused_a_setting_it_would_lack() {
    let server = Server::start().await;
    for (key, sandbox, refusals) in [
        (
            "shared",
            json!({"rw-paths": ["/srv/shared"]}),
            vec![unsupported("sandbox.rw-paths")],
        ),
        (
            "static",
            json!({"mode": "static"}),
            vec![unsupported("sandbox.mode \"static\"")],
        ),
        #[cfg(target_os = "linux")] // elsewhere no task with one is created
        (
            "overlaid",
            json!({"mode": "static", "overlay-paths": ["/srv/cache"]}),
            vec![
                unsupported("sandbox.mode \"static\""),
                "sandbox.overlay-paths names \"/srv/cache\"".to_string(),
            ],
        ),
    ] {
        let task = server.task(sandbox, TaskLaunchOrigin::manual(None)).await;
        server.refused(&task, key, script(&server, key), &refusals).await;
    }
    for (key, sandbox, refusals) in [
        (
            "kept",
            json!({"ro-paths": ["/srv/kept"]}),
            vec![unsupported("sandbox.ro-paths")],
        ),
        (
            "unwritten",
            json!({"read-only-workspace": true}),
            vec![unsupported("sandbox.read-only-workspace")],
        ),
        (
            "hidden",
            json!({"mode": "static", "blacklist-paths": ["/srv/hidden"]}),
            vec![
                unsupported("sandbox.mode \"static\""),
                "sandbox.blacklist-paths names \"/srv/hidden\"".to_string(),
            ],
        ),
    ] {
        let task = server.task(json!({}), TaskLaunchOrigin::manual(None)).await;
        let body = script(&server, key);
        assert_eq!(server.post(&task, &body).await, StatusCode::CREATED);
        let queued = server.stored(&task, key).await;
        let session = queued.record.session_id.expect("its execution session");
        server.queued_with(&session, sandbox).await;
        let started = server.execute(&session).await;
        server.assert_refused(&task, key, &session, &refusals).await;
        started.expect("a refusal settles the operation; it is not an executor error");
    }

    let task = server
        .task(
            json!({"allow-network": false}),
            TaskLaunchOrigin::manual(None),
        )
        .await;
    assert_eq!(
        server.post(&task, &script(&server, "ordinary")).await,
        StatusCode::CREATED
    );
    let id = server.stored(&task, "ordinary").await.record.session_id.expect("its session");
    let session = server
        .state
        .session_store
        .get_session(&id)
        .await
        .expect("read")
        .expect("the execution session");
    let flags = sandbox_spec(&session.session, None)
        .expect("an ordinary task's operation is not refused")
        .expect("sandboxed")
        .flags;
    assert!(
        flags.windows(2).any(|window| window == ["--allow-network", "false"]),
        "{flags:?}"
    );
}

/// By a registered workflow command, which is how `ah exec` runs one.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_registered_command_is_refused_a_setting_it_would_lack() {
    let server = Server::start().await;
    let task = server
        .task(
            json!({"rw-paths": ["/srv/shared"]}),
            TaskLaunchOrigin::manual(None),
        )
        .await;
    let body = json!({
        "contractVersion": 1, "kind": "workflow", "key": "command", "command": COMMAND,
    });
    server.refused(&task, "command", body, &[unsupported("sandbox.rw-paths")]).await;
}

/// In a task an occurrence of a schedule created: the launch the scheduler's
/// dispatcher makes (`scheduled_launch`), which hands the schedule's stored
/// task request to the same route body under its own caller.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_scheduled_tasks_operation_is_refused_a_setting_it_would_lack() {
    let server = Server::start().await;
    let mut origin = TaskLaunchOrigin::manual(Some("nightly/occurrence-1".to_string()));
    origin.caller = LaunchCaller {
        kind: LaunchCallerKind::Schedule,
        reference: Some("nightly/occurrence-1".to_string()),
    };
    origin.schedule_timeout_secs = Some(600);
    origin.binding = Some(crate::binding_ledger::schedule_binding("nightly"));
    let task = server.task(json!({"rw-paths": ["/srv/shared"]}), origin).await;
    let body = script(&server, "scheduled");
    server
        .refused(&task, "scheduled", body, &[unsupported("sandbox.rw-paths")])
        .await;
}

/// Started for a forked session: a fork is a session of its parent's task
/// with a copy of its parent's sandbox, and an operation that names it as its
/// parent is refused as the task's own is. The fork is written as the fork
/// route writes it, without the snapshot store that route needs.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_forked_sessions_operation_is_refused_a_setting_it_would_lack() {
    let server = Server::start().await;
    let task = server
        .task(
            json!({"rw-paths": ["/srv/shared"]}),
            TaskLaunchOrigin::manual(None),
        )
        .await;
    let store = &server.state.session_store;
    let parent = crate::handlers::sdk::task_sessions(&server.state, &server.tenant, &task)
        .await
        .expect("the task's sessions")
        .into_iter()
        .next()
        .expect("the task's first session");
    let mut fork = store.get_session(&parent.id).await.expect("read").expect("the parent session");
    let fork_id = uuid::Uuid::new_v4().to_string();
    fork.session.id = fork_id.clone();
    fork.session.parent_session_ids = vec![parent.id.clone()];
    fork.session.forked_from = Some(SessionForkPoint {
        parent_session_id: parent.id.clone(),
        moment_id: None,
        snapshot: SnapshotReference {
            kind: "snapshot".to_string(),
            id: "snapshot-1".to_string(),
            content_id: "ah1s:snapshot-1".to_string(),
        },
        branch_id: None,
    });
    store
        .insert_session_for_team(fork, Some(task.clone()), None, None)
        .await
        .expect("the fork");
    let mut body = script(&server, "forked");
    body["parentSessionIds"] = json!([fork_id]);
    server.refused(&task, "forked", body, &[unsupported("sandbox.rw-paths")]).await;
}

/// Resumed after the server stopped: the operation was dispatched by a server
/// that stopped before its session started, and that did not refuse a task's
/// limits yet. The next one reads the settings back from the database and
/// refuses the program; asking again for the same operation answers with that
/// refusal and starts nothing.
#[tokio::test]
#[serial_test::parallel(env)]
async fn an_operation_resumed_after_a_restart_is_refused_a_setting_it_would_lack() {
    let mut server = Server::start().await;
    let task = server.task(json!({"mode": "static"}), TaskLaunchOrigin::manual(None)).await;
    let body = script(&server, "resumed");
    assert_eq!(server.post(&task, &body).await, StatusCode::CREATED);
    let queued = server.stored(&task, "resumed").await;
    let session = queued.record.session_id.expect("its execution session");

    server
        .queued_with(
            &session,
            json!({"mode": "static", "ro-paths": ["/srv/kept"]}),
        )
        .await;

    // Nothing the first server held in memory is left.
    server.state.session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&server.state.db)));
    let started = server.execute(&session).await;
    server
        .assert_refused(
            &task,
            "resumed",
            &session,
            &[unsupported("sandbox.ro-paths, sandbox.mode \"static\"")],
        )
        .await;
    started.expect("a refusal settles the operation; it is not an executor error");

    assert_eq!(
        server.post(&task, &body).await,
        StatusCode::OK,
        "the same operation, not a new one"
    );
    server
        .assert_refused(
            &task,
            "resumed",
            &session,
            &[unsupported("sandbox.ro-paths, sandbox.mode \"static\"")],
        )
        .await;
}

/// On an organization's own executor: the command a hosted server would send
/// is not built, and the answer is the request's own refusal (the dispatcher
/// settles the operation with it), not an internal error, which would leave
/// the dispatch in doubt. The control is the same session with a setting that
/// is handed over: its command carries it.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_hosted_operation_is_refused_a_setting_it_would_lack() {
    let server = Server::start().await;
    let task = server
        .task(
            json!({"rw-paths": ["/srv/shared"]}),
            TaskLaunchOrigin::manual(None),
        )
        .await;
    assert_eq!(
        server.post(&task, &script(&server, "hosted")).await,
        StatusCode::CREATED
    );
    let stored = server.stored(&task, "hosted").await;
    let session_id = stored.record.session_id.clone().expect("its execution session");
    let mut session = server
        .state
        .session_store
        .get_session(&session_id)
        .await
        .expect("read")
        .expect("the execution session")
        .session;
    let execution = (
        ExecutionTarget {
            session_id: String::new(),
            operation_id: stored.record.id.clone(),
            attempt: 1,
            task_id: task.clone(),
            tenant: server.tenant.clone(),
        },
        stored,
    );
    let refused = crate::handlers::sdk::hosted_execute_request(
        &server.state,
        &server.tenant,
        &task,
        &session,
        "run the pinned script",
        Some(&execution),
    )
    .await;
    assert!(
        matches!(&refused, Err(ServerError::BadRequest(reason))
            if reason.starts_with("sandbox.rw-paths is not supported for an operation")),
        "a hosted operation must be refused by the setting's name: {refused:?}"
    );

    for key in ["blacklist-paths", "overlay-paths"] {
        session.sandbox =
            Some(serde_json::from_value(json!({ key: ["/srv/place"] })).expect("a sandbox"));
        let refused = crate::handlers::sdk::hosted_execute_request(
            &server.state,
            &server.tenant,
            &task,
            &session,
            "run the pinned script",
            Some(&execution),
        )
        .await;
        assert!(
            matches!(&refused, Err(ServerError::BadRequest(reason))
                if reason.starts_with(&format!("sandbox.{key} names \"/srv/place\""))),
            "a hosted operation must be refused the list {key}: {refused:?}"
        );
    }

    session.sandbox = Some(ah_rest_api_contract::SandboxConfig {
        allow_network: Some(false),
        ..Default::default()
    });
    let sent = crate::handlers::sdk::hosted_execute_request(
        &server.state,
        &server.tenant,
        &task,
        &session,
        "run the pinned script",
        Some(&execution),
    )
    .await
    .expect("an ordinary task's operation is sent");
    let ah_executor_control_proto::PullRpcRequest::ExecuteOperation(command) = sent else {
        panic!("an execution session is sent as an operation: {sent:?}");
    };
    assert_eq!(
        command.sandbox.expect("sandboxed").flags,
        ["--allow-network", "false"]
    );
}
