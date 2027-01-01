// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A session from a starting point that leaves repositories of it out is not
//! started (`specs/Named-Starting-Points.md` § "Eligibility at admission
//! (NSP5)"): the routes that create one, by their own handlers.
//!
//! # Mocks
//!
//! `MockServerDependencies` supplies the server's state: every refusal is
//! decided from the real database, configuration and credential registry
//! before an executor or an agent is reached. The starting point's
//! publication is given ([`published`]) instead of prepared, which needs a
//! copy-on-write filesystem; `nsp5_contraction_e2e` prepares a real one.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use ah_local_db::{DEFAULT_TENANT_ID, TeamContext, TenantContext};
use ah_named_starting_points::{ClosurePlan, Publication, UpdaterKey};
use axum::extract::{Path, State};
use axum::{Extension, Json};

use super::*;
use crate::named_starting_point_sessions::AdmissionFacts;

/// The publications given for test servers, by their preparation state root.
static PUBLISHED: Mutex<BTreeMap<PathBuf, AdmissionFacts>> = Mutex::new(BTreeMap::new());

/// The publication given for `state`'s server, if any.
pub(super) fn published(state: &AppState) -> Option<AdmissionFacts> {
    let root = &state.config.named_starting_points.as_ref()?.state_dir;
    PUBLISHED.lock().unwrap_or_else(PoisonError::into_inner).get(root).cloned()
}

/// A server over a real in-memory database.
async fn server() -> AppState {
    let mut state =
        crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig::default())
            .await
            .expect("mock dependencies")
            .into_state();
    state.session_store = Arc::new(crate::models::DatabaseSessionStore::new(Arc::clone(
        &state.db,
    )));
    state.background_session_store = Arc::clone(&state.session_store);
    sqlx::query(
        "INSERT INTO orgs (id, name, slug, status) VALUES (?, 'default', 'default-org', 'active') \
         ON CONFLICT(id) DO NOTHING",
    )
    .bind(DEFAULT_TENANT_ID)
    .execute(state.db.pool())
    .await
    .expect("the organization");
    state
}

/// The starting point `trio` (`alpha`, `beta`, `gamma`) as published for
/// `workspace`.
fn trio(workspace: &str) -> AdmissionFacts {
    let closure: Vec<String> = ["alpha", "beta", "gamma"].map(String::from).to_vec();
    AdmissionFacts {
        publication: Publication {
            key: UpdaterKey::new(
                workspace,
                "trio",
                "local",
                ah_named_starting_points::prepare::TRACKED_REFERENCE,
            )
            .expect("key"),
            tenant: DEFAULT_TENANT_ID.to_string(),
            baseline_id: "baseline".to_string(),
            cache_key: "cache".to_string(),
            closure: closure.clone(),
            artifact: "artifact".to_string(),
            member_artifacts: BTreeMap::new(),
            backend: ah_cache_algebra::records::RecordedBackend {
                name: "composable".to_string(),
                version: "1".to_string(),
                mode: ah_cache_algebra::protocol::CacheMode::Composable,
            },
            stamp: ah_named_starting_points::PreparationStamp {
                definition_digest: "definition".to_string(),
                materializer: "plain-git@1".to_string(),
                commit_map: BTreeMap::new(),
                tracked_heads: BTreeMap::new(),
            },
            snapshot_id: None,
            descriptor: None,
            focus: None,
        },
        plan: ClosurePlan {
            dependencies: closure.into_iter().map(|id| (id, Vec::new())).collect(),
            remotes: Vec::new(),
        },
    }
}

/// A server with the workspace `product`, its starting point `trio`, the
/// profile `nsp`, the accounts `oss-only` and `company`, and a policy that
/// admits `gamma` on `company` only. The directory goes with the server.
async fn server_with_trio() -> (AppState, tempfile::TempDir) {
    let mut state = server().await;
    let dir = tempfile::tempdir().expect("a directory");
    let launch = dir.path().join("launch");
    std::fs::create_dir_all(&launch).expect("the launch directory");

    let registry = ah_credentials::CredentialsConfig {
        storage_path: Some(dir.path().join("credentials")),
        ..ah_credentials::CredentialsConfig::default()
    };
    let accounts = ah_credentials::types::AccountRegistry {
        accounts: ["oss-only", "company"]
            .map(|name| {
                ah_credentials::Account::new(name.to_string(), ah_domain_types::AgentSoftware::Acp)
            })
            .to_vec(),
    };
    Box::pin(ah_credentials::storage::save_registry(&registry, &accounts))
        .await
        .expect("write the credential registry");
    state.config.credential_registry = Some(registry);

    let source = ah_local_db::AcceptedSource {
        kind: ah_local_db::SourceKind::DbOnly,
        repository: None,
        path: None,
        revision: None,
        materializer: None,
    };
    let workspace = "ws_01JABCDEFGHJKMNPQRSTVWXYZ0";
    let mut tx = state.db.begin_tenant_tx(DEFAULT_TENANT_ID).await.expect("a transaction");
    WorkspaceCatalog::enroll(
        tx.as_mut(),
        DEFAULT_TENANT_ID,
        None,
        workspace,
        ah_local_db::Enrollment {
            name: "product",
            source: &source,
            principal: "admin",
            state: EnrollmentState::Enrolled,
        },
    )
    .await
    .expect("enroll the workspace");
    tx.commit().await.expect("commit");

    let root = dir.path().join("starting-points");
    PUBLISHED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(root.clone(), trio(workspace));
    state.config.named_starting_points = Some(Box::new(
        crate::config::NamedStartingPointsConfig::new(root),
    ));

    ah_local_db::ConfigFragmentsStore::for_database(state.db.as_ref())
        .upsert_fragment(
            DEFAULT_TENANT_ID,
            &ah_local_db::NewConfigFragment {
                scope: ah_local_db::FragmentScope::Org,
                scope_key: String::new(),
                fragment_name: "left-out".to_string(),
                document: serde_json::json!({
                    "execution-profiles": { "nsp": {
                        "workspace": "product",
                        "workspace-path": launch.display().to_string(),
                        "working-copy-mode": "in_place",
                        "agents": [{
                            "agent": { "software": "acp", "version": "test" },
                            "model": "",
                            "acp_stdio_launch_command": {
                                "binary": "/nonexistent/agent",
                                "args": [],
                            },
                        }],
                    } },
                    "repositories": {
                        "alpha": { "llm-policy": { "classification": "open-source" } },
                        "beta": { "llm-policy": { "classification": "open-source" } },
                        "gamma": { "llm-policy": {
                            "classification": "proprietary",
                            "allowed-accounts": ["acp:company"],
                        } },
                    },
                }),
                enforced: Vec::new(),
                updated_by: Some("test".to_string()),
            },
        )
        .await
        .expect("the profile and the policy");
    (state, dir)
}

/// A launch from `trio` with the server's account `account`.
fn launch_from_trio(account: &str) -> serde_json::Value {
    serde_json::json!({
        "prompt": "go",
        "repo": { "mode": "none" },
        "runtime": { "type": "local" },
        "output": { "format": "text", "flavor": "native" },
        "agents": [],
        "executionProfile": {
            "profile": "nsp",
            "namedStartingPoint": {
                "name": "trio",
                "configuredAccounts": [{ "agent": "acp", "name": account }],
            },
        },
    })
}

/// `POST /api/v1/tasks` with `body`: the status, or the refusal.
async fn create_task(state: &AppState, body: &serde_json::Value) -> ServerResult<u16> {
    let tenant = TenantContext::default();
    Box::pin(crate::handlers::tasks::create_task_from_body(
        state.clone(),
        tenant.clone(),
        TeamContext::new(tenant, None),
        crate::middleware::tenant::AuthenticatedTenantPrincipal::default(),
        body.to_string().as_bytes(),
        TaskLaunchOrigin::manual(None),
    ))
    .await
    .map(|(status, _)| status.as_u16())
}

/// `result` is the refusal of a session that leaves `gamma` out, and of
/// nothing else.
#[track_caller]
fn assert_leaves_gamma_out<T>(result: ServerResult<T>, what: &str) {
    match result {
        Err(ServerError::AdmissionRefused { diagnostics }) => {
            assert!(
                matches!(&diagnostics[..], [only]
                    if only.code == DiagnosticCode::NamedStartingPointLeavesRepositoriesOut
                        && only.message.contains("would leave out gamma")),
                "{what}: refused for something else: {diagnostics:?}"
            );
        }
        other => panic!(
            "{what}: not refused for leaving gamma out: {:?}",
            other.err()
        ),
    }
}

/// `result` is anything but the refusal of a session that leaves
/// repositories out.
fn assert_not_left_out<T>(result: &ServerResult<T>, what: &str) {
    if let Err(ServerError::AdmissionRefused { diagnostics }) = result {
        assert!(
            diagnostics
                .iter()
                .all(|one| one.code != DiagnosticCode::NamedStartingPointLeavesRepositoriesOut),
            "control: {what}: {diagnostics:?}"
        );
    }
}

/// How many tasks and contracts `state`'s database holds.
async fn recorded(state: &AppState) -> (i64, i64) {
    let mut counts = [0_i64; 2];
    for (count, sql) in counts.iter_mut().zip([
        "SELECT COUNT(*) FROM tasks",
        "SELECT COUNT(*) FROM execution_contracts",
    ]) {
        *count = sqlx::query_scalar(sql).fetch_one(state.db.pool()).await.expect("a count");
    }
    (counts[0], counts[1])
}

/// A task launched from a starting point is refused at its creation when its
/// session would leave a repository out, on the server's own executor and
/// placed on an enrolled one, and nothing is recorded. Control: the same
/// launch with an account every repository admits is admitted over the full
/// selection.
///
/// Falsifying mutation: removing the check at the end of
/// `named_starting_point_contraction`.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_new_task_that_leaves_repositories_out_is_refused() {
    let (state, _dir) = server_with_trio().await;
    let plain = launch_from_trio("oss-only");
    let mut placed = plain.clone();
    placed["labels"] = serde_json::json!({ "agentHarbor.executorId": "executor-1" });
    for (what, body) in [("a new task", &plain), ("a placed task", &placed)] {
        assert_leaves_gamma_out(create_task(&state, body).await, what);
        assert_eq!(
            recorded(&state).await,
            (0, 0),
            "{what}: something was recorded"
        );
    }

    let request = serde_json::from_value(launch_from_trio("company")).expect("a request");
    let scope = AdmissionScope {
        org_id: DEFAULT_TENANT_ID.to_string(),
        team_id: None,
        principal: None,
    };
    let origin = TaskLaunchOrigin::manual(None);
    let admitted = Box::pin(admit_task_request(&state, &scope, &request, &origin))
        .await
        .expect("control: the full selection is admitted");
    let TaskAdmission::Fresh { prepared, .. } = admitted else {
        panic!("control: a launch without a key is a new one");
    };
    let contraction = prepared.contract().contraction.as_deref().expect("a contraction");
    assert_eq!(
        contraction.remaining_repositories,
        ["alpha", "beta", "gamma"]
    );
    assert!(
        contraction.removed_repositories.is_empty(),
        "{contraction:?}"
    );
}

/// The run of a schedule whose task would leave a repository out fails with
/// the refusal, and creates no task.
///
/// Falsifying mutation: as above, for launches of a schedule only.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_scheduled_run_that_leaves_repositories_out_is_refused() {
    use ah_domain_types::scheduled_task::{
        ConcurrencyPolicy, HistoryRetention, MisfirePolicy, RunState, ScheduleSpec,
        ScheduleTrigger, ScheduledTask, ScheduledTaskRun, ScheduledTaskSpec, ScheduledTaskStatus,
    };
    use ah_scheduled_tasks_runtime::{DispatchError, FireDispatcher as _};

    let (state, _dir) = server_with_trio().await;
    let now = chrono::Utc::now();
    let task = ScheduledTask {
        id: "schedule".into(),
        org_id: DEFAULT_TENANT_ID.into(),
        name: "nightly".into(),
        description: None,
        status: ScheduledTaskStatus::Enabled,
        paused_until: None,
        schedule: ScheduleSpec {
            trigger: ScheduleTrigger::Cron {
                expression: "0 0 * * *".into(),
            },
            timezone: "UTC".into(),
            jitter_secs: 0,
            natural_language_hint: None,
        },
        target: ScheduledTaskSpec::Task {
            task_payload_json: launch_from_trio("oss-only"),
        },
        concurrency_policy: ConcurrencyPolicy::Allow,
        misfire_policy: MisfirePolicy::RunOnce,
        history_retention: HistoryRetention::default(),
        next_fire_at: None,
        last_fire_at: None,
        last_run_state: None,
        consecutive_failure_count: 0,
        timeout_secs: None,
        notify_on_failure: false,
        created_at: now,
        updated_at: now,
        workspace_uid: None,
        repository_id: None,
        owner: None,
        retired_at: None,
    };
    let run = ScheduledTaskRun {
        id: "run".into(),
        scheduled_task_id: "schedule".into(),
        org_id: DEFAULT_TENANT_ID.into(),
        fire_at: now,
        started_at: None,
        ended_at: None,
        state: RunState::Pending,
        target_session_id: None,
        target_task_id: None,
        error: None,
        skipped_reason: None,
        failure_reason: None,
        metadata_json: None,
        created_at: now,
    };
    let dispatcher = crate::scheduled_launch::AdmittingFireDispatcher::new(state.clone());
    let fired = Box::pin(dispatcher.dispatch(&task, &run)).await;
    assert!(
        matches!(&fired, Err(DispatchError::Rejected(reason))
            if reason.contains("would leave out gamma")),
        "a scheduled run: not refused for leaving gamma out: {:?}",
        fired.err()
    );
    assert_eq!(recorded(&state).await, (0, 0), "something was recorded");
}

/// Record session `session` of a task of its own, whose contract is from the
/// starting point `trio` and leaves `left_out` out (`None`: an ordinary
/// contract), as an earlier release admitted it.
pub(crate) async fn record_session(state: &AppState, session: &str, left_out: Option<&[&str]>) {
    let task = format!("task-of-{session}");
    let contraction = left_out.map(|left_out| {
        let contraction: ah_rest_api_contract::ContractContraction =
            serde_json::from_value(serde_json::json!({
                "startingPoint": "trio",
                "artifact": "artifact",
                "cacheMode": "composable",
                "remainingRepositories": ["alpha"],
                "removedRepositories": left_out,
            }))
            .expect("a contraction");
        Box::new(contraction)
    });
    let sealed = ah_execution_profiles::admission::canonicalize(ExecutionContract {
        schema_version: ah_execution_profiles::admission::CONTRACT_SCHEMA_VERSION,
        profile: None,
        profile_revision: None,
        fields: Default::default(),
        workspace: None,
        sandbox: None,
        closure: None,
        grants: Default::default(),
        launch_slot: None,
        llm_policy: None,
        contraction,
        policy_revision: policy_revision([]),
    })
    .expect("a sealed contract");
    let contract_id = format!("ctr_{}", uuid::Uuid::new_v4().simple());
    let mut tx = state.db.begin_tenant_tx(DEFAULT_TENANT_ID).await.expect("a transaction");
    let stored = ExecutionContracts::insert(
        tx.as_mut(),
        DEFAULT_TENANT_ID,
        &NewContract {
            contract_id: &contract_id,
            team_key: ORG_LEVEL,
            digest: &sealed.digest,
            document: &sealed.canonical_json,
            origins: "{}",
            caller_kind: "manual",
            caller_ref: None,
            task_id: Some(&task),
            session_id: None,
            parent_contract_id: None,
            idempotency_key: None,
            request_digest: None,
            principal: None,
            scope_workspace: None,
            binding: None,
        },
    )
    .await
    .expect("store the contract");
    tx.commit().await.expect("commit");
    assert!(matches!(stored, ContractInsertOutcome::Inserted(_)));
    sqlx::query(
        "INSERT INTO tasks (id, org_id, prompt, status, created_at, updated_at) \
         VALUES (?, ?, 'work', 'pending', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .bind(&task)
    .bind(DEFAULT_TENANT_ID)
    .execute(state.db.pool())
    .await
    .expect("the task");
    record_row(state, session).await;
    sqlx::query("UPDATE sessions SET task_id = ? WHERE id = ?")
        .bind(&task)
        .bind(session)
        .execute(state.db.pool())
        .await
        .expect("the session's task");
}

/// The bare row of session `session`.
pub(crate) async fn record_row(state: &AppState, session: &str) {
    ah_local_db::test_insert_minimal_session_row(state.db.pool(), session, DEFAULT_TENANT_ID)
        .await
        .expect("the session");
}

/// A server with the session `narrowed`, which leaves `gamma` out, the
/// session `whole`, from the same starting point in full, and the ordinary
/// session `ordinary`.
pub(crate) async fn server_with_sessions() -> AppState {
    let state = server().await;
    record_session(&state, "narrowed", Some(&["gamma"])).await;
    record_session(&state, "whole", Some(&[])).await;
    record_session(&state, "ordinary", None).await;
    state
}

/// The sessions the server starts another session from as before.
const CONTROLS: [&str; 2] = ["whole", "ordinary"];

/// A session that leaves a repository out is not branched, on either branch
/// route's shared path. Control: the other sessions reach the next check (the
/// request names no snapshot).
///
/// Falsifying mutation: removing the check from
/// `create_session_branch_from_request`.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_branch_of_a_session_that_leaves_repositories_out_is_refused() {
    let state = server_with_sessions().await;
    let branch = async |session: &str| {
        Box::pin(crate::handlers::sessions::branch_session(
            Extension(TenantContext::default()),
            None,
            State(state.clone()),
            Path(session.to_string()),
            Json(ah_rest_api_contract::SessionBranchRequest::default()),
        ))
        .await
    };
    assert_leaves_gamma_out(branch("narrowed").await, "a branch");
    for session in CONTROLS {
        let next = branch(session).await;
        assert!(
            matches!(&next, Err(ServerError::BadRequest(reason)) if reason.contains("snapshotId")),
            "control: a branch of {session}: {:?}",
            next.err()
        );
    }
}

/// A session that leaves a repository out is not continued on an enrolled
/// executor, and neither is a session that continues it. Control: the other
/// sessions are not refused for that.
///
/// Falsifying mutations: removing the check from `launch_continuation`;
/// reading the source session alone in
/// `refuse_source_leaving_repositories_out`.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_continuation_of_a_session_that_leaves_repositories_out_is_refused() {
    let state = server_with_sessions().await;
    record_row(&state, "continued").await;
    sqlx::query("UPDATE sessions SET continues_from = 'narrowed' WHERE id = 'continued'")
        .execute(state.db.pool())
        .await
        .expect("the session it continues");
    let launch = async |session: &str| {
        Box::pin(crate::handlers::session_continuation::launch_continuation(
            Extension(TenantContext::default()),
            None,
            State(state.clone()),
            Path(session.to_string()),
            Json(ah_rest_api_contract::SessionContinuationLaunchRequest {
                executor: "executor-1".to_string(),
                agent: "claude-code".to_string(),
                prompt: "go on".to_string(),
                cwd: None,
                continuation_id: None,
            }),
        ))
        .await
    };
    assert_leaves_gamma_out(launch("narrowed").await, "a continuation");
    assert_leaves_gamma_out(
        launch("continued").await,
        "a continuation of a continuation",
    );
    for session in CONTROLS {
        assert_not_left_out(&launch(session).await, session);
    }
}

/// A session that leaves a repository out is not moved to another executor.
/// Control: the other sessions reach the next check (this server moves none).
///
/// Falsifying mutation: removing the check from `switch_os_session`.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_move_of_a_session_that_leaves_repositories_out_is_refused() {
    let state = server_with_sessions().await;
    let switch = async |session: &str| {
        let tenant = TenantContext::default();
        Box::pin(crate::handlers::switch_os::switch_os_session(
            Extension(tenant.clone()),
            Extension(TeamContext::new(tenant, None)),
            Extension(crate::middleware::tenant::RequestPrincipal(None)),
            State(state.clone()),
            Path(session.to_string()),
            Json(ah_rest_api_contract::SwitchOsRequest {
                target_os: ah_rest_api_contract::switch_os::OperatingSystem::Macos,
                executor: None,
                source_executor: None,
                flushed_seq: 0,
                fenced_snapshot_id: None,
                fence: None,
                allow_account_switch: false,
                account_handoff: None,
            }),
        ))
        .await
    };
    assert_leaves_gamma_out(switch("narrowed").await, "a move");
    for session in CONTROLS {
        let next = switch(session).await;
        assert!(
            matches!(&next, Err(ServerError::NotImplemented(_))),
            "control: a move of {session}: {:?}",
            next.err()
        );
    }
}

/// A new task does not start from a snapshot of a session that leaves a
/// repository out: one the server holds, and one recorded on the session's
/// timeline. Control: a snapshot of the other sessions is not refused for
/// that.
///
/// Falsifying mutations: removing the check from `create_task_from_body`;
/// reading the recorded snapshots alone in
/// `refuse_snapshot_leaving_repositories_out`.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_task_from_a_snapshot_of_a_session_that_leaves_repositories_out_is_refused() {
    let state = server_with_sessions().await;
    let dir = tempfile::tempdir().expect("a directory");
    let tenant = TenantContext::default();
    let snapshots = ah_local_db::FsSnapshotStore::new(state.db.as_ref(), &tenant);
    let from = async |snapshot: &str| {
        create_task(
            &state,
            &serde_json::json!({
                "prompt": "go",
                "repo": { "mode": "none" },
                "runtime": { "type": "local" },
                "workspace_path": dir.path(),
                "output": { "format": "text", "flavor": "native" },
                "agents": [{
                    "type": "claude",
                    "version": "latest",
                    "count": 1,
                    "settings": { "model": "sonnet" },
                }],
                "fromSnapshot": snapshot,
            }),
        )
        .await
    };
    for session in ["narrowed", "whole", "ordinary"] {
        let recorded = format!("recorded-{session}");
        snapshots
            .insert(&ah_local_db::FsSnapshotRecord {
                id: 0,
                session_id: session.to_string(),
                ts: "2026-01-01T00:00:00Z".to_string(),
                provider: "test".to_string(),
                ref_: Some(recorded.clone()),
                path: None,
                parent_id: None,
                metadata: None,
            })
            .await
            .expect("the timeline's record");
        let workspace = dir.path().join(session);
        std::fs::create_dir_all(&workspace).expect("the session's workspace");
        std::fs::write(workspace.join("file.txt"), session).expect("a file in it");
        let held = state
            .agentharborfs_snapshots
            .create_snapshot(
                crate::agentharborfs_snapshots::CreateAgentHarborFsSnapshot {
                    workspace_path: workspace.to_string_lossy().into_owned(),
                    session_id: Some(session.to_string()),
                    branch_id: None,
                    name: None,
                    org_id: Some(DEFAULT_TENANT_ID.to_string()),
                },
            )
            .expect("a snapshot")
            .id;
        for (what, snapshot) in [
            ("a task from a recorded snapshot", recorded),
            ("a task from a held snapshot", held),
        ] {
            let created = from(&snapshot).await;
            if session == "narrowed" {
                assert_leaves_gamma_out(created, what);
            } else {
                assert_not_left_out(&created, &format!("{what} of {session}"));
            }
        }
    }
}
