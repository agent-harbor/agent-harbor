// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Direct DDL matches the access_point_rls_runtime_pg / m0b test convention.
#![allow(clippy::disallowed_methods)]
// The hosted-operation scenarios (and the executor and gateway fixtures only
// they use) are Unix-only, so off Unix those fixtures are compiled but unused.
#![cfg_attr(not(unix), allow(dead_code))]

//! The REAL `ah-rest-server` hosted surface serves the DB-backed
//! `ah_platform_api::platform_router` over a forced-RLS PostgreSQL request pool,
//! behind the M15-G1 front-door layer, WITHOUT losing its agent-execution routes.
//!
//! These tests drive the unified hosted surface (the `ah-rest-server` production
//! binary now serves the real platform plane instead of its in-memory
//! `hosted_platform` harness). They prove, against a real PostgreSQL:
//!
//!   * [`rest_server_forced_rls_bites_through_served_platform_router`] (part a) —
//!     two orgs are isolated through the served `platform_router` over the genuine
//!     `ah_request` serving pool: a member of org A reads only A's executors, AND
//!     a deliberately filter-BYPASSED probe (no app-side `WHERE org_id`) STILL
//!     returns only A's rows. That proves forced RLS under the request role + the
//!     per-request org context — not the app filter — scopes the read. Mirrors
//!     `access_point_rls_runtime_pg::rls_alone_blocks_cross_tenant_over_ah_request`
//!     but over the cell the `ah-rest-server` boot path produces.
//!
//!   * [`rest_server_front_door_enforces_worker_contract`] (part b) — the
//!     front-door layer the real boot wraps the app with enforces the normative
//!     behaviors: an alias host `308`-redirects to the canonical origin; an
//!     uncredentialed browser navigation to an app route is redirected to the
//!     marketing site with a signed return-target; an unauthenticated protected
//!     `/api/v1/...` request gets a JSON `401` (the router's, reached through the
//!     pass-through layer — never an HTML redirect); and a `Bearer`-credentialed
//!     `/api/*` request passes through to the router.
//!
//!   * [`rest_server_agent_execution_routes_stay_reachable`] (part c) — the
//!     agent-execution routes (`/api/v1/version`, `/vm-sessions/launch`) are NOT
//!     bounced by the front-door layer: they reach their handlers (the front-door
//!     passes `/api/*` and bare agent-execution paths through), proving the
//!     unification kept the durable-HA / agent-execution surface intact. It also
//!     proves a real platform cookie resolves through the forced-RLS request pool,
//!     reaches `/api/v1/user/me` with its live org/team memberships, and can reach
//!     `/api/v1/tasks`; the in-memory readiness store is not involved.
//!
//!   * [`real_hosted_byo_task_command_roundtrip_uses_restricted_roles`] (part d)
//!     — an authenticated hosted task crosses the real HTTP handler, durable
//!     assignment, detached background router, gateway command claim/result,
//!     and request-visible terminal state while FORCE RLS admits only the exact
//!     request and worker identities. It preserves the deployed O18 RLS error
//!     as a negative control and makes a request-pool background enqueue fail.
//!
//!   * [`rest_server_team_management_moves_and_lists_workspaces_in_the_signed_org_context`]
//!     (part e) — the commercial team-management workspace list and move reach
//!     the product-owned `workspaces` relation (forced tenant RLS, converged by
//!     ah-migrate) through the served `platform_router` in the signed org
//!     context: own-org rows are listed and moved, another org's workspace and
//!     team are invisible, and the serving pool sees no row without a context.
//!
//!   * [`rest_server_team_management_manages_teams_members_and_executors_in_the_signed_org_context`]
//!     (part f) — every other team-management endpoint (team create / list /
//!     rename, member add / list / role change / remove, team executor list /
//!     enroll / revoke) through the served `platform_router` over the forced-RLS
//!     `teams` / `team_members` / `executor_team_authorizations` relations: the
//!     org's admin drives the whole lifecycle, another org's admin reaches none
//!     of it (404, no audit row), and the serving pool sees nothing unsigned.
//!
//!   * [`rest_server_team_management_delete_team_really_deletes_in_the_signed_org_context`]
//!     (part g) — a team delete really soft-deletes the org's own team, and is a
//!     404 (never a silent 204) for another org's team.
//!
//!   * [`rest_server_executor_share_runs_in_one_signed_org_transaction`] (part h)
//!     — `POST /executors/{id}/share` through the full `ah_rest_server::Server`:
//!     the grant and its decision record are one signed org transaction, another
//!     org's executor or team is refused without a grant or an allow row, and a
//!     failed grant leaves no allow row.
//!
//!   * [`rest_server_team_management_enrolls_only_the_orgs_own_executors`]
//!     (part i) — team executor enrollment accepts the org's own managed and BYO
//!     executors only; a foreign or unknown executor id is a 404 with no row.
//!
//!   * [`rest_server_invitation_accept_waits_for_concurrent_team_writes`]
//!     (part j) — a team invitation accept racing a team delete waits for it and
//!     then applies no membership in the deleted team; racing a team member add
//!     it waits for that too, without a lock cycle.
//!
//!   * [`rest_server_vault_isolates_personal_and_org_vaults_through_the_served_router`]
//!     (part k) — the vault-sync service over the split vault relations
//!     (Batch 9): the personal and organization vaults work end to end for
//!     their owners, every other user and organization is isolated at the
//!     database, a non-member or removed member is refused, and every write is
//!     audited under its organization.
//!
//!   * [`rest_server_vault_object_writes_are_compare_and_set_under_concurrency`]
//!     (part l) — a vault object replacement or first write that races another
//!     writer is a `409` that keeps the other write, never a lost update or a
//!     `500`.
//!
//!   * [`hosted_operation_progress_driver_acts_under_rls_and_refuses_integrations`]
//!     (part m, Graph-Workflows GW2) — with no client reading any operation,
//!     the operation progress driver of a real hosted boot scans as the
//!     product background login and advances each operation with request
//!     authority signed for its own organization, in two organizations:
//!     deadlines, event delivery in registration order, timeouts, a timed-out
//!     question withdrawn (and its late answer refused), dispatches and an
//!     unraised question a stopped request left in doubt; and the hosted
//!     control plane refuses integration operations and a registry.
//!
//!   * [`hosted_operations_run_scripts_and_workflows_on_the_orgs_executor`]
//!     (part n, Graph-Workflows GW2 hosted executions) — `script` and
//!     `workflow` operations run on the organization's own executor, through a
//!     real executor gateway: capability negotiation (an executor predating
//!     operation programs offers neither kind), a script with typed result,
//!     containment and directive-shaped output kept as data, a workflow
//!     command registered in the executor's own `operations-config` and
//!     pinned at its advertised digest, typed refusals recording nothing,
//!     cancel stopping the program, and — once the capable executor is gone —
//!     a same-key retry answered from the record while a new script is
//!     refused.
//!
//!   * [`hosted_operation_executor_crash_blocks_or_retries_like_a_local_executor`]
//!     (part o) — an executor crash mid-run blocks a non-idempotent script as
//!     `effect_ambiguous` and retries an idempotent one on another executor.
//!
//!   * [`hosted_operations_never_reach_another_orgs_executor`] (part p) —
//!     another organization's capable executor offers this organization no
//!     execution kind, its workflow commands are `not_registered` here, and
//!     no command or session of this organization ever reaches it.
//!
//!   * [`hosted_operation_gateway_keeps_a_long_runs_claim_alive`] (part q) —
//!     under the restricted gateway login a gateway waiting on a long
//!     `ExecuteOperation` keeps its command claim alive, so the program is
//!     delivered and run once.
//!
//! Every part above boots through the SAME shared forced-RLS path the production
//! `ah-rest-server` uses (`boot_prepared_hosted_serving_cell`
//! — for (a)/(b)/(e)/(f)/(g)/(i)/(j)/(k)/(l) directly with the front-door wrap
//! the server applies; for (c)/(d)/(h) and (m)–(q) the full
//! `ah_rest_server::Server`). Parts (a)/(b)/(e)/(f)/(g)/(i)/(j)/(k)/(l) use
//! `oneshot` for hermetic, deterministic request injection; parts (c)/(d)/(h)
//! and (m)–(q) bind a real socket.
//!
//! ## Test doubles and stand-ins
//!
//! Part (m) installs one: `HostedAbandonGate`, the server's test-support
//! `OperationDispatchProbe`. A request that stops between two awaits of one
//! dispatch — after its claim, after its session was created — is the crash
//! window the driver must recover, and no sleep or signal can stop a process
//! deterministically at that point; the probe abandons the armed dispatch
//! there (writing nothing more and failing the request), which leaves exactly
//! the rows a server that stopped there leaves. Everything else — PostgreSQL,
//! the logins, the server, the driver, the feedback API — is real.
//!
//! Parts (n)–(q) run the production executor gateway (`handle_executor_connection`
//! and the durable command worker, on the restricted gateway login) in this
//! process, and connect every executor that runs operation programs through
//! the production enrollment daemon path: an `EnrollmentEntry` (bootstrap
//! payload, `operations-config`) driven by the production `EnrollmentPool`,
//! whose `drive_connection` builds the operation runner, sends the `Hello`
//! and serves the fenced pull-RPC dispatcher. Three stand-ins remain, each
//! because the real thing cannot be had in a test:
//!
//!   * The pool's `Connector` (`GatewayConnector`) dials the gateway with an
//!     SVID minted by the test's CA (and recorded in `issued_svids`) instead
//!     of fetching one from an identity provider: the SPIFFE workload API,
//!     Vault or a `self-enroll` mint are not part of what is under test, and
//!     the connection itself is the real mTLS QUIC one.
//!   * The executor that PREDATES operation programs (`LegacyExecutor`)
//!     writes its `Hello` by hand: the production pool now always advertises
//!     `operations.program`, so only a hand-written `Hello` reproduces what an
//!     older executor sends — the case capability negotiation exists for.
//!   * An executor "crash" is simulated by closing its connection and refusing
//!     every reconnect (the pool then stops its dispatcher, as when the
//!     connection drops), and by `kill -9` of its running program: killing
//!     the test process itself, which hosts the executor, is not possible
//!     from inside it.
//!
//! The pooled executors keep their epoch fence and command journal in a
//! per-test `AH_DAEMON_DB_PATH`, so one test's journal recovery never touches
//! another's, and run their programs under `OperationRunner::for_this_process`'s
//! run root.
//!
//! PostgreSQL is mandatory: absence of `DATABASE_URL` panics. The canonical
//! `just test-hosted-serving-split-pg` target provisions a real ephemeral server,
//! and per-run-unique databases / `PgNames` keep parallel runs isolated.

use ah_process_output::ReliableOutput;
use std::fs::{self, File, metadata};
use std::io::Write;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Once};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ah_auth::{AccessTokenClaims, JwtConfig, create_access_token};
use ah_bot_manager::{
    ChannelStore, ChannelUpdate, CreateChannelParams, DbChannelStore, TenantDataKeyManager,
    TokenCipher,
};
use ah_domain_types::scheduled_task::{
    ConcurrencyPolicy, HistoryRetention, MisfirePolicy, RunState, ScheduleSpec, ScheduleTrigger,
    ScheduledTask, ScheduledTaskRun, ScheduledTaskRunExtras, ScheduledTaskSpec,
    ScheduledTaskStatus,
};
use ah_executor_control_proto::{AgentExitPayload, PullRpcRequest, PullRpcResponse};
use ah_local_db::{
    CommandStore, DEFAULT_CELL_ID, Database, EnqueueCommand, ExecutorGatewayStore,
    HostedExecutorAssignmentStore, IssuedSvidRow, IssuedSvidStore, NewSessionDelivery,
    OwnedExecutor, PoolConfig, RepoRecord, RepoStore, ScheduledTasksStore, ServerNodeStore,
    SessionDeliveryClaim, SessionDeliveryCompletion, SessionDeliveryEvent, SessionDeliveryState,
    SessionDeliveryStore, TeamId, TenantContext, TenantId, WakeupKind, shard_id_for,
};
use ah_migrate::{MigrationConfig, MigrationPhase, run_migration};
use ah_platform_api::front_door::{
    DEFAULT_CANONICAL_ORIGIN, FrontDoorConfig, derive_signing_key, front_door_layer,
};
use ah_platform_api::hosted_boot::{
    PreparedHostedServingParams, boot_prepared_hosted_serving_cell,
};
use ah_platform_api::hosted_cell::HostedCell;
use ah_platform_api::schema::{
    OPTIONAL_TENANT_SCOPED_TABLES, OPTIONAL_WORKER_CROSS_ORG_RLS_TABLES,
    OPTIONAL_WORKER_DIRECT_TABLES, PgNames,
};
use ah_platform_api::test_support;
use ah_platform_api::test_support::HostedFixture;
use ah_platform_api::third_party::contract::conformance::ApiContractAttestationSource;
use ah_platform_api::third_party::flags::ThirdPartyFeatureFlagRequest;
use ah_platform_api::third_party::relay::topology::RelayStoreTopology;
use ah_rest_api_contract::SessionEvent as ApiSessionEvent;
use ah_rest_api_contract::workflow::{OperationScope, operation_id};
use ah_rest_server::config::PlatformConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::task_operations::{DispatchPoint, DispatchProbeAction, OperationDispatchProbe};
use ah_rest_server::{DeploymentMode, Server, ServerConfig};
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use rcgen::{BasicConstraints, CertificateParams, DistinguishedName, DnType, IsCa, KeyPair};
use sqlx::any::{AnyPoolOptions, install_default_drivers};
use sqlx::{AnyPool, Row};
use tower::ServiceExt;

static INSTALL: Once = Once::new();

struct TestLog {
    path: std::path::PathBuf,
    file: File,
}

/// This suite's log directory. Shared by [`TestLog`] and by the hosted-fixture
/// release guard ([`test_support::HostedFixture`]) so one suite keeps one log
/// location.
fn test_log_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/rest")
}

impl TestLog {
    fn new(name: &str) -> Self {
        let directory = test_log_dir();
        std::fs::create_dir_all(&directory).expect("create hosted boot test log directory");
        let path = directory.join(format!("hosted-boot-{name}-{}.log", uuid::Uuid::new_v4()));
        let file = File::create(&path).expect("create hosted boot test log");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write hosted boot test log");
        self.file.flush().expect("flush hosted boot test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(stderr, "test log: {} ({size} bytes)", self.path.display());
        }
    }
}

fn ensure_drivers() {
    INSTALL.call_once(install_default_drivers);
}

fn uniq() -> String {
    static N: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    format!("{nanos}_{}", N.fetch_add(1, Ordering::Relaxed))
}

fn postgres_url() -> Option<String> {
    let url = std::env::var("DATABASE_URL").ok()?;
    if url.starts_with("postgres:") || url.starts_with("postgresql:") {
        Some(url)
    } else {
        None
    }
}

const TEST_JWT_SECRET: &str = "hosted-boot-pg-test-secret-long-enough-for-hmac-256-bits";
const TEST_WORKER_PASSWORD: &str = "ah_worker_test_pw";
const TEST_GATEWAY_PASSWORD: &str = "ah_executor_gateway_test_pw";

fn trusted_jwt() -> JwtConfig {
    JwtConfig {
        secret: TEST_JWT_SECRET.to_string(),
        access_token_ttl_secs: 900,
        refresh_token_ttl_secs: 604_800,
        issuer: Some("https://platform.agentharbor.test".to_string()),
        audience: Some("agent-harbor-rest".to_string()),
    }
}

fn test_executor_ca() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let directory = tempfile::tempdir().expect("create executor CA fixture directory");
    let cert_path = directory.path().join("executor-ca.pem");
    let key_path = directory.path().join("executor-ca-key.pem");
    let mut params =
        CertificateParams::new(Vec::<String>::new()).expect("create executor CA parameters");
    params.distinguished_name = DistinguishedName::new();
    params.distinguished_name.push(DnType::CommonName, "Hosted Browser Test CA");
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let key = KeyPair::generate().expect("generate executor CA key");
    let cert = params.self_signed(&key).expect("self-sign executor CA");
    std::fs::write(&cert_path, cert.pem()).expect("write executor CA certificate");
    std::fs::write(&key_path, key.serialize_pem()).expect("write executor CA key");
    (directory, cert_path, key_path)
}

async fn seed_live_byo_gateway(
    pool: &AnyPool,
    executor_id: &str,
    gateway_id: &str,
    org_id: &str,
    team_id: &str,
    serial: &str,
) {
    let now = chrono::Utc::now().timestamp();
    ServerNodeStore::new(pool)
        .register(
            gateway_id,
            "hosted-browser-test",
            &format!("internal-{gateway_id}"),
        )
        .await
        .expect("register BYO gateway node");
    IssuedSvidStore::new(pool)
        .record_issued(&IssuedSvidRow {
            serial_hex: serial.to_string(),
            tenant: org_id.to_string(),
            team_id: Some(team_id.to_string()),
            owner_user_id: None,
            project: None,
            vm_id: executor_id.to_string(),
            spiffe_id: format!("spiffe://executors.agentharbor.test/ah/executor/{executor_id}"),
            issued_at: now - 1,
            expires_at: now + 3_600,
            revoked_at: None,
            session: None,
            managed: None,
        })
        .await
        .expect("record live BYO executor SVID");
    let claim = ExecutorGatewayStore::new(pool)
        .claim_authorized(
            DEFAULT_CELL_ID,
            executor_id,
            org_id,
            gateway_id,
            300,
            serial,
        )
        .await
        .expect("claim live BYO executor gateway");
    assert!(claim.claimed, "fresh BYO gateway claim must win");
}

/// Exercise the product stores whose PostgreSQL schema the hosted-parity
/// tables provide. This uses an already-migrated
/// owner connection only to prove the shared `sqlx::Any` stores issue valid
/// PostgreSQL SQL. It is not request-role evidence; the production server
/// routes and explicit registered-store tests cover signed request transactions.
async fn assert_hosted_parity_store_paths(url: &str, org_id: &str) {
    let database = Arc::new(
        Database::connect_existing_postgres(url, &PoolConfig::default())
            .await
            .expect("connect to already-prepared PostgreSQL without migrating"),
    );
    let tenant = TenantContext::new(TenantId::new(org_id).expect("valid hosted org UUID"));

    let cipher = Arc::new(TokenCipher::from_key_bytes(&[0x5a; 32]).expect("test KEK"));
    let data_keys = Arc::new(TenantDataKeyManager::new(database.clone(), cipher));
    let channels = DbChannelStore::new(database.clone(), data_keys.clone());
    let channel_id = format!("hosted-pg-channel-{}", uniq());
    let token = "123456789:hosted-postgres-token";
    let created = channels
        .create(
            &tenant,
            &CreateChannelParams {
                id: Some(channel_id.clone()),
                channel_type: "telegram".to_string(),
                purpose: Some("hosted-pg-proof".to_string()),
                token: Some(token.to_string()),
                ..Default::default()
            },
        )
        .await
        .expect("create channel and encrypted secret over PostgreSQL AnyPool");
    assert_eq!(created.record.id, channel_id);
    assert_eq!(
        channels.list(&tenant).await.expect("list PostgreSQL channels").len(),
        1
    );
    assert_eq!(
        channels
            .reveal_token(&tenant, &channel_id)
            .await
            .expect("decrypt PostgreSQL channel secret")
            .as_deref(),
        Some(token)
    );
    channels
        .update(
            &tenant,
            &channel_id,
            &ChannelUpdate {
                status: Some("paused".to_string()),
                ..Default::default()
            },
        )
        .await
        .expect("update PostgreSQL channel");
    data_keys
        .rotate_tenant_key(&tenant)
        .await
        .expect("rotate PostgreSQL tenant DEK");
    assert_eq!(
        channels
            .reveal_token(&tenant, &channel_id)
            .await
            .expect("decrypt channel secret after PostgreSQL DEK rotation")
            .as_deref(),
        Some(token)
    );
    channels.delete(&tenant, &channel_id).await.expect("delete PostgreSQL channel");
    assert!(
        channels
            .get(&tenant, &channel_id)
            .await
            .expect("read deleted channel")
            .is_none(),
        "deleted PostgreSQL channel remained visible"
    );

    let now = chrono::DateTime::parse_from_rfc3339("2026-08-05T12:00:00Z")
        .expect("fixed timestamp")
        .with_timezone(&chrono::Utc);
    let task = ScheduledTask {
        id: uuid::Uuid::now_v7().to_string(),
        org_id: org_id.to_string(),
        name: format!("hosted-pg-task-{}", uniq()),
        description: Some("PostgreSQL serving parity proof".to_string()),
        status: ScheduledTaskStatus::Enabled,
        paused_until: None,
        schedule: ScheduleSpec {
            trigger: ScheduleTrigger::Interval {
                every_secs: 60,
                anchor_at: Some(now),
            },
            timezone: "UTC".to_string(),
            jitter_secs: 0,
            natural_language_hint: None,
        },
        target: ScheduledTaskSpec::Task {
            task_payload_json: serde_json::json!({"prompt": "hosted PostgreSQL proof"}),
        },
        concurrency_policy: ConcurrencyPolicy::Forbid,
        misfire_policy: MisfirePolicy::RunOnce,
        history_retention: HistoryRetention {
            max_runs: Some(3),
            max_age_days: Some(1),
        },
        next_fire_at: Some(now),
        last_fire_at: None,
        last_run_state: None,
        consecutive_failure_count: 0,
        timeout_secs: Some(300),
        notify_on_failure: true,
        created_at: now,
        updated_at: now,
        workspace_uid: None,
        repository_id: None,
        owner: None,
        retired_at: None,
    };
    let scheduled = ScheduledTasksStore::new(database.pool());
    scheduled.create_task(&task).await.expect("create PostgreSQL scheduled task");
    assert_eq!(
        scheduled
            .get_task(org_id, &task.id)
            .await
            .expect("get PostgreSQL scheduled task")
            .expect("scheduled task present"),
        task
    );
    assert_eq!(
        scheduled.due_now(now).await.expect("query due PostgreSQL tasks").len(),
        1
    );

    let run = ScheduledTaskRun {
        id: uuid::Uuid::now_v7().to_string(),
        scheduled_task_id: task.id.clone(),
        org_id: org_id.to_string(),
        fire_at: now,
        started_at: None,
        ended_at: None,
        state: RunState::Pending,
        target_session_id: None,
        target_task_id: None,
        error: None,
        skipped_reason: None,
        failure_reason: None,
        metadata_json: Some(serde_json::json!({"proof": true})),
        created_at: now,
    };
    scheduled.create_run(&run).await.expect("create PostgreSQL scheduled run");
    let extras = ScheduledTaskRunExtras {
        id: uuid::Uuid::now_v7().to_string(),
        run_id: run.id.clone(),
        org_id: org_id.to_string(),
        override_prompt: Some("one-off PostgreSQL prompt".to_string()),
        labels: vec!["postgres".to_string()],
        created_at: now,
    };
    scheduled
        .create_run_extras(&extras)
        .await
        .expect("create PostgreSQL run extras");
    assert_eq!(
        scheduled
            .get_run_extras(org_id, &run.id)
            .await
            .expect("get PostgreSQL run extras"),
        Some(extras)
    );
    scheduled
        .emit_wakeup_signal(org_id, Some(&task.id), WakeupKind::Trigger, now)
        .await
        .expect("emit PostgreSQL wakeup signal");
    let wakeups = scheduled
        .drain_wakeup_signals(org_id, now + chrono::Duration::seconds(1))
        .await
        .expect("transactionally drain PostgreSQL wakeup signals");
    assert_eq!(wakeups.len(), 1);
    scheduled
        .update_run_state(org_id, &run.id, RunState::Succeeded, Some(now), None)
        .await
        .expect("update PostgreSQL scheduled run");
    assert_eq!(
        scheduled.list_runs(org_id, &task.id, 10).await.expect("list runs").len(),
        1
    );
    assert_eq!(
        scheduled.delete_run(org_id, &run.id).await.expect("delete PostgreSQL run"),
        1
    );
    scheduled
        .delete_task(org_id, &task.id)
        .await
        .expect("disable PostgreSQL scheduled task");

    database.pool().close().await;
}

async fn admin_pool(url: &str) -> AnyPool {
    ensure_drivers();
    AnyPoolOptions::new()
        .max_connections(5)
        .connect(url)
        .await
        .unwrap_or_else(|e| panic!("DATABASE_URL set ({url}) but connecting failed: {e}"))
}

/// A pool whose connections pin the test schema's search_path (used for seeding +
/// readback on the OWNER/superuser connection).
async fn schema_pool(url: &str, names: &PgNames) -> AnyPool {
    ensure_drivers();
    let set_search_path = format!("SET search_path = {}", names.schema);
    AnyPoolOptions::new()
        .max_connections(4)
        .after_connect(move |conn, _meta| {
            let stmt = set_search_path.clone();
            Box::pin(async move {
                sqlx::query(&stmt).execute(conn).await?;
                Ok(())
            })
        })
        .connect(url)
        .await
        .unwrap_or_else(|e| panic!("connect with search_path failed: {e}"))
}

/// Rewrite the database name (the URL path segment) so the returned URL points at
/// `dbname` on the same host/credentials as `admin_url`.
fn url_with_database(admin_url: &str, dbname: &str) -> String {
    let (scheme, rest) = admin_url.split_once("://").expect("url has scheme");
    let (authority_and_path, query) = match rest.split_once('?') {
        Some((head, q)) => (head, Some(q)),
        None => (rest, None),
    };
    let authority = authority_and_path
        .rsplit_once('/')
        .map(|(a, _)| a)
        .unwrap_or(authority_and_path);
    match query {
        Some(q) => format!("{scheme}://{authority}/{dbname}?{q}"),
        None => format!("{scheme}://{authority}/{dbname}"),
    }
}

fn url_with_login(url: &str, role: &str, password: &str) -> String {
    let (scheme, rest) = url.split_once("://").expect("url has scheme");
    let host_and_db = rest.split_once('@').map_or(rest, |(_, tail)| tail);
    format!("{scheme}://{role}:{password}@{host_and_db}")
}

/// Keep the production data schema (`public`) while isolating PostgreSQL's
/// cluster-global roles and security schema for parallel integration tests.
fn shared_public_names() -> PgNames {
    let mut names = PgNames::with_suffix(&uniq());
    names.schema = "public".to_string();
    names
}

/// Turn the platform-created restricted worker role into a direct test login.
/// The authoritative migration itself owns every relation-local policy, grant,
/// sequence grant, and default-ACL revocation; this helper must not repair or
/// broaden that catalog contract.
async fn prepare_product_worker_login(admin: &AnyPool, url: &str, names: &PgNames) -> String {
    let delivery_worker = ah_local_db::hosted_session_delivery_worker_role(&names.worker)
        .expect("derive product delivery worker role");
    sqlx::raw_sql(&format!(
        "ALTER ROLE {worker} LOGIN PASSWORD '{password}'; \
         ALTER ROLE {worker} SET search_path = {schema}, public;",
        worker = delivery_worker,
        password = TEST_WORKER_PASSWORD,
        schema = names.schema,
    ))
    .execute(admin)
    .await
    .expect("make the exact worker role a direct restricted login");

    url_with_login(url, &delivery_worker, TEST_WORKER_PASSWORD)
}

/// Give the product-owned executor-gateway role (`ah-migrate` creates it as a
/// LOGIN role without a credential) a password, exactly as a deployment
/// provisions `AH_GATEWAY_DATABASE_URL` out of band, and return its URL.
async fn prepare_executor_gateway_login(admin: &AnyPool, url: &str, names: &PgNames) -> String {
    let gateway = ah_local_db::hosted_executor_gateway_role(&names.worker)
        .expect("derive product executor gateway role");
    sqlx::raw_sql(&format!(
        "ALTER ROLE {gateway} PASSWORD '{password}'; \
         ALTER ROLE {gateway} SET search_path = {schema}, public;",
        password = TEST_GATEWAY_PASSWORD,
        schema = names.schema,
    ))
    .execute(admin)
    .await
    .expect("give the executor gateway login a credential");
    url_with_login(url, &gateway, TEST_GATEWAY_PASSWORD)
}

/// Run the executor gateway's real startup probe
/// ([`ah_local_db::verify_executor_gateway_database`], what
/// `ah server executor-gateway` runs on `AH_GATEWAY_DATABASE_URL`) as `url`'s
/// login, and render the verdict.
async fn gateway_startup_probe(url: &str) -> String {
    let database = Database::connect_existing_postgres(url, &PoolConfig::default())
        .await
        .expect("connect a login to the converged fleet database");
    let verdict = match ah_local_db::verify_executor_gateway_database(&database).await {
        Ok(()) => "ok".to_string(),
        Err(error) => format!("refused: {error}"),
    };
    database.pool().close().await;
    verdict
}

/// Assert the platform migration interpreted the authentic product catalog via
/// its exact explicit registries. This is product-side integration coverage:
/// every registered relation must actually exist in the current product
/// schema, rather than being an optional platform-only fixture.
async fn assert_exact_product_rls_registry(admin: &AnyPool, names: &PgNames) {
    assert_eq!(OPTIONAL_TENANT_SCOPED_TABLES.len(), 23);
    assert_eq!(OPTIONAL_WORKER_CROSS_ORG_RLS_TABLES.len(), 19);
    assert_eq!(OPTIONAL_WORKER_DIRECT_TABLES.len(), 3);

    for table in OPTIONAL_TENANT_SCOPED_TABLES {
        let posture: Option<(bool, bool)> = sqlx::query_as(
            "SELECT c.relrowsecurity, c.relforcerowsecurity \
             FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = 'public' AND c.relname = $1 AND c.relkind IN ('r', 'p')",
        )
        .bind(*table)
        .fetch_optional(admin)
        .await
        .unwrap_or_else(|error| panic!("inspect product tenant relation {table}: {error}"));
        assert_eq!(
            posture,
            Some((true, true)),
            "registered product tenant relation {table} must exist with ENABLE+FORCE RLS"
        );
        let (exact_policy_count, applicable_policy_count): (i64, i64) = sqlx::query_as(
            "SELECT \
               COUNT(*) FILTER (WHERE p.polname = 'ah_tenant_isolation' \
                 AND p.polcmd = '*' AND p.polpermissive \
                 AND p.polroles = '{0}'::oid[] \
                 AND translate(pg_get_expr(p.polqual, p.polrelid), ' ()', '') \
                   IN (format('org_id::text=%s.current_org_id', $3), \
                       format('org_id=%s.current_org_id', $3)) \
                 AND translate(pg_get_expr(p.polwithcheck, p.polrelid), ' ()', '') \
                   IN (format('org_id::text=%s.current_org_id', $3), \
                       format('org_id=%s.current_org_id', $3)))::bigint, \
               COUNT(*) FILTER (WHERE p.polroles = '{0}'::oid[] \
                 OR EXISTS (SELECT 1 FROM unnest(p.polroles) policy_role \
                   WHERE pg_has_role(($2::name)::regrole::oid, policy_role, 'MEMBER')))::bigint \
             FROM pg_policy p WHERE p.polrelid = to_regclass('public.' || $1)",
        )
        .bind(*table)
        .bind(&names.request)
        .bind(&names.sec_schema)
        .fetch_one(admin)
        .await
        .expect("inspect exact request policy cardinality");
        assert_eq!(
            exact_policy_count, 1,
            "{table} must carry exactly one exact PUBLIC tenant policy"
        );
        assert_eq!(
            applicable_policy_count, 1,
            "{table} must expose only the exact tenant policy to the request role"
        );
    }

    for table in OPTIONAL_WORKER_CROSS_ORG_RLS_TABLES {
        let exact_policy: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM pg_policy p \
             WHERE p.polrelid = to_regclass('public.' || $1) \
               AND p.polname = 'ah_worker_cross_org' \
               AND p.polpermissive AND p.polcmd = '*' \
               AND p.polroles = ARRAY[($2::name)::regrole::oid] \
               AND COALESCE(pg_get_expr(p.polqual, p.polrelid), '') IN ('true', '(true)') \
               AND COALESCE(pg_get_expr(p.polwithcheck, p.polrelid), '') IN ('true', '(true)')",
        )
        .bind(*table)
        .bind(&names.worker)
        .fetch_one(admin)
        .await
        .expect("inspect exact worker policy");
        assert_eq!(
            exact_policy, 1,
            "{table} must carry the exact worker policy"
        );
        for privilege in ["SELECT", "INSERT", "UPDATE", "DELETE"] {
            let granted: bool =
                sqlx::query_scalar("SELECT has_table_privilege($1, 'public.' || $2, $3)")
                    .bind(&names.worker)
                    .bind(*table)
                    .bind(privilege)
                    .fetch_one(admin)
                    .await
                    .expect("inspect worker table privilege");
            assert!(granted, "worker lacks {privilege} on {table}");
        }

        let sequences: Vec<String> = sqlx::query_scalar(
            "SELECT CAST(sequence_class.relname AS TEXT) \
             FROM pg_class table_class \
             JOIN pg_namespace table_namespace ON table_namespace.oid = table_class.relnamespace \
             JOIN pg_attrdef column_default ON column_default.adrelid = table_class.oid \
             JOIN pg_depend dependency ON dependency.classid = 'pg_attrdef'::regclass \
               AND dependency.objid = column_default.oid \
               AND dependency.refclassid = 'pg_class'::regclass \
             JOIN pg_class sequence_class ON sequence_class.oid = dependency.refobjid \
               AND sequence_class.relkind = 'S' \
             WHERE table_namespace.nspname = 'public' AND table_class.relname = $1 \
             ORDER BY sequence_class.relname",
        )
        .bind(*table)
        .fetch_all(admin)
        .await
        .expect("inspect relation-owned sequences");
        for sequence in sequences {
            for privilege in ["USAGE", "SELECT"] {
                let granted: bool =
                    sqlx::query_scalar("SELECT has_sequence_privilege($1, 'public.' || $2, $3)")
                        .bind(&names.worker)
                        .bind(&sequence)
                        .bind(privilege)
                        .fetch_one(admin)
                        .await
                        .expect("inspect worker sequence privilege");
                assert!(
                    granted,
                    "worker lacks {privilege} on owned sequence {sequence}"
                );
            }
        }
    }

    for table in OPTIONAL_WORKER_DIRECT_TABLES {
        let rls_enabled: bool = sqlx::query_scalar(
            "SELECT c.relrowsecurity FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = 'public' AND c.relname = $1",
        )
        .bind(*table)
        .fetch_one(admin)
        .await
        .unwrap_or_else(|error| panic!("inspect direct worker relation {table}: {error}"));
        assert!(
            !rls_enabled,
            "direct worker relation {table} unexpectedly carries RLS"
        );
        for privilege in ["SELECT", "INSERT", "UPDATE", "DELETE"] {
            let granted: bool =
                sqlx::query_scalar("SELECT has_table_privilege($1, 'public.' || $2, $3)")
                    .bind(&names.worker)
                    .bind(*table)
                    .bind(privilege)
                    .fetch_one(admin)
                    .await
                    .expect("inspect direct worker privilege");
            assert!(
                granted,
                "worker lacks {privilege} on direct relation {table}"
            );
        }
    }

    let worker_sequences: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT CAST(sequence_class.relname AS TEXT), CAST(table_class.relname AS TEXT) \
         FROM pg_class sequence_class \
         JOIN pg_namespace sequence_namespace ON sequence_namespace.oid = sequence_class.relnamespace \
         LEFT JOIN pg_depend dependency ON dependency.refclassid = 'pg_class'::regclass \
           AND dependency.refobjid = sequence_class.oid \
           AND dependency.classid = 'pg_attrdef'::regclass \
         LEFT JOIN pg_attrdef column_default ON column_default.oid = dependency.objid \
         LEFT JOIN pg_class table_class ON table_class.oid = column_default.adrelid \
         WHERE sequence_namespace.nspname = 'public' AND sequence_class.relkind = 'S' \
           AND (has_sequence_privilege($1, sequence_class.oid, 'USAGE') \
             OR has_sequence_privilege($1, sequence_class.oid, 'SELECT')) \
         ORDER BY sequence_class.relname",
    )
    .bind(&names.worker)
    .fetch_all(admin)
    .await
    .expect("inspect complete worker sequence authority");
    for (sequence, owner_table) in worker_sequences {
        assert!(
            owner_table
                .as_deref()
                .is_some_and(|table| OPTIONAL_WORKER_CROSS_ORG_RLS_TABLES.contains(&table)),
            "worker has unexpected authority on sequence {sequence} owned by {owner_table:?}"
        );
    }
}

fn distinct_worker_config(
    names: &PgNames,
    request_url: &str,
    worker_url: Option<String>,
    maintenance_url: &str,
) -> ServerConfig {
    ServerConfig {
        database_path: request_url.to_string(),
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        jwt_issuers: Some(vec!["https://platform.agentharbor.test".to_string()]),
        jwt_audiences: Some(vec!["agent-harbor-rest".to_string()]),
        platform: PlatformConfig {
            enabled: true,
            serving_database_url: Some(request_url.to_string()),
            worker_database_url: worker_url,
            maintenance_database_url: Some(maintenance_url.to_string()),
            org_context_signer: Some(test_support::org_context_signer_for_tests()),
            sdk_token_key: ah_rest_server::sdk_auth::SdkTokenKey::from_bytes(&[0x5du8; 32]),
            executor_credential_key: ah_local_db::ExecutorCredentialKey::from_bytes(&[0x6eu8; 32]),
            sso_secrets_kek: Some(test_sso_kek()),
            ..Default::default()
        },
        hosted_pg_names: Some(names.clone()),
        ..Default::default()
    }
}

async fn restricted_backend_count(admin: &AnyPool, names: &PgNames, operation: &str) -> i64 {
    let delivery_worker = ah_local_db::hosted_session_delivery_worker_role(&names.worker)
        .expect("derive product delivery worker role");
    sqlx::query_scalar::<sqlx::Any, i64>(
        "SELECT COUNT(*) FROM pg_stat_activity \
         WHERE datname = current_database() AND usename IN ($1, $2, $3)",
    )
    .bind(&names.request)
    .bind(delivery_worker)
    .bind(test_support::maintenance_login_name(names))
    .fetch_one(admin)
    .await
    .unwrap_or_else(|error| panic!("inspect restricted backends after {operation}: {error}"))
}

async fn assert_no_restricted_backends(
    admin: &AnyPool,
    names: &PgNames,
    operation: &str,
    log: &mut TestLog,
) {
    // SQLx waits for client-side pool ownership to reach zero, but PostgreSQL's
    // graceful Terminate message has no backend acknowledgement. Under scheduler
    // pressure pg_stat_activity can therefore retain a just-closed backend for a
    // few milliseconds. Require the same exact-zero server-side state, with a
    // hard deadline that still catches a genuinely retained pool.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let restricted_backends = restricted_backend_count(admin, names, operation).await;
        log.record(format!(
            "{operation}: restricted_backends={restricted_backends}"
        ));
        if restricted_backends == 0 {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "{operation} must release request, worker, and maintenance pools; \
             {restricted_backends} PostgreSQL backends remain; log={}",
            log.path.display()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Create a fresh, empty database for one test and return its connection URL.
/// The one-shot migrator prepares this database's `public` schema before the
/// full prepared `Server` boot, so each test owns an isolated catalog.
async fn create_test_database(admin_url: &str, dbname: &str) -> String {
    let admin = admin_pool(admin_url).await;
    sqlx::raw_sql(format!("CREATE DATABASE {dbname}").as_str())
        .execute(&admin)
        .await
        .unwrap_or_else(|e| panic!("CREATE DATABASE {dbname} failed: {e}"));
    admin.close().await;
    url_with_database(admin_url, dbname)
}

/// Drop the fixture's platform schemas. Roles are released separately by
/// [`HostedFixture`], which is the only teardown path that also runs when a test
/// aborts.
///
/// `names.schema` is `public` for the private-database fixtures (see
/// [`shared_public_names`]); dropping it is harmless because the whole database
/// is dropped immediately afterwards, and `CASCADE` clears the product catalog
/// that would otherwise keep the fixture roles undroppable.
async fn teardown(admin: &AnyPool, names: &PgNames) {
    sqlx::raw_sql(&format!(
        "DROP SCHEMA IF EXISTS {schema} CASCADE; DROP SCHEMA IF EXISTS {sec} CASCADE;",
        schema = names.schema,
        sec = names.sec_schema,
    ))
    .execute(admin)
    .await
    .unwrap_or_else(|error| panic!("drop hosted fixture schemas: {error}"));
}

// ============================================================================
// Regression: an ABORTED hosted fixture must not poison the shared cluster.
// ============================================================================

/// Read the current member list of the cluster-global shared crypto executor.
///
/// Thin `.expect()` adapter over [`test_support::shared_crypto_executor_members`],
/// which is owned next to the grant it observes so both this binary and
/// `hosted_rls_boot.rs` assert on the SAME set.
async fn shared_crypto_executor_members(admin: &AnyPool, names: &PgNames) -> Vec<String> {
    test_support::shared_crypto_executor_members(admin, names)
        .await
        .expect("read shared crypto executor membership")
}

/// Every cluster-global role name one hosted fixture creates, for leak checks.
///
/// Derived from the platform's own destroy list rather than re-spelled here, so
/// a role added to the fixture footprint cannot silently escape the leak check.
fn fixture_role_names(names: &PgNames) -> Vec<String> {
    test_support::hosted_fixture_role_names(names).expect("derive hosted fixture role names")
}

/// Return which of `roles` still exist in the cluster.
async fn surviving_roles(admin: &AnyPool, roles: &[String]) -> Vec<String> {
    test_support::surviving_fixture_roles(admin, roles)
        .await
        .expect("probe fixture role survival")
}

/// Prepare one complete hosted fixture — the real one-shot migration plus the
/// restricted logins — inside the shared `DATABASE_URL` database.
///
/// This is the minimum that reproduces the cascade: the migration is what issues
/// `GRANT @CRYPTO_EXECUTOR@ TO @OWNER@`
/// (`platform/crates/ah-platform-api/src/schema/rls.sql:160`), and the login
/// preparation plus product policy convergence are what create the other five
/// cluster-global roles.
async fn prepare_shared_database_fixture(url: &str, names: &PgNames) {
    let admin = admin_pool(url).await;
    sqlx::raw_sql(&format!("CREATE SCHEMA IF NOT EXISTS {}", names.schema))
        .execute(&admin)
        .await
        .expect("create the fixture's isolated platform schema");
    run_migration(MigrationConfig {
        migration_database_url: url.to_string(),
        org_context_key: test_support::org_context_key_for_tests(),
        hosted_migrator: test_support::hosted_migrator_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("one-shot product + platform migration must succeed for a clean cluster");
    test_support::prepare_request_login(&admin, url, names).await;
    test_support::prepare_maintenance_login(&admin, url, names).await;
    admin.close().await;
}

/// `ah_crypto_executor` is deliberately cluster-global, and its posture audit
/// admits exactly ONE member: the owner currently under audit
/// (`platform/crates/ah-platform-api/src/security.rs:1724-1794`, violation
/// `OrgContextPosture("shared crypto executor role privileges or membership
/// drifted")`). That makes teardown part of the security contract, not
/// housekeeping: a fixture that aborts before tearing down leaves its own owner
/// enrolled, and then EVERY later hosted test fails with the same misleading
/// `MigrationError::PlatformMigration` — one real bug presenting as eleven.
///
/// This drives the cascade end to end. Fixture A runs the genuine one-shot
/// migration against the shared cluster, proves the poison is really present,
/// and then PANICS instead of tearing down — so only [`HostedFixture`]'s `Drop`
/// can clean up. Fixture B must then migrate cleanly and see itself as the sole
/// member of the shared executor.
#[tokio::test(flavor = "multi_thread")]
async fn aborted_hosted_fixture_does_not_poison_the_shared_crypto_executor() {
    let mut log = TestLog::new("aborted-fixture-does-not-poison");
    let url = postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let admin = admin_pool(&url).await;

    let aborted = PgNames::with_suffix(&uniq());
    let aborted_roles = fixture_role_names(&aborted);

    // Evidence the doomed fixture really established the shared-role state
    // before aborting. Without it, the post-abort absence assertions below
    // could pass vacuously against a fixture that never got set up.
    let evidence: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(Vec::new()));

    let abort_names = aborted.clone();
    let abort_url = url.clone();
    let abort_evidence = Arc::clone(&evidence);
    // Run the doomed fixture on its own OS thread with its own runtime. That
    // models a genuinely aborting test most faithfully — the panic unwinds the
    // whole fixture body, dropping the guard on the way out — and it keeps the
    // panic catchable here instead of failing THIS test.
    let aborting = std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build the doomed fixture's runtime")
            .block_on(async move {
                let _fixture =
                    HostedFixture::in_shared_database(&test_log_dir(), &abort_url, &abort_names);
                prepare_shared_database_fixture(&abort_url, &abort_names).await;
                let observer = admin_pool(&abort_url).await;
                let members = shared_crypto_executor_members(&observer, &abort_names).await;
                let roles = surviving_roles(&observer, &fixture_role_names(&abort_names)).await;
                observer.close().await;
                {
                    let mut evidence = abort_evidence.lock().expect("record abort evidence");
                    evidence.push(format!("pre_abort_crypto_members={members:?}"));
                    evidence.push(format!("pre_abort_roles={roles:?}"));
                }
                panic!("deliberate hosted fixture abort");
            })
    });
    let payload = aborting.join().expect_err("the deliberate fixture abort must unwind");
    let abort_message = payload
        .downcast_ref::<&str>()
        .map(|message| (*message).to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_default();
    assert!(
        abort_message.contains("deliberate hosted fixture abort"),
        "the fixture must abort on its deliberate panic, not on something else: \
         {abort_message:?}; log={}",
        log.path.display()
    );

    let recorded = evidence.lock().expect("read abort evidence").clone();
    for line in &recorded {
        log.record(line);
    }
    assert!(
        recorded
            .iter()
            .any(|line| line.starts_with("pre_abort_crypto_members=")
                && line.contains(&aborted.owner)),
        "the doomed fixture must really have enrolled its owner in the shared \
         crypto executor, otherwise this test proves nothing; evidence={recorded:?}; log={}",
        log.path.display()
    );
    assert!(
        recorded.iter().any(|line| line.starts_with("pre_abort_roles=")
            && aborted_roles.iter().all(|role| line.contains(role))),
        "the doomed fixture must really have created all seven cluster-global roles; \
         evidence={recorded:?}; log={}",
        log.path.display()
    );

    // The guard's `Drop` is the only teardown that ran. It must have left the
    // cluster exactly as it found it.
    let leaked_roles = surviving_roles(&admin, &aborted_roles).await;
    log.record(format!("post_abort_leaked_roles={leaked_roles:?}"));
    assert!(
        leaked_roles.is_empty(),
        "an aborted fixture must not leak cluster-global roles: {leaked_roles:?}; log={}",
        log.path.display()
    );
    let members_after_abort = shared_crypto_executor_members(&admin, &aborted).await;
    log.record(format!("post_abort_crypto_members={members_after_abort:?}"));
    assert!(
        !members_after_abort.contains(&aborted.owner),
        "an aborted fixture must not leave its owner in the cluster-global \
         {executor}: {members_after_abort:?}; log={}",
        log.path.display(),
        executor = aborted.crypto_executor,
    );
    let leaked_schemas: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM pg_namespace WHERE nspname IN ($1, $2)")
            .bind(&aborted.schema)
            .bind(&aborted.sec_schema)
            .fetch_one(&admin)
            .await
            .expect("probe aborted fixture schema survival");
    assert_eq!(
        leaked_schemas,
        0,
        "an aborted fixture must not leak its platform schemas; log={}",
        log.path.display()
    );

    // The real consequence: the NEXT hosted fixture boots. Before the fix this
    // failed inside the platform migration's posture audit with the opaque
    // `MigrationError::PlatformMigration`.
    let next = PgNames::with_suffix(&uniq());
    let mut next_fixture = HostedFixture::in_shared_database(&test_log_dir(), &url, &next);
    prepare_shared_database_fixture(&url, &next).await;
    let members_after_next = shared_crypto_executor_members(&admin, &next).await;
    log.record(format!(
        "next_fixture_crypto_members={members_after_next:?}"
    ));
    assert_eq!(
        members_after_next,
        vec![next.owner.clone()],
        "the shared crypto executor must admit exactly the current fixture owner; log={}",
        log.path.display()
    );

    next_fixture.release().await;
    let released = surviving_roles(&admin, &fixture_role_names(&next)).await;
    assert!(
        released.is_empty(),
        "the explicit release path must drop every fixture role: {released:?}; log={}",
        log.path.display()
    );
    admin.close().await;
}

fn bearer_for(user_id: &str, email: &str) -> String {
    bearer_with_org(user_id, email, None)
}

fn bearer_for_org(user_id: &str, email: &str, org_id: &str) -> String {
    bearer_with_org(user_id, email, Some(org_id))
}

fn bearer_with_org(user_id: &str, email: &str, org_id: Option<&str>) -> String {
    let config = trusted_jwt();
    let claims = AccessTokenClaims {
        sub: user_id.to_string(),
        email: email.to_string(),
        tenant_id: None,
        org_id: org_id.map(str::to_string),
        role: None,
        iss: config.issuer.clone(),
        aud: config.audience.clone(),
        exp: chrono::Utc::now().timestamp() + 900,
        iat: chrono::Utc::now().timestamp(),
    };
    format!("Bearer {}", create_access_token(&config, &claims).unwrap())
}

async fn create_user(pool: &AnyPool, email: &str) -> String {
    let user_id = uuid::Uuid::new_v4().to_string();
    let verified_type: String = sqlx::query_scalar(
        "SELECT data_type FROM information_schema.columns \
         WHERE table_schema = current_schema() AND table_name = 'users' \
           AND column_name = 'email_verified'",
    )
    .fetch_one(pool)
    .await
    .expect("inspect prepared users storage");
    let insert = if verified_type == "boolean" {
        "INSERT INTO users (id, email, name, email_verified) VALUES ($1, $2, $3, true)"
    } else {
        "INSERT INTO users (id, email, name, email_verified) VALUES ($1, $2, $3, 1)"
    };
    sqlx::query(insert)
        .bind(&user_id)
        .bind(email)
        .bind("Hosted Boot User")
        .execute(pool)
        .await
        .unwrap();
    user_id
}

/// Create an active org and add `owner_id` as `owner`. Returns the org id.
async fn create_org(pool: &AnyPool, slug: &str, owner_id: &str) -> String {
    let org_id = uuid::Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO orgs (id, name, slug, status, plan) \
         VALUES ($1::uuid, $2, $3, 'active', 'team')",
    )
    .bind(&org_id)
    .bind("Hosted Boot Org")
    .bind(slug)
    .execute(pool)
    .await
    .unwrap();
    let member_id = uuid::Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO org_members (id, org_id, user_id, role) VALUES ($1, $2::uuid, $3, 'owner')",
    )
    .bind(&member_id)
    .bind(&org_id)
    .bind(owner_id)
    .execute(pool)
    .await
    .unwrap();
    org_id
}

/// Create an org with a caller-selected UUID so cross-org switcher ordering is
/// deterministic in the production browser fixture.
async fn create_org_with_id(pool: &AnyPool, org_id: &str, slug: &str, owner_id: &str) -> String {
    sqlx::query(
        "INSERT INTO orgs (id, name, slug, status, plan) \
         VALUES ($1::uuid, $2, $3, 'active', 'team')",
    )
    .bind(org_id)
    .bind(format!("Hosted Boot Org {slug}"))
    .bind(slug)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO org_members (id, org_id, user_id, role) VALUES ($1, $2::uuid, $3, 'owner')",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(org_id)
    .bind(owner_id)
    .execute(pool)
    .await
    .unwrap();
    org_id.to_string()
}

/// Create one team and make `member_id` a live member. The explicit canonical
/// UUID exercises the same strict X-AH-Team representation used in production.
async fn create_team(
    pool: &AnyPool,
    org_id: &str,
    member_id: &str,
    team_id: &str,
    name: &str,
    slug: &str,
    status: &str,
) -> String {
    sqlx::query(
        "INSERT INTO teams (id, org_id, name, slug, status) \
         VALUES ($1, $2::uuid, $3, $4, $5)",
    )
    .bind(team_id)
    .bind(org_id)
    .bind(name)
    .bind(slug)
    .bind(status)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO team_members (id, team_id, org_id, user_id, role, status) \
         VALUES ($1, $2, $3::uuid, $4, 'member', 'active')",
    )
    .bind(format!("membership-{}", uniq()))
    .bind(team_id)
    .bind(org_id)
    .bind(member_id)
    .execute(pool)
    .await
    .unwrap();
    team_id.to_string()
}

fn run_git(repo_root: &std::path::Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(repo_root)
        .reliable_output()
        .expect("run git command for hosted repository fixture");
    assert!(
        output.status.success(),
        "git {args:?} failed with status {} stdout={} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn create_repository_fixture(root: &std::path::Path, marker: &str) -> std::path::PathBuf {
    let repo_root = root.join(format!("{marker}-repo"));
    fs::create_dir_all(repo_root.join("src")).expect("create hosted repository fixture");
    fs::write(
        repo_root.join("README.md"),
        format!("# {marker} hosted repository\n"),
    )
    .expect("write hosted repository README");
    fs::write(
        repo_root.join("src").join("main.rs"),
        format!("fn main() {{ println!(\"{marker}\"); }}\n"),
    )
    .expect("write hosted repository source");

    run_git(&repo_root, &["init", "--quiet", "--initial-branch=main"]);
    run_git(
        &repo_root,
        &["config", "user.email", "hosted-repo@example.test"],
    );
    run_git(&repo_root, &["config", "user.name", "Hosted Repo"]);
    run_git(&repo_root, &["add", "."]);
    run_git(&repo_root, &["commit", "--quiet", "-m", "hosted fixture"]);
    let feature_branch = format!("{marker}-feature");
    run_git(&repo_root, &["branch", &feature_branch]);
    repo_root
}

#[derive(Debug)]
struct TeamDashboardFixture {
    task_id: String,
    session_id: String,
    executor_ids: Vec<String>,
}

async fn hosted_browser_json(
    client: &reqwest::Client,
    base: &str,
    raw_session: &str,
    path: &str,
    selected_team: Option<&str>,
) -> (StatusCode, serde_json::Value) {
    let mut request =
        client.get(format!("{base}{path}")).header("host", "agent-harbor.com").header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        );
    if let Some(team) = selected_team {
        request = request.header("X-AH-Team", team);
    }
    let response = request.send().await.expect("hosted browser API request");
    let status = response.status();
    let body = response.json().await.expect("hosted browser API JSON");
    (status, body)
}

/// Seed distinct product-owned task/session rows for one team in the public
/// ah-local-db schema. Membership lives in the platform schema; the shared UUID
/// org/team ids are the join between the two production surfaces.
async fn seed_team_dashboard_fixture(
    pool: &AnyPool,
    org_id: &str,
    team_id: &str,
    marker: &str,
    executor_count: usize,
) -> TeamDashboardFixture {
    sqlx::query(
        "INSERT INTO orgs (id, name, slug, status) \
         VALUES ($1::uuid, $2, $3, 'active') ON CONFLICT(id) DO NOTHING",
    )
    .bind(org_id)
    .bind(format!("Dashboard {marker}"))
    .bind(format!("dashboard-{marker}"))
    .execute(pool)
    .await
    .expect("seed product org");

    let task_id = format!("task-{marker}-{}", uniq());
    let session_id = format!("session-{marker}-{}", uniq());
    sqlx::query(
        "INSERT INTO tasks (id, org_id, team_id, prompt, status, created_at, updated_at) \
         VALUES ($1, $2::uuid, $3, $4, 'running', NOW(), NOW())",
    )
    .bind(&task_id)
    .bind(org_id)
    .bind(team_id)
    .bind(format!("{marker} selected-team task"))
    .execute(pool)
    .await
    .expect("seed team task");
    sqlx::query(
        "INSERT INTO sessions (id, org_id, team_id, task_id, status, started_at) \
         VALUES ($1, $2::uuid, $3, $4, 'running', NOW())",
    )
    .bind(&session_id)
    .bind(org_id)
    .bind(team_id)
    .bind(&task_id)
    .execute(pool)
    .await
    .expect("seed team session");
    sqlx::query(
        "INSERT INTO task_launch_params \
         (org_id, team_id, session_id, prompt, browser_automation) \
         VALUES ($1::uuid, $2, $3, $4, 1)",
    )
    .bind(org_id)
    .bind(team_id)
    .bind(&session_id)
    .bind(format!("{marker} selected-team session"))
    .execute(pool)
    .await
    .expect("seed team session launch parameters");

    // The native EventSource and raw conversation proof read this exact event
    // through the production SessionStore. Keeping it in the durable event log
    // proves a cross-org selected session remains interactive beyond list APIs.
    let native_event_marker = format!("{marker} cross-org selected-team native event");
    let event = ApiSessionEvent::error(native_event_marker, 1_800_000_000_000);
    sqlx::query(
        "INSERT INTO session_events (session_id, seq, kind, payload, created_at) \
         VALUES ($1, 1, 'error', $2, $3)",
    )
    .bind(&session_id)
    .bind(serde_json::to_string(&event).expect("serialize seeded session event"))
    .bind(chrono::Utc::now().to_rfc3339())
    .execute(pool)
    .await
    .expect("seed durable selected-team native event");

    TeamDashboardFixture {
        task_id,
        session_id,
        executor_ids: (0..executor_count)
            .map(|index| format!("byo-{marker}-{index}-{}", uniq()))
            .collect(),
    }
}

/// Seed a team-owned session whose caller-chosen id exercises Axum's encoded
/// path-parameter semantics (for example, an id containing `/` addressed as
/// `%2F`). The public REST client percent-encodes every session-id segment, so
/// these ids are part of the supported transport contract even though the usual
/// generated ids contain only UUID-safe characters.
async fn seed_team_session_with_id(
    pool: &AnyPool,
    org_id: &str,
    team_id: &str,
    session_id: &str,
    marker: &str,
) -> String {
    let task_id = format!("task-{marker}-{}", uniq());
    sqlx::query(
        "INSERT INTO tasks (id, org_id, team_id, prompt, status, created_at, updated_at) \
         VALUES ($1, $2::uuid, $3, $4, 'running', NOW(), NOW())",
    )
    .bind(&task_id)
    .bind(org_id)
    .bind(team_id)
    .bind(format!("{marker} encoded-id task"))
    .execute(pool)
    .await
    .expect("seed encoded-id task");
    sqlx::query(
        "INSERT INTO sessions (id, org_id, team_id, task_id, status, started_at) \
         VALUES ($1, $2::uuid, $3, $4, 'running', NOW())",
    )
    .bind(session_id)
    .bind(org_id)
    .bind(team_id)
    .bind(&task_id)
    .execute(pool)
    .await
    .expect("seed encoded-id session");
    sqlx::query(
        "INSERT INTO task_launch_params \
         (org_id, team_id, session_id, prompt, browser_automation) \
         VALUES ($1::uuid, $2, $3, $4, 1)",
    )
    .bind(org_id)
    .bind(team_id)
    .bind(session_id)
    .bind(format!("{marker} encoded-id session"))
    .execute(pool)
    .await
    .expect("seed encoded-id session launch parameters");

    task_id
}

async fn remove_team_session_with_id_fixture(pool: &AnyPool, session_id: &str, task_id: &str) {
    sqlx::query("DELETE FROM task_launch_params WHERE session_id = $1")
        .bind(session_id)
        .execute(pool)
        .await
        .expect("remove encoded-id session launch parameters");
    sqlx::query("DELETE FROM sessions WHERE id = $1")
        .bind(session_id)
        .execute(pool)
        .await
        .expect("remove encoded-id session");
    sqlx::query("DELETE FROM tasks WHERE id = $1")
        .bind(task_id)
        .execute(pool)
        .await
        .expect("remove encoded-id task");
}

async fn seed_live_byo_gateways(
    pool: &AnyPool,
    fixture: &TeamDashboardFixture,
    org_id: &str,
    team_id: &str,
    serial_prefix: char,
) {
    for (index, executor_id) in fixture.executor_ids.iter().enumerate() {
        seed_live_byo_gateway(
            pool,
            executor_id,
            &format!("gateway-{}", uniq()),
            org_id,
            team_id,
            &format!("{serial_prefix}{index:03x}"),
        )
        .await;
    }
}

/// Seed one managed_executors row for an org; returns its id.
async fn add_executor(pool: &AnyPool, org_id: &str) -> String {
    let id = format!("exec-{}", uniq());
    sqlx::query(
        "INSERT INTO managed_executors \
         (id, org_id, machine_class, os, cpu_arch, region, status, per_second_rate_micros, provisioned_at) \
         VALUES ($1, $2::uuid, 'standard', 'linux', 'x86_64', 'us-east', 'running', 139, NOW())",
    )
    .bind(&id)
    .bind(org_id)
    .execute(pool)
    .await
    .unwrap();
    id
}

async fn body_json(body: Body) -> serde_json::Value {
    let bytes = axum::body::to_bytes(body, 1 << 20).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

async fn hosted_catalog_fingerprint(pool: &AnyPool, names: &PgNames) -> String {
    sqlx::query_scalar(
        "SELECT jsonb_build_object( \
           'columns', COALESCE(( \
             SELECT jsonb_agg(jsonb_build_array(table_schema, table_name, column_name, \
                                                ordinal_position, data_type, is_nullable, \
                                                COALESCE(column_default, '')) \
                              ORDER BY table_schema, table_name, ordinal_position) \
             FROM information_schema.columns \
             WHERE table_schema IN ('public', $1, $2) \
           ), '[]'::jsonb), \
           'indexes', COALESCE(( \
             SELECT jsonb_agg(jsonb_build_array(schemaname, tablename, indexname, indexdef) \
                              ORDER BY schemaname, tablename, indexname) \
             FROM pg_indexes WHERE schemaname IN ('public', $1, $2) \
           ), '[]'::jsonb), \
           'constraints', COALESCE(( \
             SELECT jsonb_agg(jsonb_build_array(n.nspname, r.relname, c.conname, \
                                                pg_get_constraintdef(c.oid, true)) \
                              ORDER BY n.nspname, r.relname, c.conname) \
             FROM pg_constraint c \
             JOIN pg_class r ON r.oid = c.conrelid \
             JOIN pg_namespace n ON n.oid = r.relnamespace \
             WHERE n.nspname IN ('public', $1, $2) \
           ), '[]'::jsonb), \
           'triggers', COALESCE(( \
             SELECT jsonb_agg(jsonb_build_array(trigger_schema, event_object_table, trigger_name, \
                                                event_manipulation, action_timing, action_statement) \
                              ORDER BY trigger_schema, event_object_table, trigger_name, \
                                       event_manipulation) \
             FROM information_schema.triggers \
             WHERE trigger_schema IN ('public', $1, $2) \
           ), '[]'::jsonb), \
           'policies', COALESCE(( \
             SELECT jsonb_agg(jsonb_build_array(schemaname, tablename, policyname, permissive, \
                                                roles::text, cmd, COALESCE(qual, ''), \
                                                COALESCE(with_check, '')) \
                              ORDER BY schemaname, tablename, policyname) \
             FROM pg_policies WHERE schemaname IN ('public', $1, $2) \
           ), '[]'::jsonb), \
           'functions', COALESCE(( \
             SELECT jsonb_agg(jsonb_build_array(n.nspname, p.proname, \
                                                pg_get_function_identity_arguments(p.oid), \
                                                pg_get_functiondef(p.oid), \
                                                p.proowner::regrole::text, COALESCE(p.proacl::text, '')) \
                              ORDER BY n.nspname, p.proname, \
                                       pg_get_function_identity_arguments(p.oid)) \
             FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
             WHERE n.nspname IN ('public', $1, $2) \
           ), '[]'::jsonb), \
           'roles', COALESCE(( \
             SELECT jsonb_agg(jsonb_build_array(rolname, rolsuper, rolinherit, rolcreaterole, \
                                                rolcreatedb, rolcanlogin, rolreplication, \
                                                rolbypassrls, COALESCE(rolconfig::text, '')) \
                              ORDER BY rolname) \
             FROM pg_roles WHERE rolname IN ($3, $4, $5, $6, $7) \
           ), '[]'::jsonb), \
           'role_memberships', COALESCE(( \
             SELECT jsonb_agg(jsonb_build_array(granted.rolname, member.rolname, \
                                                membership.admin_option) \
                              ORDER BY granted.rolname, member.rolname) \
             FROM pg_auth_members membership \
             JOIN pg_roles granted ON granted.oid = membership.roleid \
             JOIN pg_roles member ON member.oid = membership.member \
             WHERE granted.rolname IN ($3, $4, $5, $6, $7) \
                OR member.rolname IN ($3, $4, $5, $6, $7) \
           ), '[]'::jsonb), \
           'migrations', COALESCE(( \
             SELECT jsonb_agg(jsonb_build_array(version, description, success, encode(checksum, 'hex')) \
                              ORDER BY version) \
             FROM public.ah_schema_migrations \
           ), '[]'::jsonb) \
         )::text",
    )
    .bind(&names.schema)
    .bind(&names.sec_schema)
    .bind(&names.owner)
    .bind(&names.request)
    .bind(&names.worker)
    .bind(&names.maintenance)
    .bind(test_support::maintenance_login_name(names))
    .fetch_one(pool)
    .await
    .expect("snapshot hosted product/platform catalog")
}

/// The 32-byte test KEK (fixed, NEVER production) — mirrors
/// `AccessPointConfig::test_sso_kek`.
fn test_sso_kek() -> (Vec<u8>, String) {
    (vec![0x42u8; 32], "hosted-boot-test-kek-v1".to_string())
}

/// Boot the SHARED forced-RLS hosted serving cell through the SAME path the
/// `ah-rest-server` real-hosted boot uses, with a dedicated `ah_request` serving
/// pool + the maintenance pool. Then wrap the cell router with the front-door
/// layer EXACTLY as `Server::build_app`'s real-hosted branch does, returning the
/// served app + the cell (for the RLS-alone probe + state assertions).
async fn boot_unified_app(url: &str, names: &PgNames) -> (Router, HostedCell) {
    run_migration(MigrationConfig {
        migration_database_url: url.to_string(),
        org_context_key: test_support::org_context_key_for_tests(),
        hosted_migrator: test_support::hosted_migrator_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("product/platform one-shot preparation must succeed");

    // Provision the request-role login, then boot the full production shape with a
    // dedicated request-role serving pool + the maintenance pool.
    let admin = admin_pool(url).await;
    let serving_url = test_support::prepare_request_login(&admin, url, names).await;
    let maintenance_url = test_support::prepare_maintenance_login(&admin, url, names).await;
    let worker_url = prepare_product_worker_login(&admin, url, names).await;
    let params = PreparedHostedServingParams {
        serving_url,
        maintenance_url,
        worker_url,
        org_context_hmac_key: test_support::TEST_ORG_CONTEXT_KEY.to_vec(),
        jwt_config: trusted_jwt(),
        sso_kek: test_sso_kek(),
        names: Some(names.clone()),
        accrual_interval: Duration::from_secs(60),
        drain_interval: Duration::from_secs(60),
        billing_client_override: None,
        // TPWI M20a: the default-closed third-party posture, so this fixture
        // asserts the same prepared-serving sequence it always did. The asking
        // case is driven by the platform suite's
        // `t_arming_the_interlock_refuses_on_the_unwritten_planes`.
        third_party_flags: ThirdPartyFeatureFlagRequest::none(),
        third_party_harness_dir: None,
        // TPWI M29 unit B5: the same API-contract source `server.rs`'s
        // production boot declares, so this fixture keeps asserting the
        // production shape. With no BYOS flag asked for, `arm` short-circuits
        // before resolving it, so nothing is run and the timings are unchanged.
        third_party_api_contract: ApiContractAttestationSource::MeasuredInProcess,
        relay_store_topology: RelayStoreTopology::SingleReplica,
    };
    let cell = boot_prepared_hosted_serving_cell(params).await.expect(
        "ah-rest-server hosted boot must succeed with a dedicated request-role serving pool",
    );

    // Wrap with the front-door layer exactly as `Server::build_app` does for the
    // real-hosted branch: production config + the JWT-derived signing key.
    let signing_key = derive_signing_key(TEST_JWT_SECRET.as_bytes());
    let front_door = FrontDoorConfig::production(DEFAULT_CANONICAL_ORIGIN.to_string(), signing_key);
    let app = front_door_layer(front_door, cell.router.clone());
    (app, cell)
}

fn due_worker_task(
    org_id: &str,
    marker: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> ScheduledTask {
    ScheduledTask {
        id: format!("worker-schedule-{marker}-{}", uniq()),
        org_id: org_id.to_string(),
        name: format!("worker-schedule-{marker}-{}", uniq()),
        description: Some("restricted worker cross-org proof".to_string()),
        status: ScheduledTaskStatus::Enabled,
        paused_until: None,
        schedule: ScheduleSpec {
            trigger: ScheduleTrigger::Interval {
                every_secs: 60,
                anchor_at: Some(now),
            },
            timezone: "UTC".to_string(),
            jitter_secs: 0,
            natural_language_hint: None,
        },
        target: ScheduledTaskSpec::Task {
            task_payload_json: serde_json::json!({"prompt": marker}),
        },
        concurrency_policy: ConcurrencyPolicy::Forbid,
        misfire_policy: MisfirePolicy::RunOnce,
        history_retention: HistoryRetention {
            max_runs: Some(3),
            max_age_days: Some(1),
        },
        next_fire_at: Some(now),
        last_fire_at: None,
        last_run_state: None,
        consecutive_failure_count: 0,
        timeout_secs: Some(300),
        notify_on_failure: false,
        created_at: now,
        updated_at: now,
        workspace_uid: None,
        repository_id: None,
        owner: None,
        retired_at: None,
    }
}

// This proves the registered tenant-global background boundary. It is not a
// claim that currently unregistered product/Admin tables are production-ready;
// those remain a separate catalog and authority milestone.
#[tokio::test(flavor = "multi_thread")]
async fn test_real_hosted_background_worker_is_distinct_fail_closed_and_cross_org() {
    let mut log = TestLog::new("background-worker-delivery-recovery");
    let admin_url = postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("hostedworker_{}", uniq());
    let url = create_test_database(&admin_url, &dbname).await;
    let admin = admin_pool(&url).await;
    let names = shared_public_names();
    // Guard the cluster-global footprint from here on: an abort after this
    // point must still release it (see `HostedFixture`).
    let mut fixture = HostedFixture::with_database(&test_log_dir(), &admin_url, &dbname, &names);

    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_key: test_support::org_context_key_for_tests(),
        hosted_migrator: test_support::hosted_migrator_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("prepare additive product catalog and platform roles");
    assert_exact_product_rls_registry(&admin, &names).await;

    let request_url = test_support::prepare_request_login(&admin, &url, &names).await;
    let maintenance_url = test_support::prepare_maintenance_login(&admin, &url, &names).await;
    let worker_url = prepare_product_worker_login(&admin, &url, &names).await;

    let wrong_key_error = match boot_prepared_hosted_serving_cell(PreparedHostedServingParams {
        serving_url: request_url.clone(),
        maintenance_url: maintenance_url.clone(),
        worker_url: worker_url.clone(),
        org_context_hmac_key: vec![0x7f; 32],
        jwt_config: trusted_jwt(),
        sso_kek: test_sso_kek(),
        names: Some(names.clone()),
        accrual_interval: Duration::from_secs(60),
        drain_interval: Duration::from_secs(60),
        billing_client_override: None,
        third_party_flags: ThirdPartyFeatureFlagRequest::none(),
        third_party_harness_dir: None,
        third_party_api_contract: ApiContractAttestationSource::MeasuredInProcess,
        relay_store_topology: RelayStoreTopology::SingleReplica,
    })
    .await
    {
        Ok(cell) => {
            cell.shutdown().await.expect("unexpected cell shutdown");
            panic!("prepared serving accepted a signer that differs from migration")
        }
        Err(error) => error,
    };
    assert!(
        wrong_key_error
            .to_string()
            .contains("signer does not match the prepared database verifier"),
        "wrong key did not fail closed precisely: {wrong_key_error}"
    );

    let missing_error = match DefaultServerDependencies::new(distinct_worker_config(
        &names,
        &request_url,
        None,
        &maintenance_url,
    ))
    .await
    {
        Ok(_) => panic!("real-hosted dependencies accepted a missing worker credential"),
        Err(error) => error,
    };
    assert!(
        missing_error.to_string().contains("AH_WORKER_DATABASE_URL"),
        "missing worker failure was not explicit: {missing_error:#}"
    );

    let aliased_error = match DefaultServerDependencies::new(distinct_worker_config(
        &names,
        &request_url,
        Some(request_url.clone()),
        &maintenance_url,
    ))
    .await
    {
        Ok(_) => panic!("real-hosted dependencies accepted the request login as worker"),
        Err(error) => error,
    };
    assert!(
        aliased_error.to_string().contains("worker database principal"),
        "request-as-worker failure was not explicit: {aliased_error:#}"
    );

    sqlx::raw_sql("DROP POLICY ah_worker_cross_org ON public.channels")
        .execute(&admin)
        .await
        .expect("remove one required worker policy");
    let policy_error = match DefaultServerDependencies::new(distinct_worker_config(
        &names,
        &request_url,
        Some(worker_url.clone()),
        &maintenance_url,
    ))
    .await
    {
        Ok(_) => panic!("real-hosted dependencies accepted a missing worker policy"),
        Err(error) => error,
    };
    assert!(
        policy_error.to_string().contains("channels")
            && policy_error.to_string().contains("explicit ALL"),
        "missing worker policy failure was not explicit: {policy_error:#}"
    );
    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_key: test_support::org_context_key_for_tests(),
        hosted_migrator: test_support::hosted_migrator_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("authoritative migration repairs missing exact worker policy");

    sqlx::raw_sql(&format!(
        "REVOKE SELECT ON TABLE public.start_token_uses FROM {}",
        names.worker
    ))
    .execute(&admin)
    .await
    .expect("remove one required direct worker grant");
    let grant_error = match DefaultServerDependencies::new(distinct_worker_config(
        &names,
        &request_url,
        Some(worker_url.clone()),
        &maintenance_url,
    ))
    .await
    {
        Ok(_) => panic!("real-hosted dependencies accepted a missing direct worker grant"),
        Err(error) => error,
    };
    assert!(
        grant_error.to_string().contains("start_token_uses"),
        "missing worker grant failure was not explicit: {grant_error:#}"
    );
    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_key: test_support::org_context_key_for_tests(),
        hosted_migrator: test_support::hosted_migrator_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("authoritative migration repairs missing exact direct grant");

    let delivery_worker = ah_local_db::hosted_session_delivery_worker_role(&names.worker)
        .expect("derive product delivery worker role");
    let drift_role = format!("delivery_drift_{}", uniq());
    sqlx::raw_sql(&format!(
        "CREATE ROLE {drift_role} NOLOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE \
           INHERIT NOREPLICATION NOBYPASSRLS; \
         GRANT {drift_role} TO {delivery_worker}"
    ))
    .execute(&admin)
    .await
    .expect("inject delivery worker membership drift");
    let role_drift_error = match DefaultServerDependencies::new(distinct_worker_config(
        &names,
        &request_url,
        Some(worker_url.clone()),
        &maintenance_url,
    ))
    .await
    {
        Ok(_) => panic!("real-hosted dependencies accepted delivery worker membership drift"),
        Err(error) => error,
    };
    assert!(
        role_drift_error.to_string().contains("unsafe attributes or memberships"),
        "delivery role drift failure was not explicit: {role_drift_error:#}"
    );
    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_key: test_support::org_context_key_for_tests(),
        hosted_migrator: test_support::hosted_migrator_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("authoritative migration repairs delivery worker membership drift");

    sqlx::raw_sql(&format!(
        "GRANT SELECT ON TABLE public.session_delivery_operations, \
           public.feedback_requests TO {drift_role}"
    ))
    .execute(&admin)
    .await
    .expect("inject unexpected durable-delivery ACLs");
    let acl_drift_error = match DefaultServerDependencies::new(distinct_worker_config(
        &names,
        &request_url,
        Some(worker_url.clone()),
        &maintenance_url,
    ))
    .await
    {
        Ok(_) => panic!("real-hosted dependencies accepted unexpected delivery ACLs"),
        Err(error) => error,
    };
    assert!(
        acl_drift_error
            .to_string()
            .contains("durable session-delivery posture is unsafe"),
        "delivery ACL drift failure was not explicit: {acl_drift_error:#}"
    );
    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_key: test_support::org_context_key_for_tests(),
        hosted_migrator: test_support::hosted_migrator_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("authoritative migration repairs unexpected delivery ACLs");
    sqlx::query(&format!("DROP ROLE {drift_role}"))
        .execute(&admin)
        .await
        .expect("drop repaired delivery membership fixture role");

    sqlx::query(&format!(
        "CREATE POLICY ah_unexpected_delivery_bypass ON public.feedback_requests \
         TO {delivery_worker} USING (true) WITH CHECK (true)"
    ))
    .execute(&admin)
    .await
    .expect("inject source-policy drift");
    let source_drift_error = match DefaultServerDependencies::new(distinct_worker_config(
        &names,
        &request_url,
        Some(worker_url.clone()),
        &maintenance_url,
    ))
    .await
    {
        Ok(_) => panic!("real-hosted dependencies accepted an extra source policy"),
        Err(error) => error,
    };
    assert!(
        source_drift_error
            .to_string()
            .contains("lacks exact forced-RLS policies/grants"),
        "source policy drift failure was not explicit: {source_drift_error:#}"
    );
    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_key: test_support::org_context_key_for_tests(),
        hosted_migrator: test_support::hosted_migrator_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("authoritative migration repairs source-policy drift");

    sqlx::raw_sql(&format!(
        "GRANT SELECT ON TABLE public.audit_events TO {}; \
         GRANT UPDATE ON SEQUENCE public.audit_events_id_seq TO PUBLIC",
        names.worker
    ))
    .execute(&admin)
    .await
    .expect("inject approval-audit table and sequence ACL drift");
    let audit_drift_error = match DefaultServerDependencies::new(distinct_worker_config(
        &names,
        &request_url,
        Some(worker_url.clone()),
        &maintenance_url,
    ))
    .await
    {
        Ok(_) => panic!("real-hosted dependencies accepted approval-audit ACL drift"),
        Err(error) => error,
    };
    assert!(
        audit_drift_error
            .to_string()
            .contains("lacks exact write-only worker authority"),
        "approval-audit ACL drift failure was not explicit: {audit_drift_error:#}"
    );
    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_key: test_support::org_context_key_for_tests(),
        hosted_migrator: test_support::hosted_migrator_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("authoritative migration repairs approval-audit ACL drift");

    // Seed a consumer-acknowledged feedback operation before server startup.
    // Startup recovery must complete its feedback row, SQL history, and
    // projection checkpoint through the restricted delivery worker without a
    // structured subscriber or an AHR writer registry.
    let recovery_org = uuid::Uuid::new_v4().to_string();
    let recovery_task = format!("delivery-recovery-task-{}", uniq());
    let recovery_session = format!("delivery-recovery-session-{}", uniq());
    sqlx::query(
        "INSERT INTO orgs (id, name, slug, status) \
         VALUES ($1::uuid, 'Delivery recovery', $2, 'active')",
    )
    .bind(&recovery_org)
    .bind(format!("delivery-recovery-{}", uniq()))
    .execute(&admin)
    .await
    .expect("seed recovery org");
    sqlx::query(
        "INSERT INTO tasks (id, org_id, prompt, status, created_at, updated_at) \
         VALUES ($1, $2::uuid, 'recover acknowledged delivery', 'running', NOW(), NOW())",
    )
    .bind(&recovery_task)
    .bind(&recovery_org)
    .execute(&admin)
    .await
    .expect("seed recovery task");
    sqlx::query(
        "INSERT INTO sessions (id, org_id, task_id, status, started_at) \
         VALUES ($1, $2::uuid, $3, 'running', NOW())",
    )
    .bind(&recovery_session)
    .bind(&recovery_org)
    .bind(&recovery_task)
    .execute(&admin)
    .await
    .expect("seed recovery session");
    let recovery_feedback_id: i64 = sqlx::query_scalar(
        "INSERT INTO feedback_requests \
           (task_id, feedback_type, question, status, org_id, session_id) \
         VALUES ($1, 'question', 'recover me?', 'pending', $2::uuid, $3) \
         RETURNING id::bigint",
    )
    .bind(&recovery_task)
    .bind(&recovery_org)
    .bind(&recovery_session)
    .fetch_one(&admin)
    .await
    .expect("seed recovery feedback request");
    let startup_operation_id = format!("startup-recovery-{}", uniq());
    let startup_event = ApiSessionEvent::log(
        ah_rest_api_contract::SessionLogLevel::Info,
        "user: acknowledged before restart".to_string(),
        None,
        77,
    );
    let startup_payload = serde_json::to_string(&startup_event).expect("serialize startup event");
    let startup_kind = serde_json::from_str::<serde_json::Value>(&startup_payload)
        .expect("decode startup event")
        .get("type")
        .and_then(serde_json::Value::as_str)
        .expect("startup event type")
        .to_string();
    let recovery_store = SessionDeliveryStore::new(&admin);
    recovery_store
        .enqueue(&NewSessionDelivery {
            operation_id: startup_operation_id.clone(),
            session_id: recovery_session.clone(),
            org_id: recovery_org.clone(),
            message: "acknowledged before restart".to_string(),
            idempotency_key: "feedback:acknowledged before restart".to_string(),
            events: vec![SessionDeliveryEvent {
                kind: startup_kind,
                payload: startup_payload,
            }],
            completion: SessionDeliveryCompletion::Feedback {
                feedback_id: recovery_feedback_id,
                response_json: serde_json::to_string("yes").expect("serialize feedback answer"),
                response_comment: Some("durably acknowledged".to_string()),
                responder_user_id: Some("recovery-user".to_string()),
            },
        })
        .await
        .expect("enqueue startup recovery operation");
    assert!(matches!(
        recovery_store.claim(&startup_operation_id, "crashed-startup-worker", 30).await,
        Ok(SessionDeliveryClaim::Send(_))
    ));
    recovery_store
        .mark_in_flight(&startup_operation_id, "crashed-startup-worker")
        .await
        .expect("mark startup recovery operation in flight");
    recovery_store
        .mark_acknowledged(&startup_operation_id, "crashed-startup-worker")
        .await
        .expect("acknowledge startup recovery operation");

    let dependencies = DefaultServerDependencies::new(distinct_worker_config(
        &names,
        &request_url,
        Some(worker_url),
        &maintenance_url,
    ))
    .await
    .expect("exact direct restricted worker must pass dependency boot");
    let (state, abort_handles) = dependencies.into_state_with_abort_handles();

    let startup_operation = recovery_store
        .get(&startup_operation_id)
        .await
        .expect("read startup-recovered operation")
        .expect("startup-recovered operation exists");
    let (feedback_status, feedback_response, feedback_comment, feedback_responder): (
        String,
        Option<String>,
        Option<String>,
        Option<String>,
    ) = sqlx::query_as(
        "SELECT status, response::text, response_comment, responder_user_id \
         FROM feedback_requests WHERE id = $1",
    )
    .bind(recovery_feedback_id)
    .fetch_one(&admin)
    .await
    .expect("read startup-recovered feedback");
    let startup_history_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM session_events WHERE delivery_operation_id = $1")
            .bind(&startup_operation_id)
            .fetch_one(&admin)
            .await
            .expect("count startup-recovered history");
    log.record(format!(
        "startup operation={startup_operation:?} feedback_status={feedback_status} \
         feedback_response={feedback_response:?} feedback_comment={feedback_comment:?} \
         feedback_responder={feedback_responder:?} history={startup_history_count}"
    ));
    assert_eq!(startup_operation.state, SessionDeliveryState::Delivered);
    assert!(startup_operation.projection_completed_at.is_some());
    assert_eq!(feedback_status, "answered");
    assert_eq!(feedback_response.as_deref(), Some("\"yes\""));
    assert_eq!(feedback_comment.as_deref(), Some("durably acknowledged"));
    assert_eq!(feedback_responder.as_deref(), Some("recovery-user"));
    assert_eq!(startup_history_count, 1);

    // The same DB-only path runs periodically. Seed after startup and wait for
    // the five-second production recovery cadence; no transport is registered,
    // so a delivered result proves the worker did not resend.
    let periodic_operation_id = format!("periodic-recovery-{}", uniq());
    recovery_store
        .enqueue(&NewSessionDelivery {
            operation_id: periodic_operation_id.clone(),
            session_id: recovery_session.clone(),
            org_id: recovery_org.clone(),
            message: "periodic acknowledged delivery".to_string(),
            idempotency_key: "direct:periodic acknowledged delivery".to_string(),
            events: Vec::new(),
            completion: SessionDeliveryCompletion::Direct,
        })
        .await
        .expect("enqueue periodic recovery operation");
    assert!(matches!(
        recovery_store
            .claim(&periodic_operation_id, "crashed-periodic-worker", 30)
            .await,
        Ok(SessionDeliveryClaim::Send(_))
    ));
    recovery_store
        .mark_in_flight(&periodic_operation_id, "crashed-periodic-worker")
        .await
        .expect("mark periodic recovery operation in flight");
    recovery_store
        .mark_acknowledged(&periodic_operation_id, "crashed-periodic-worker")
        .await
        .expect("acknowledge periodic recovery operation");
    let periodic_operation = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let operation = recovery_store
                .get(&periodic_operation_id)
                .await
                .expect("poll periodic recovery operation")
                .expect("periodic recovery operation exists");
            if operation.state == SessionDeliveryState::Delivered
                && operation.projection_completed_at.is_some()
            {
                break operation;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("periodic delivery recovery deadline");
    log.record(format!("periodic operation={periodic_operation:?}"));

    let request_identity: String = sqlx::query_scalar("SELECT session_user::text")
        .fetch_one(state.db.pool())
        .await
        .expect("read request identity");
    let worker_identity: String = sqlx::query_scalar("SELECT session_user::text")
        .fetch_one(state.background_db.pool())
        .await
        .expect("read worker identity");
    assert_eq!(request_identity, names.request);
    assert_eq!(
        worker_identity,
        ah_local_db::hosted_session_delivery_worker_role(&names.worker)
            .expect("derive product delivery worker role")
    );
    assert_ne!(request_identity, worker_identity);

    let org_a = uuid::Uuid::new_v4().to_string();
    let org_b = uuid::Uuid::new_v4().to_string();
    for (org_id, marker) in [(&org_a, "a"), (&org_b, "b")] {
        let tenant = TenantContext::new(TenantId::new(org_id).expect("valid worker org UUID"));
        state
            .background_channel_store
            .create(
                &tenant,
                &CreateChannelParams {
                    id: Some(format!("worker-channel-{marker}-{}", uniq())),
                    channel_type: "telegram".to_string(),
                    purpose: Some("worker-cross-org-proof".to_string()),
                    ..Default::default()
                },
            )
            .await
            .unwrap_or_else(|error| panic!("worker create channel for org {marker}: {error}"));
    }
    let supervisor_rows = state
        .background_channel_store
        .list_for_supervisor()
        .await
        .expect("worker global channel scan");
    assert_eq!(supervisor_rows.len(), 2);
    assert!(supervisor_rows.iter().any(|row| row.org_id == org_a));
    assert!(supervisor_rows.iter().any(|row| row.org_id == org_b));

    let now = chrono::Utc::now();
    let scheduled = ScheduledTasksStore::new(state.background_db.pool());
    scheduled
        .create_task(&due_worker_task(&org_a, "a", now))
        .await
        .expect("worker create org A schedule");
    scheduled
        .create_task(&due_worker_task(&org_b, "b", now))
        .await
        .expect("worker create org B schedule");
    let due = scheduled.due_now(now).await.expect("worker global schedule scan");
    assert_eq!(due.len(), 2);
    assert!(due.iter().any(|task| task.org_id == org_a));
    assert!(due.iter().any(|task| task.org_id == org_b));

    for handle in &abort_handles {
        handle.abort();
    }
    let request_close = state.db.pool().close();
    let worker_close = state.background_db.pool().close();
    tokio::join!(request_close, worker_close);
    drop(state);
    drop(admin);
    fixture.release().await;
}

// Regression for the exact production O18 boundary: the authenticated WebUI
// task request succeeded far enough to create a session, but its detached BYO
// job tried to enqueue `commands` through the forced-RLS request pool and died
// with "new row violates row-level security policy for table commands". This
// test crosses the production server's real durable PostgreSQL boundary under
// distinct restricted request, maintenance, and worker logins. The gateway
// consumer below is synthetic and in-process, using the migration-created
// worker login; this is not evidence for real QUIC transport or a separately
// deployed gateway/executor process.
#[tokio::test(flavor = "multi_thread")]
async fn real_hosted_byo_task_command_roundtrip_uses_restricted_roles() {
    let mut log = TestLog::new("byo-task-command-roundtrip");
    let admin_url = postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("hostedbyocommand_{}", uniq());
    let url = create_test_database(&admin_url, &dbname).await;
    let admin = admin_pool(&url).await;
    let names = shared_public_names();
    // Guard the cluster-global footprint from here on: an abort after this
    // point must still release it (see `HostedFixture`).
    let mut fixture = HostedFixture::with_database(&test_log_dir(), &admin_url, &dbname, &names);

    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_key: test_support::org_context_key_for_tests(),
        hosted_migrator: test_support::hosted_migrator_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("prepare additive product catalog and platform roles");
    assert_exact_product_rls_registry(&admin, &names).await;

    let request_url = test_support::prepare_request_login(&admin, &url, &names).await;
    let maintenance_url = test_support::prepare_maintenance_login(&admin, &url, &names).await;
    let worker_url = prepare_product_worker_login(&admin, &url, &names).await;
    let delivery_worker = ah_local_db::hosted_session_delivery_worker_role(&names.worker)
        .expect("derive product delivery worker role");
    let worker = admin_pool(&worker_url).await;
    let raw_request = admin_pool(&request_url).await;
    let request_identity: String = sqlx::query_scalar("SELECT session_user::text")
        .fetch_one(&raw_request)
        .await
        .expect("read restricted request identity");
    let worker_identity: String = sqlx::query_scalar("SELECT session_user::text")
        .fetch_one(&worker)
        .await
        .expect("read restricted gateway identity");
    assert_eq!(request_identity, names.request);
    assert_eq!(worker_identity, delivery_worker);
    assert_ne!(request_identity, worker_identity);

    // Batch 11: the real executor-gateway startup probe accepts only the
    // dedicated gateway login. Before it, no serving login could run the
    // hosted gateway: the request role passed the read probe but could write
    // no inventory, and the delivery worker could not read `server_nodes`,
    // `executor_gateways` or `issued_svids`.
    let gateway_url = prepare_executor_gateway_login(&admin, &url, &names).await;
    let probes = [
        ("request", gateway_startup_probe(&request_url).await),
        ("delivery worker", gateway_startup_probe(&worker_url).await),
        (
            "executor gateway",
            gateway_startup_probe(&gateway_url).await,
        ),
    ];
    log.record(format!("gateway startup probes={probes:#?}"));
    assert!(
        probes[0].1.starts_with("refused:") && probes[0].1.contains("server_nodes"),
        "the request login must not run the executor gateway: {probes:?}"
    );
    assert!(
        probes[1].1.starts_with("refused:") && probes[1].1.contains("server_nodes"),
        "the delivery worker login must not run the executor gateway: {probes:?}"
    );
    assert_eq!(
        probes[2].1, "ok",
        "the dedicated gateway login must pass the startup probe"
    );
    let gateway_db = Database::connect_existing_postgres(&gateway_url, &PoolConfig::default())
        .await
        .expect("connect as the executor gateway login");
    let gateway = gateway_db.pool().clone();
    let gateway_identity: String = sqlx::query_scalar("SELECT session_user::text")
        .fetch_one(&gateway)
        .await
        .expect("read restricted gateway identity");
    assert_eq!(
        gateway_identity,
        ah_local_db::hosted_executor_gateway_role(&names.worker).expect("derive gateway role")
    );

    let seed = schema_pool(&url, &names).await;
    let email = format!("hosted-byo-command-{}@example.test", uniq());
    let user_id = create_user(&seed, &email).await;
    let org_id = create_org(&seed, &format!("hosted-byo-command-{}", uniq()), &user_id).await;
    let team_id = uuid::Uuid::new_v4().to_string();
    create_team(
        &seed,
        &org_id,
        &user_id,
        &team_id,
        "O18 command boundary",
        &format!("hosted-byo-command-team-{}", uniq()),
        "active",
    )
    .await;
    let executor_id = format!("hosted-byo-executor-{}", uniq());
    let gateway_id = format!("hosted-byo-gateway-{}", uniq());
    let serial = format!("c0ffee{}", uniq());
    // The enrollment service issued the executor's SVID for the org (seeded
    // here; the signed issuance path is covered in
    // `draft_store_request_role_pg`).
    let now = chrono::Utc::now().timestamp();
    IssuedSvidStore::new(&seed)
        .record_issued(&IssuedSvidRow {
            serial_hex: serial.clone(),
            tenant: org_id.clone(),
            team_id: Some(team_id.clone()),
            owner_user_id: None,
            project: None,
            vm_id: executor_id.clone(),
            spiffe_id: format!("spiffe://executors.agentharbor.test/ah/executor/{executor_id}"),
            issued_at: now - 1,
            expires_at: now + 3_600,
            revoked_at: None,
            session: None,
            managed: None,
        })
        .await
        .expect("record the executor's issued SVID");
    seed.close().await;

    // Everything the gateway does on an executor connection, as the gateway
    // login: register its node, look up the presented serial (any org's, by
    // serial, before it knows the org), claim the connection bound to that
    // serial, and write the executor's inventory stamped with the SVID's own
    // organization.
    ServerNodeStore::new(&gateway)
        .register(
            &gateway_id,
            "hosted-byo-gateway",
            &format!("internal-{gateway_id}"),
        )
        .await
        .expect("the gateway login registers its node");
    let presented = IssuedSvidStore::new(&gateway)
        .get_by_serial(&serial)
        .await
        .expect("the gateway login looks up the presented serial")
        .expect("the presented serial is registered");
    assert_eq!(
        presented.tenant, org_id,
        "the SVID names the executor's org"
    );
    assert_eq!(presented.vm_id, executor_id);
    let claim = ExecutorGatewayStore::new(&gateway)
        .claim_authorized(
            DEFAULT_CELL_ID,
            &executor_id,
            &org_id,
            &gateway_id,
            300,
            &serial,
        )
        .await
        .expect("the gateway login claims the executor connection");
    assert!(claim.claimed, "fresh BYO gateway claim must win");
    ah_local_db::ExecutorFeaturesStore::new(&gateway)
        .replace_features_for_org(
            &executor_id,
            &presented.tenant,
            &[placement_feature("os.linux")],
        )
        .await
        .expect("the gateway login writes the SVID-stamped inventory");

    // A raw request-role operation has table DML but no signed organization
    // transaction. Preserve the exact O18 failure as a negative control: FORCE
    // RLS must reject it rather than silently granting a process-wide bypass.
    let unscoped_error = CommandStore::new(&raw_request)
        .enqueue(&EnqueueCommand {
            command_id: format!("unscoped-request-command-{}", uniq()),
            executor_id: executor_id.clone(),
            cell_id: DEFAULT_CELL_ID.to_string(),
            shard_id: "unscoped-request-shard".to_string(),
            org_id: org_id.clone(),
            shard_epoch: 1,
            verb: "execute_agent".to_string(),
            payload: None,
            idempotent: false,
            priority: 0,
            expires_in_secs: Some(60),
        })
        .await
        .expect_err("unsigned request-role command insert must fail closed");
    let unscoped_error = unscoped_error.to_string();
    log.record(format!("unsigned request insert refused: {unscoped_error}"));
    assert!(
        unscoped_error.contains("row-level security") && unscoped_error.contains("commands"),
        "unsigned request write must reproduce the exact O18 forced-RLS boundary: {unscoped_error}"
    );
    raw_request.close().await;

    let (_executor_ca_dir, executor_ca_cert, executor_ca_key) = test_executor_ca();
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: request_url.clone(),
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        jwt_issuers: Some(vec!["https://platform.agentharbor.test".to_string()]),
        jwt_audiences: Some(vec!["agent-harbor-rest".to_string()]),
        platform: PlatformConfig {
            enabled: true,
            local_identity_fixtures_enabled: false,
            billing_service_url: None,
            serving_database_url: Some(request_url.clone()),
            worker_database_url: Some(worker_url),
            maintenance_database_url: Some(maintenance_url),
            org_context_signer: Some(test_support::org_context_signer_for_tests()),
            sso_secrets_kek: Some(test_sso_kek()),
            canonical_origin: None,
            front_door_origin_hosts: Vec::new(),
            marketing_root: None,
            executor_svid_ca_cert_path: Some(executor_ca_cert),
            executor_svid_ca_key_path: Some(executor_ca_key),
            executor_trust_domain: Some("executors.agentharbor.test".to_string()),
            executor_gateway_url: Some("https://gateway.agentharbor.test".to_string()),
            byo_executor_enabled: true,
            managed_executor_enabled: false,
            self_enroll_mints_per_minute: None,
            sdk_token_key: ah_rest_server::sdk_auth::SdkTokenKey::from_bytes(&[0x5du8; 32]),
            executor_credential_key: ah_local_db::ExecutorCredentialKey::from_bytes(&[0x6eu8; 32]),
            max_session_lifetime_secs: None,
            executor_svid_lifetime_secs: None,
        },
        hosted_pg_names: Some(names.clone()),
        ..Default::default()
    };
    let server = Server::new(config)
        .await
        .expect("production hosted server must accept exact restricted principals");

    // Turn the role split into an execution-time identity tripwire after the
    // production boot assertions have passed. The HTTP request role can still
    // create every request-scoped task/session/assignment row, but it can no
    // longer insert a command even with valid signed context. Record the
    // inserting session identity in the database as well: that distinguishes
    // the exact worker login from every request, maintenance, owner, or
    // migration-capable fallback rather than inferring it from configuration.
    sqlx::raw_sql(&format!(
        "REVOKE INSERT ON TABLE public.commands FROM {request};
         CREATE TABLE public.o18_command_insert_identity_probe (
             command_id TEXT PRIMARY KEY,
             session_identity TEXT NOT NULL
         );
         CREATE FUNCTION public.o18_record_command_insert_identity()
         RETURNS trigger
         LANGUAGE plpgsql
         SECURITY DEFINER
         SET search_path = pg_catalog, public
         AS $probe$
         BEGIN
             INSERT INTO public.o18_command_insert_identity_probe (
                 command_id, session_identity
             ) VALUES (NEW.command_id, session_user);
             RETURN NEW;
         END
         $probe$;
         REVOKE ALL ON FUNCTION public.o18_record_command_insert_identity() FROM PUBLIC;
         CREATE TRIGGER o18_record_command_insert_identity
         AFTER INSERT ON public.commands
         FOR EACH ROW EXECUTE FUNCTION public.o18_record_command_insert_identity()",
        request = names.request,
    ))
    .execute(&admin)
    .await
    .expect("install request-role command identity tripwire");

    // O18: hold the session's background dispatch at its first step (marking
    // the assignment `running`) for as long as the test holds an advisory
    // lock. The session is `queued` for that whole time, which is the window
    // in which the server's local executor used to claim it and launch the
    // tenant's agent on the hosted server itself.
    let dispatch_hold_key: i64 = i64::from(rand::random::<u16>()) + 1_000;
    sqlx::raw_sql(&format!(
        "CREATE FUNCTION public.o18_hold_byo_dispatch()
         RETURNS trigger
         LANGUAGE plpgsql
         AS $hold$
         BEGIN
             PERFORM pg_advisory_xact_lock({dispatch_hold_key}, 2);
             RETURN NEW;
         END
         $hold$;
         CREATE TRIGGER o18_hold_byo_dispatch
         BEFORE UPDATE ON public.hosted_executor_assignments
         FOR EACH ROW EXECUTE FUNCTION public.o18_hold_byo_dispatch()"
    ))
    .execute(&admin)
    .await
    .expect("install the BYO dispatch hold");
    let mut dispatch_gate = admin.acquire().await.expect("a connection to hold the dispatch");
    sqlx::query(&format!("SELECT pg_advisory_lock({dispatch_hold_key}, 2)"))
        .execute(&mut *dispatch_gate)
        .await
        .expect("hold the BYO dispatch");

    let bound = server.bind().await.expect("bind production hosted server");
    let addr = bound.local_addr();
    let base = format!("http://{addr}");
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    let server_handle = tokio::spawn(async move {
        bound
            .serve_with_shutdown(async move {
                let _ = shutdown_rx.await;
            })
            .await
    });

    let task_prompt = format!("O18 restricted command roundtrip {}", uniq());
    let workspace_path = "/workspace/o18-command-roundtrip";
    let task_request: ah_rest_api_contract::CreateTaskRequest =
        serde_json::from_value(serde_json::json!({
            "prompt": task_prompt,
            "repo": {"mode": "none"},
            "runtime": {"type": "local"},
            "workspace_path": workspace_path,
            "working_copy_mode": "in_place",
            "output": {"format": "text", "flavor": "native"},
            "agents": [{
                "agent": {"software": "Codex", "version": "latest"},
                "model": "o18-test-model",
                "count": 1,
                "settings": {}
            }],
            "taskExecutor": {"engine": "native"},
            "labels": {"agentHarbor.executorId": executor_id}
        }))
        .expect("construct contract-valid hosted BYO task request");
    let bearer = bearer_for_org(&user_id, &email, &org_id);
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("build HTTP client");
    let response = client
        .post(format!("{base}/api/v1/tasks"))
        .header("host", "agent-harbor.com")
        .header(reqwest::header::AUTHORIZATION, &bearer)
        .header("X-AH-Tenant", &org_id)
        .header("X-AH-Team", &team_id)
        .json(&task_request)
        .send()
        .await
        .expect("submit authenticated hosted BYO task");
    let status = response.status();
    let body = response.text().await.expect("read create-task response");
    log.record(format!("create task status={status} body={body}"));
    assert_eq!(
        status,
        StatusCode::CREATED,
        "production hosted BYO task creation failed: {body}"
    );
    let created: ah_rest_api_contract::CreateTaskResponse =
        serde_json::from_str(&body).expect("decode create-task response");
    assert_eq!(created.session_ids.len(), 1);
    let task_id = created.task_id;
    let session_id = created.session_ids[0].clone();

    // The dispatch reaches the hold: readiness, not time. A dispatch that never
    // reaches it is a hang, which nextest's per-test timeout reports.
    loop {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted \
             AND CAST(classid AS BIGINT) = $1 AND objid = 2 AND objsubid = 2",
        )
        .bind(dispatch_hold_key)
        .fetch_one(&admin)
        .await
        .expect("read the dispatch hold");
        if waiting == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // While it is held, the session stays `queued` and the local executor
    // (polling every second) must not claim it. Its claim would move the
    // session to `provisioning` and then fail it. Watch several polls.
    let watch_until = tokio::time::Instant::now() + Duration::from_secs(4);
    let mut observed = Vec::new();
    while tokio::time::Instant::now() < watch_until {
        let status: String = sqlx::query_scalar("SELECT status FROM public.sessions WHERE id = $1")
            .bind(&session_id)
            .fetch_one(&admin)
            .await
            .expect("read the held session's status");
        if observed.last() != Some(&status) {
            observed.push(status);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    log.record(format!("held session statuses={observed:?}"));
    assert_eq!(
        observed,
        vec!["queued".to_string()],
        "the local executor claimed a hosted BYO session while its dispatch was held"
    );
    sqlx::query(&format!(
        "SELECT pg_advisory_unlock({dispatch_hold_key}, 2)"
    ))
    .execute(&mut *dispatch_gate)
    .await
    .expect("release the BYO dispatch");
    drop(dispatch_gate);

    // The gateway login claims and completes the command the session
    // workflow enqueued through the delivery worker, through the executor's
    // connection bound to the tenant of the SVID it presented.
    let commands = CommandStore::new(&gateway);
    let connection = [OwnedExecutor::in_org(
        executor_id.clone(),
        presented.tenant.clone(),
    )];
    // No wall-clock bound: it measured how loaded the host was, not whether
    // the server works, and expired on a busy machine with nothing wrong. A
    // step that never happens is a hang, which nextest's per-test timeout
    // reports.
    let claimed = loop {
        if let Some(command) = commands
            .claim_next_for(&gateway_id, &connection, 60)
            .await
            .expect("restricted gateway login claims hosted command")
        {
            break command;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    log.record(format!(
        "claimed command={} executor={} org={} attempt={}",
        claimed.command_id, claimed.executor_id, claimed.org_id, claimed.attempt_count
    ));

    assert_eq!(claimed.executor_id, executor_id);
    assert_eq!(claimed.cell_id, DEFAULT_CELL_ID);
    assert_eq!(claimed.org_id, org_id);
    assert_eq!(
        claimed.shard_id,
        shard_id_for(&org_id, "session", &session_id)
    );
    assert_eq!(claimed.shard_epoch, 1);
    assert_eq!(claimed.verb, "execute_agent");
    assert!(
        !claimed.idempotent,
        "agent launch must remain non-idempotent"
    );
    assert_eq!(claimed.attempt_count, 1);

    let envelope: serde_json::Value = serde_json::from_str(
        claimed.payload.as_deref().expect("command carries the pull-RPC envelope"),
    )
    .expect("decode durable command envelope");
    let delivered_request: PullRpcRequest = serde_json::from_value(
        envelope.get("request").cloned().expect("durable command envelope has request"),
    )
    .expect("decode executor-delivered pull-RPC request");
    match &delivered_request {
        PullRpcRequest::ExecuteAgent {
            session_id: delivered_session,
            agent,
            prompt,
            cwd,
            model,
            acp_agent_cmd,
            non_interactive,
            fs_snapshots,
            credential_files,
            credential_env,
            credential_reference,
            credential_projection,
            output_files,
            prompt_snapshot,
            session_deadline_unix,
        } => {
            assert_eq!(delivered_session.as_deref(), Some(session_id.as_str()));
            // Batch K2c-2 (D5): the command carries the session's hard
            // deadline, placed plus the maximum lifetime (24 h by default).
            let deadline = session_deadline_unix.expect("the session's deadline is delivered");
            let lifetime = deadline - chrono::Utc::now().timestamp();
            assert!(
                (24 * 60 * 60 - 600..=24 * 60 * 60).contains(&lifetime),
                "the deadline is the placement plus the default 24 h: {lifetime} s from now"
            );
            assert_eq!(agent, "codex");
            assert_eq!(prompt.as_deref(), Some(task_prompt.as_str()));
            assert_eq!(cwd.as_deref(), Some(workspace_path));
            assert_eq!(model.as_deref(), Some("o18-test-model"));
            assert_eq!(acp_agent_cmd, &None);
            assert!(*non_interactive);
            assert_eq!(fs_snapshots.as_deref(), Some("in_place"));
            assert!(credential_files.is_empty());
            assert!(credential_env.is_empty());
            // A native task carries no credential, so its command references
            // no grant.
            assert!(credential_reference.is_none());
            assert!(credential_projection.is_none());
            assert!(output_files.is_empty());
            // The task names no role, so the server assembles no prompt.
            assert!(prompt_snapshot.is_none());
        }
        other => panic!("hosted BYO command delivered wrong request: {other:?}"),
    }

    let assignment = HostedExecutorAssignmentStore::new(&worker)
        .get(&session_id)
        .await
        .expect("read hosted assignment as restricted worker")
        .expect("hosted assignment exists");
    assert_eq!(assignment.command_id, claimed.command_id);
    assert_eq!(assignment.org_id, org_id);
    assert_eq!(assignment.team_id.as_deref(), Some(team_id.as_str()));
    assert_eq!(assignment.executor_id, executor_id);
    assert_eq!(assignment.executor_session_id, session_id);
    // The placement stores the request as placed; the session's deadline
    // (Batch K2c-2) is added at each dispatch, from the placement's time.
    let mut as_placed = delivered_request.clone();
    if let PullRpcRequest::ExecuteAgent {
        session_deadline_unix,
        ..
    } = &mut as_placed
    {
        *session_deadline_unix = None;
    }
    assert_eq!(
        serde_json::from_str::<PullRpcRequest>(&assignment.request_payload)
            .expect("decode assignment request"),
        as_placed
    );

    let binding: (String, Option<String>, String, String, Option<String>) = sqlx::query_as(
        "SELECT CAST(s.org_id AS TEXT), s.team_id, s.task_id, CAST(t.org_id AS TEXT), t.team_id \
         FROM sessions s JOIN tasks t ON t.id = s.task_id WHERE s.id = $1",
    )
    .bind(&session_id)
    .fetch_one(&worker)
    .await
    .expect("restricted worker observes exact session/task binding");
    assert_eq!(binding.0, org_id);
    assert_eq!(binding.1.as_deref(), Some(team_id.as_str()));
    assert_eq!(binding.2, task_id);
    assert_eq!(binding.3, org_id);
    assert_eq!(binding.4.as_deref(), Some(team_id.as_str()));

    assert!(
        commands
            .claim_next_for(&format!("{gateway_id}-competitor"), &connection, 60)
            .await
            .expect("competing gateway claim remains valid")
            .is_none(),
        "a second gateway must not claim an already-claimed launch"
    );
    assert!(
        commands
            .mark_sent(&claimed.command_id, &gateway_id)
            .await
            .expect("gateway marks exact command sent")
    );
    let executor_stdout = format!("o18 executor completed exactly once {}", uniq());
    let executor_result = PullRpcResponse::AgentExited(AgentExitPayload {
        exit_code: 0,
        stdout: executor_stdout.clone(),
        stderr: String::new(),
        output_files: Vec::new(),
    });
    let encoded_result = serde_json::to_string(&executor_result).expect("encode executor result");
    commands
        .mark_succeeded(&claimed.command_id, Some(&encoded_result), &gateway_id)
        .await
        .expect("gateway persists the fenced executor result");
    assert!(
        commands
            .mark_succeeded(&claimed.command_id, Some(&encoded_result), &gateway_id)
            .await
            .is_err(),
        "a duplicate terminal delivery must lose the claim fence"
    );

    // No wall-clock bound: it measured how loaded the host was, not whether
    // the server works, and expired on a busy machine with nothing wrong. A
    // step that never happens is a hang, which nextest's per-test timeout
    // reports.
    let terminal = loop {
        let task_response = client
            .get(format!("{base}/api/v1/tasks/{task_id}"))
            .header("host", "agent-harbor.com")
            .header(reqwest::header::AUTHORIZATION, &bearer)
            .header("X-AH-Tenant", &org_id)
            .header("X-AH-Team", &team_id)
            .send()
            .await
            .expect("observe hosted task through request role");
        let session_response = client
            .get(format!("{base}/api/v1/sessions/{session_id}"))
            .header("host", "agent-harbor.com")
            .header(reqwest::header::AUTHORIZATION, &bearer)
            .header("X-AH-Tenant", &org_id)
            .header("X-AH-Team", &team_id)
            .send()
            .await
            .expect("observe hosted session through request role");
        assert_eq!(task_response.status(), StatusCode::OK);
        assert_eq!(session_response.status(), StatusCode::OK);
        let task: serde_json::Value = task_response.json().await.expect("task JSON");
        let session: serde_json::Value = session_response.json().await.expect("session JSON");
        let assignment = HostedExecutorAssignmentStore::new(&worker)
            .get(&session_id)
            .await
            .expect("poll assignment as restricted worker")
            .expect("assignment remains durable");
        // A terminal failure is reported at once, with what failed.
        for (what, status) in [("task", &task["status"]), ("session", &session["status"])] {
            assert!(
                !matches!(status.as_str(), Some("failed" | "cancelled")),
                "the hosted {what} ended {status} instead of completed"
            );
        }
        assert_ne!(
            assignment.status, "failed",
            "the hosted assignment failed instead of succeeding"
        );
        if task["status"] == "completed"
            && session["status"] == "completed"
            && assignment.status == "succeeded"
        {
            break (task, session, assignment);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(terminal.0["id"], task_id);
    assert_eq!(terminal.0["session_count"], 1);
    assert_eq!(terminal.1["id"], session_id);
    assert_eq!(terminal.1["org_id"], org_id);
    assert_eq!(terminal.2.command_id, claimed.command_id);

    let persisted_result = commands
        .result_of(&claimed.command_id)
        .await
        .expect("read persisted executor result")
        .expect("executor result remains present");
    assert_eq!(
        serde_json::from_str::<PullRpcResponse>(&persisted_result)
            .expect("decode persisted result"),
        executor_result
    );
    assert_eq!(
        commands
            .attempt_count_of(&claimed.command_id)
            .await
            .expect("read durable attempt count"),
        Some(1)
    );
    let command_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM commands WHERE command_id = $1 AND executor_id = $2 \
         AND CAST(org_id AS TEXT) = $3",
    )
    .bind(&claimed.command_id)
    .bind(&executor_id)
    .bind(&org_id)
    .fetch_one(&worker)
    .await
    .expect("count exact command as restricted worker");
    assert_eq!(
        command_count, 1,
        "the launch must have one durable command row"
    );
    let insert_identities: Vec<(String, String)> = sqlx::query_as(
        "SELECT command_id, session_identity
           FROM public.o18_command_insert_identity_probe
          ORDER BY command_id",
    )
    .fetch_all(&admin)
    .await
    .expect("read database-side command insert identities");
    assert_eq!(
        insert_identities,
        vec![(claimed.command_id.clone(), delivery_worker)],
        "the one durable launch must be inserted by the exact dedicated delivery-worker login"
    );
    let output_event_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM session_events WHERE session_id = $1 AND payload LIKE $2",
    )
    .bind(&session_id)
    .bind(format!("%{executor_stdout}%"))
    .fetch_one(&worker)
    .await
    .expect("observe accepted executor output through restricted worker storage");
    assert_eq!(
        output_event_count, 1,
        "executor output must be accepted exactly once"
    );
    log.record(format!(
        "terminal task={task_id} session={session_id} command={} result={persisted_result}",
        claimed.command_id
    ));

    let inventory: Vec<String> = sqlx::query_scalar(
        "SELECT executor_id || ':' || org_id::text || ':' || feature_name \
         FROM executor_features ORDER BY 1",
    )
    .fetch_all(&admin)
    .await
    .expect("read the gateway-written inventory");
    assert_eq!(
        inventory,
        vec![format!("{executor_id}:{org_id}:os.linux")],
        "the gateway login's inventory must be stamped with the SVID's org"
    );

    shutdown_tx.send(()).expect("signal production server shutdown");
    server_handle
        .await
        .expect("hosted server task joins")
        .expect("production structured shutdown succeeds");
    worker.close().await;
    gateway.close().await;
    teardown(&admin, &names).await;
    admin.close().await;
    fixture.release().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn real_hosted_bind_failure_structurally_shuts_down_owned_cell() {
    let mut log = TestLog::new("bind-failure-shutdown");
    let admin_url = postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("hostedbindfail_{}", uniq());
    let url = create_test_database(&admin_url, &dbname).await;
    let admin = admin_pool(&url).await;
    let names = shared_public_names();
    // Guard the cluster-global footprint from here on: an abort after this
    // point must still release it (see `HostedFixture`).
    let mut fixture = HostedFixture::with_database(&test_log_dir(), &admin_url, &dbname, &names);

    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_key: test_support::org_context_key_for_tests(),
        hosted_migrator: test_support::hosted_migrator_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("prepare product catalog and authoritative restricted-role policy");

    let request_url = test_support::prepare_request_login(&admin, &url, &names).await;
    let maintenance_url = test_support::prepare_maintenance_login(&admin, &url, &names).await;
    let worker_url = prepare_product_worker_login(&admin, &url, &names).await;
    let occupied = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("reserve a listener that forces the production bind error path");
    let occupied_addr = occupied.local_addr().expect("reserved listener address");
    let mut config =
        distinct_worker_config(&names, &request_url, Some(worker_url), &maintenance_url);
    config.bind_addr = occupied_addr;

    let server = Server::new(config)
        .await
        .expect("real-hosted server composes before the deliberate bind failure");
    let bind_error = match server.bind().await {
        Ok(_) => panic!("server unexpectedly bound over an occupied address"),
        Err(error) => error,
    };
    assert!(
        bind_error.to_string().contains("IO error"),
        "occupied listener must surface the primary bind error: {bind_error}"
    );
    assert_no_restricted_backends(&admin, &names, "failed production bind", &mut log).await;

    drop(occupied);
    teardown(&admin, &names).await;
    admin.close().await;
    fixture.release().await;
}

/// The serial sequences of tenant tables no hosted path serves. The platform's
/// schema-wide pass grants the request role USAGE/SELECT on every sequence, so
/// product convergence must strip each of these, whatever its column is called
/// (`cloud_launches.launch_id`, `cloud_session_events.seq`), or the hosted boot
/// check refuses the server with `sequence_acl=false`.
#[tokio::test(flavor = "multi_thread")]
async fn real_hosted_boot_strips_request_authority_from_unserved_serial_sequences() {
    let admin_url = postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("hostedunservedseq_{}", uniq());
    let url = create_test_database(&admin_url, &dbname).await;
    let admin = admin_pool(&url).await;
    let names = shared_public_names();
    // Guard the cluster-global footprint from here on: an abort after this
    // point must still release it (see `HostedFixture`).
    let mut fixture = HostedFixture::with_database(&test_log_dir(), &admin_url, &dbname, &names);

    let (_app, cell) = boot_unified_app(&url, &names).await;

    for sequence in [
        "agents_id_seq",
        "runtimes_id_seq",
        "session_handles_id_seq",
        "cloud_session_events_seq_seq",
        "cloud_launches_launch_id_seq",
    ] {
        for privilege in ["USAGE", "SELECT", "UPDATE"] {
            let granted: bool =
                sqlx::query_scalar("SELECT has_sequence_privilege($1, 'public.' || $2, $3)")
                    .bind(&names.request)
                    .bind(sequence)
                    .bind(privilege)
                    .fetch_one(&admin)
                    .await
                    .unwrap_or_else(|error| {
                        panic!("inspect request {privilege} on {sequence}: {error}")
                    });
            assert!(
                !granted,
                "request role must hold no {privilege} on unserved sequence {sequence}"
            );
        }
    }

    cell.shutdown().await.expect("hosted cell structured shutdown");
    teardown(&admin, &names).await;
    admin.close().await;
    fixture.release().await;
}

// ============================================================================
// (a) forced-RLS bites through the served platform_router over ah_request.
// ============================================================================

#[tokio::test]
async fn rest_server_forced_rls_bites_through_served_platform_router() {
    let url = postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let admin = admin_pool(&url).await;
    let names = PgNames::with_suffix(&uniq());
    // Guard the cluster-global footprint from here on: an abort after this
    // point must still release it (see `HostedFixture`).
    let mut fixture = HostedFixture::in_shared_database(&test_log_dir(), &url, &names);
    sqlx::raw_sql(&format!("CREATE SCHEMA IF NOT EXISTS {}", names.schema))
        .execute(&admin)
        .await
        .unwrap();

    let (app, cell) = boot_unified_app(&url, &names).await;

    // The serving role really is the non-superuser request role (so RLS binds).
    let serving_user: String = sqlx::query("SELECT current_user::text AS u")
        .fetch_one(&cell.state.pool)
        .await
        .unwrap()
        .get("u");
    assert_eq!(
        serving_user, names.request,
        "the served platform_router must run over the ah_request serving pool"
    );

    // Seed two orgs (A, B), each with a member + a tenant row, on the OWNER pool.
    let seed = schema_pool(&url, &names).await;
    let user_a = create_user(&seed, &format!("a-{}@hb.test", uniq())).await;
    let user_b = create_user(&seed, &format!("b-{}@hb.test", uniq())).await;
    let org_a = create_org(&seed, &format!("hb-a-{}", uniq()), &user_a).await;
    let org_b = create_org(&seed, &format!("hb-b-{}", uniq()), &user_b).await;
    let exec_a = add_executor(&seed, &org_a).await;
    let exec_b = add_executor(&seed, &org_b).await;

    let bearer_a = bearer_for(&user_a, "a@hb.test");

    // Mount the filter-BYPASSED RLS-alone probe onto the served app (the same
    // surface `access_point_rls_runtime_pg` uses) so we can prove RLS — not the
    // app filter — scopes the read.
    let app_with_probe = test_support::with_rls_probe_route(app.clone(), cell.state.clone());

    // Member of A lists only A's executor through the served platform_router.
    let list = app_with_probe
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/v1/orgs/{org_a}/executors"))
                .header("Authorization", &bearer_a)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        list.status(),
        StatusCode::OK,
        "member of A may list A's executors"
    );
    let arr = body_json(list.into_body()).await;
    let ids: Vec<String> = arr
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        ids,
        vec![exec_a.clone()],
        "the app-filtered list returns ONLY org A's executor"
    );

    // RLS-ALONE headline: the filter-bypassed probe STILL returns only A's row.
    let probe = app_with_probe
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/v1/test/orgs/{org_a}/executors-unfiltered"))
                .header("Authorization", &bearer_a)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        probe.status(),
        StatusCode::OK,
        "filter-bypassed probe must serve for a member"
    );
    let probe_ids = body_json(probe.into_body()).await;
    let probe_ids: Vec<String> = probe_ids
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e.as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        probe_ids,
        vec![exec_a.clone()],
        "RLS ALONE (app filter removed) must still scope the read to org A — no cross-tenant leak",
    );
    assert!(
        !probe_ids.contains(&exec_b),
        "org B's executor must NOT be visible through the filter-bypassed read",
    );

    drop(seed);
    cell.shutdown().await.expect("hosted cell structured shutdown");
    teardown(&admin, &names).await;
    fixture.release().await;
}

// ============================================================================
// (b) the front-door layer enforces the normative Worker-Contract behaviors.
// ============================================================================

#[tokio::test]
async fn rest_server_front_door_enforces_worker_contract() {
    let url = postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let admin = admin_pool(&url).await;
    let names = PgNames::with_suffix(&uniq());
    // Guard the cluster-global footprint from here on: an abort after this
    // point must still release it (see `HostedFixture`).
    let mut fixture = HostedFixture::in_shared_database(&test_log_dir(), &url, &names);
    sqlx::raw_sql(&format!("CREATE SCHEMA IF NOT EXISTS {}", names.schema))
        .execute(&admin)
        .await
        .unwrap();

    let (app, cell) = boot_unified_app(&url, &names).await;

    // (b1) Alias host → 308 redirect to the canonical origin.
    let alias = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/portal")
                .header("host", "agent-harbor.dev")
                .header("accept", "text/html")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        alias.status(),
        StatusCode::PERMANENT_REDIRECT,
        "an alias host must 308-redirect to the canonical origin"
    );
    let loc = alias.headers().get("location").unwrap().to_str().unwrap();
    assert!(
        loc.starts_with(DEFAULT_CANONICAL_ORIGIN),
        "alias 308 must point at the canonical origin, got {loc}"
    );

    // (b2) Uncredentialed browser navigation to an app route → marketing redirect
    //      carrying a signed return-target.
    let nav = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/portal")
                .header("host", "agent-harbor.com")
                .header("accept", "text/html")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(
        nav.status().is_redirection(),
        "a logged-out browser navigation must be redirected (to marketing), got {}",
        nav.status()
    );
    let nav_loc = nav.headers().get("location").unwrap().to_str().unwrap();
    assert!(
        nav_loc.contains("returnTo=") || nav_loc.contains("return_to="),
        "the marketing redirect must carry a signed return-target, got {nav_loc}"
    );

    // (b3) Unauthenticated PROTECTED /api/v1/... → JSON 401 (the router's, reached
    //      through the pass-through layer — never an HTML redirect).
    let unauth_api = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/v1/orgs/{}/members", uuid::Uuid::new_v4()))
                .header("host", "agent-harbor.com")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        unauth_api.status(),
        StatusCode::UNAUTHORIZED,
        "an unauthenticated protected /api/v1 route must return 401 (router's JSON, not a redirect)"
    );
    assert!(
        unauth_api.headers().get("location").is_none(),
        "the /api/* 401 must NOT be an HTML redirect"
    );

    // (b4) A Bearer-credentialed /api/* request passes through the front-door to
    //      the router (which then makes its own authorization decision).
    let bearer = bearer_for(&uuid::Uuid::new_v4().to_string(), "passthrough@hb.test");
    let credentialed = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/v1/orgs/{}/members", uuid::Uuid::new_v4()))
                .header("host", "agent-harbor.com")
                .header("Authorization", &bearer)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    // The front-door passed it through; the router answered for real (403 for a
    // non-member). Crucially it is NOT a front-door redirect / unrecognized-host.
    assert!(
        credentialed.headers().get("location").is_none(),
        "a Bearer /api/* request must reach the router, not be redirected by the front-door"
    );
    assert!(
        credentialed.status() == StatusCode::FORBIDDEN
            || credentialed.status() == StatusCode::NOT_FOUND
            || credentialed.status() == StatusCode::OK,
        "a Bearer /api/* request must reach the router and get its decision, got {}",
        credentialed.status()
    );

    cell.shutdown().await.expect("hosted cell structured shutdown");
    teardown(&admin, &names).await;
    fixture.release().await;
}

// OT8 hosted-parity repository slice: exercise the genuine product store and
// request routes over the production prepared catalog. The repository catalog
// subsystem (`RepositoryCatalogStore` / `repository_catalog` /
// `repository_metadata`) is intentionally separate and is not reached here.
#[tokio::test(flavor = "multi_thread")]
async fn real_hosted_project_repository_requests_use_signed_restricted_transactions() {
    let mut log = TestLog::new("project-repository-signed-request-transactions");
    let admin_url = postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("hostedprojectrepo_{}", uniq());
    let url = create_test_database(&admin_url, &dbname).await;
    let admin = admin_pool(&url).await;
    let names = shared_public_names();
    // Guard the cluster-global footprint from here on: an abort after this
    // point must still release it (see `HostedFixture`).
    let mut fixture = HostedFixture::with_database(&test_log_dir(), &admin_url, &dbname, &names);

    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_key: test_support::org_context_key_for_tests(),
        hosted_migrator: test_support::hosted_migrator_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("prepare product catalog and authoritative platform security layer");
    assert_exact_product_rls_registry(&admin, &names).await;

    let request_url = test_support::prepare_request_login(&admin, &url, &names).await;
    let maintenance_url = test_support::prepare_maintenance_login(&admin, &url, &names).await;
    let worker_url = prepare_product_worker_login(&admin, &url, &names).await;

    let fixture_dir = tempfile::tempdir().expect("create repository fixture directory");
    let team_a_root = create_repository_fixture(fixture_dir.path(), "alpha");
    let team_b_root = create_repository_fixture(fixture_dir.path(), "beta");
    let org_root = create_repository_fixture(fixture_dir.path(), "org-level");
    let nonmember_root = create_repository_fixture(fixture_dir.path(), "nonmember");
    let other_org_root = create_repository_fixture(fixture_dir.path(), "other-org");
    let team_a_session_root = fixture_dir.path().join("team-a-session-workspace");
    let team_b_session_root = fixture_dir.path().join("team-b-session-workspace");
    let org_session_root = fixture_dir.path().join("org-session-workspace");
    for workspace in [
        &team_a_session_root,
        &team_b_session_root,
        &org_session_root,
    ] {
        fs::create_dir_all(workspace).expect("create hosted session workspace fixture");
    }

    let seed = schema_pool(&url, &names).await;
    let owner_email = format!("hosted-project-owner-{}@example.test", uniq());
    let owner_user = create_user(&seed, &owner_email).await;
    let org_a = create_org(
        &seed,
        &format!("hosted-project-org-a-{}", uniq()),
        &owner_user,
    )
    .await;
    let team_a = uuid::Uuid::new_v4().to_string();
    let team_b = uuid::Uuid::new_v4().to_string();
    create_team(
        &seed,
        &org_a,
        &owner_user,
        &team_a,
        "Repository Alpha",
        &format!("hosted-project-alpha-{}", uniq()),
        "active",
    )
    .await;
    create_team(
        &seed,
        &org_a,
        &owner_user,
        &team_b,
        "Repository Beta",
        &format!("hosted-project-beta-{}", uniq()),
        "active",
    )
    .await;

    let other_user = create_user(
        &seed,
        &format!("hosted-project-other-{}@example.test", uniq()),
    )
    .await;
    let nonmember_team = uuid::Uuid::new_v4().to_string();
    create_team(
        &seed,
        &org_a,
        &other_user,
        &nonmember_team,
        "Repository Nonmember",
        &format!("hosted-project-nonmember-{}", uniq()),
        "active",
    )
    .await;
    let org_b = create_org(
        &seed,
        &format!("hosted-project-org-b-{}", uniq()),
        &other_user,
    )
    .await;
    let other_org_team = uuid::Uuid::new_v4().to_string();
    create_team(
        &seed,
        &org_b,
        &other_user,
        &other_org_team,
        "Repository Other Org",
        &format!("hosted-project-other-org-{}", uniq()),
        "active",
    )
    .await;

    let viewer_user = create_user(
        &seed,
        &format!("hosted-project-viewer-{}@example.test", uniq()),
    )
    .await;
    sqlx::query(
        "INSERT INTO org_members (id, org_id, user_id, role) \
         VALUES ($1, $2::uuid, $3, 'viewer')",
    )
    .bind(format!("hosted-project-viewer-org-{}", uniq()))
    .bind(&org_a)
    .bind(&viewer_user)
    .execute(&seed)
    .await
    .expect("seed viewer org membership");
    sqlx::query(
        "INSERT INTO team_members (id, team_id, org_id, user_id, role, status) \
         VALUES ($1, $2, $3::uuid, $4, 'viewer', 'active')",
    )
    .bind(format!("hosted-project-viewer-team-{}", uniq()))
    .bind(&team_a)
    .bind(&org_a)
    .bind(&viewer_user)
    .execute(&seed)
    .await
    .expect("seed viewer team membership");

    let owner_session = format!("hosted-project-owner-cookie-{}", uniq());
    let owner_csrf = format!("hosted-project-owner-csrf-{}", uniq());
    sqlx::query(
        "INSERT INTO auth_sessions \
         (id_hash, user_id, auth_level, csrf_token, acting_org_id, acting_team_id, expires_at) \
         VALUES ($1, $2, 'authenticated', $3, $4::uuid, $5, NOW() + INTERVAL '15 minutes')",
    )
    .bind(ah_auth::hash_session_id(&owner_session))
    .bind(&owner_user)
    .bind(&owner_csrf)
    .bind(&org_a)
    .bind(&team_a)
    .execute(&seed)
    .await
    .expect("seed owner browser session");
    let viewer_session = format!("hosted-project-viewer-cookie-{}", uniq());
    let viewer_csrf = format!("hosted-project-viewer-csrf-{}", uniq());
    sqlx::query(
        "INSERT INTO auth_sessions \
         (id_hash, user_id, auth_level, csrf_token, acting_org_id, acting_team_id, expires_at) \
         VALUES ($1, $2, 'authenticated', $3, $4::uuid, $5, NOW() + INTERVAL '15 minutes')",
    )
    .bind(ah_auth::hash_session_id(&viewer_session))
    .bind(&viewer_user)
    .bind(&viewer_csrf)
    .bind(&org_a)
    .bind(&team_a)
    .execute(&seed)
    .await
    .expect("seed viewer browser session");
    let team_a_session = format!("hosted-project-team-a-session-{}", uniq());
    let team_b_session = format!("hosted-project-team-b-session-{}", uniq());
    let org_session = format!("hosted-project-org-session-{}", uniq());
    for (session_id, team_id, workspace_path) in [
        (
            team_a_session.as_str(),
            Some(team_a.as_str()),
            team_a_session_root.as_path(),
        ),
        (
            team_b_session.as_str(),
            Some(team_b.as_str()),
            team_b_session_root.as_path(),
        ),
        (org_session.as_str(), None, org_session_root.as_path()),
    ] {
        sqlx::query(
            "INSERT INTO sessions \
             (id, org_id, team_id, status, workspace_path, started_at) \
             VALUES ($1, $2::uuid, $3, 'running', $4, NOW())",
        )
        .bind(session_id)
        .bind(&org_a)
        .bind(team_id)
        .bind(workspace_path.to_string_lossy().as_ref())
        .execute(&seed)
        .await
        .expect("seed team-scoped session workspace");
    }
    seed.close().await;

    let mut config =
        distinct_worker_config(&names, &request_url, Some(worker_url), &maintenance_url);
    config.bind_addr = "127.0.0.1:0".parse().expect("dynamic loopback bind");
    let dependencies = DefaultServerDependencies::new(config.clone())
        .await
        .expect("production dependencies accept exact restricted principals");
    let (state, dependency_abort_handles) = dependencies.into_state_with_abort_handles();
    let request_database = Arc::clone(&state.db);
    let request_identity: (String, String) =
        sqlx::query_as("SELECT session_user::text, current_user::text")
            .fetch_one(request_database.pool())
            .await
            .expect("inspect product request database identity");
    assert_eq!(
        request_identity,
        (names.request.clone(), names.request.clone())
    );

    let server = Server::with_state(config, state)
        .await
        .expect("full hosted server accepts production dependency state");

    // Install an execution-time identity probe only after both production boot
    // assertions have accepted the authoritative catalog. The trigger runs as
    // the invoker and therefore records the identity that actually executes
    // each RepoStore INSERT, rather than a configured role name.
    sqlx::raw_sql(&format!(
        "CREATE TABLE public.ot8_repo_request_identity_probe (
             repo_id BIGINT PRIMARY KEY,
             session_identity TEXT NOT NULL,
             current_identity TEXT NOT NULL
         );
         GRANT INSERT ON TABLE public.ot8_repo_request_identity_probe TO {request};
         CREATE FUNCTION public.ot8_record_repo_request_identity()
         RETURNS trigger
         LANGUAGE plpgsql
         SET search_path = pg_catalog, public
         AS $probe$
         BEGIN
             INSERT INTO public.ot8_repo_request_identity_probe (
                 repo_id, session_identity, current_identity
             ) VALUES (NEW.id, session_user, current_user);
             RETURN NEW;
         END
         $probe$;
         REVOKE ALL ON FUNCTION public.ot8_record_repo_request_identity() FROM PUBLIC;
         GRANT EXECUTE ON FUNCTION public.ot8_record_repo_request_identity() TO {request};
         CREATE TRIGGER ot8_record_repo_request_identity
         AFTER INSERT ON public.repos
         FOR EACH ROW EXECUTE FUNCTION public.ot8_record_repo_request_identity()",
        request = names.request,
    ))
    .execute(&admin)
    .await
    .expect("install RepoStore request identity probe");

    let tenant_a = TenantContext::new(TenantId::new(&org_a).expect("valid org A"));
    let tenant_b = TenantContext::new(TenantId::new(&org_b).expect("valid org B"));
    let team_a_id = TeamId::new(&team_a).expect("valid team A");
    let team_b_id = TeamId::new(&team_b).expect("valid team B");
    let nonmember_team_id = TeamId::new(&nonmember_team).expect("valid nonmember team");
    let other_org_team_id = TeamId::new(&other_org_team).expect("valid other-org team");
    let created_at = "2026-09-12T12:34:56.123456Z".to_string();
    let record = |root: &std::path::Path, marker: &str| RepoRecord {
        id: 9_999_999,
        vcs: "git".to_string(),
        root_path: Some(root.to_string_lossy().into_owned()),
        remote_url: Some(format!("https://example.test/{marker}-{}.git", uniq())),
        default_branch: Some("main".to_string()),
        created_at: created_at.clone(),
    };

    let team_a_store = RepoStore::for_database(request_database.as_ref(), &tenant_a)
        .with_team(Some(team_a_id.clone()))
        .with_org_level_access(false);
    let team_a_repo = team_a_store
        .insert(&record(&team_a_root, "alpha"))
        .await
        .expect("signed team A repository insert");
    let org_repo = RepoStore::for_database(request_database.as_ref(), &tenant_a)
        .insert(&record(&org_root, "org-level"))
        .await
        .expect("signed org-level repository insert");
    let team_b_repo = RepoStore::for_database(request_database.as_ref(), &tenant_a)
        .with_team(Some(team_b_id.clone()))
        .insert(&record(&team_b_root, "beta"))
        .await
        .expect("signed team B repository insert");
    let nonmember_repo = RepoStore::for_database(request_database.as_ref(), &tenant_a)
        .with_team(Some(nonmember_team_id))
        .insert(&record(&nonmember_root, "nonmember"))
        .await
        .expect("signed nonmember-team repository fixture insert");
    let other_org_repo = RepoStore::for_database(request_database.as_ref(), &tenant_b)
        .with_team(Some(other_org_team_id))
        .insert(&record(&other_org_root, "other-org"))
        .await
        .expect("signed other-org repository insert");
    assert!(
        team_a_repo < org_repo
            && org_repo < team_b_repo
            && team_b_repo < nonmember_repo
            && nonmember_repo < other_org_repo,
        "PostgreSQL must allocate distinct monotonically increasing owned-sequence ids"
    );
    assert_ne!(
        team_a_repo, 9_999_999,
        "caller record id must not replace SERIAL"
    );

    let inserted = team_a_store
        .get_by_id(team_a_repo)
        .await
        .expect("get team A repository by id")
        .expect("team A repository exists");
    assert_eq!(
        inserted.root_path.as_deref(),
        Some(team_a_root.to_string_lossy().as_ref())
    );
    chrono::DateTime::parse_from_rfc3339(&inserted.created_at)
        .expect("PostgreSQL timestamptz projection must decode as RFC3339");
    assert_eq!(
        team_a_store
            .get_by_root_path(team_a_root.to_string_lossy().as_ref())
            .await
            .expect("get team A repository by root")
            .expect("team A root exists")
            .id,
        team_a_repo
    );
    assert!(
        team_a_store
            .get_by_id(team_b_repo)
            .await
            .expect("team-scoped foreign get")
            .is_none(),
        "team A store must not widen to team B"
    );
    assert!(
        team_a_store
            .get_by_root_path(team_b_root.to_string_lossy().as_ref())
            .await
            .expect("team-scoped foreign root get")
            .is_none(),
        "team A root lookup must not widen to team B"
    );
    assert!(
        team_a_store
            .get_by_id(i64::MAX)
            .await
            .expect("missing repository id lookup")
            .is_none()
    );
    assert!(
        team_a_store
            .get_by_root_path("/definitely/missing/hosted-repository")
            .await
            .expect("missing repository root lookup")
            .is_none()
    );
    let team_a_only = team_a_store.list().await.expect("list team A repositories");
    assert_eq!(
        team_a_only.iter().map(|repo| repo.id).collect::<Vec<_>>(),
        vec![team_a_repo]
    );
    let team_a_with_org = RepoStore::for_database(request_database.as_ref(), &tenant_a)
        .with_team(Some(team_a_id.clone()))
        .with_org_level_access(true)
        .list()
        .await
        .expect("list team A and org-level repositories");
    let team_a_with_org_ids = team_a_with_org
        .iter()
        .map(|repo| repo.id)
        .collect::<std::collections::HashSet<_>>();
    assert_eq!(
        team_a_with_org_ids,
        std::collections::HashSet::from([team_a_repo, org_repo])
    );
    let no_team_viewer = RepoStore::for_database(request_database.as_ref(), &tenant_a)
        .with_org_level_access(false)
        .list()
        .await
        .expect("list non-operator without selected team");
    assert!(
        no_team_viewer.is_empty(),
        "missing team must never widen ordinary membership"
    );
    let no_team_operator = RepoStore::for_database(request_database.as_ref(), &tenant_a)
        .with_org_level_access(true)
        .list()
        .await
        .expect("list operator organization-level repositories without a selected team");
    assert_eq!(
        no_team_operator.iter().map(|repository| repository.id).collect::<Vec<_>>(),
        vec![org_repo],
        "a missing team may expose explicit organization-level rows, never every team's rows"
    );
    assert!(
        RepoStore::for_database(request_database.as_ref(), &tenant_b)
            .with_team(Some(
                TeamId::new(&other_org_team).expect("valid other team")
            ))
            .get_by_id(team_a_repo)
            .await
            .expect("cross-org repository get")
            .is_none(),
        "signed org B transaction must not read org A"
    );

    let unsigned_error = RepoStore::new(request_database.pool(), &tenant_a)
        .list()
        .await
        .expect_err("raw PostgreSQL RepoStore must fail closed");
    assert!(
        unsigned_error.to_string().contains("RepoStore::for_database"),
        "unsigned refusal must name the typed constructor: {unsigned_error}"
    );
    let unsigned_visible: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM repos")
        .fetch_one(request_database.pool())
        .await
        .expect("unsigned request-role repository read");
    assert_eq!(
        unsigned_visible, 0,
        "unsigned request role must see no repositories"
    );
    let mut org_a_tx = request_database
        .begin_tenant_tx(&org_a)
        .await
        .expect("begin signed org A negative-control transaction");
    let cross_org_write = sqlx::query(
        "INSERT INTO repos (org_id, team_id, vcs, root_path, created_at) \
         VALUES ($1::uuid, $2, 'git', $3, NOW())",
    )
    .bind(&org_b)
    .bind(&other_org_team)
    .bind(format!("/cross-org-write-denied-{}", uniq()))
    .execute(org_a_tx.as_mut())
    .await
    .expect_err("signed org A transaction must not write org B");
    assert!(
        cross_org_write.to_string().contains("row-level security"),
        "cross-org write must be denied by FORCE RLS: {cross_org_write}"
    );
    drop(org_a_tx);

    let identities: Vec<(String, String)> = sqlx::query_as(
        "SELECT DISTINCT session_identity, current_identity \
         FROM ot8_repo_request_identity_probe ORDER BY session_identity, current_identity",
    )
    .fetch_all(&admin)
    .await
    .expect("read RepoStore execution identities");
    assert_eq!(
        identities,
        vec![(names.request.clone(), names.request.clone())]
    );
    let identity_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM ot8_repo_request_identity_probe")
            .fetch_one(&admin)
            .await
            .expect("count probed RepoStore inserts");
    assert_eq!(identity_count, 5);
    let repo_acl: (bool, bool, bool, bool, bool, bool, bool) = sqlx::query_as(
        "SELECT \
           has_table_privilege($1, 'public.repos', 'SELECT') \
             AND has_table_privilege($1, 'public.repos', 'INSERT') \
             AND has_table_privilege($1, 'public.repos', 'UPDATE') \
             AND has_table_privilege($1, 'public.repos', 'DELETE'), \
           has_sequence_privilege($1, 'public.repos_id_seq', 'USAGE') \
             AND has_sequence_privilege($1, 'public.repos_id_seq', 'SELECT'), \
           has_table_privilege($2, 'public.repos', 'SELECT'), \
           has_table_privilege($2, 'public.repos', 'INSERT') \
             OR has_table_privilege($2, 'public.repos', 'UPDATE') \
             OR has_table_privilege($2, 'public.repos', 'DELETE'), \
           has_sequence_privilege($2, 'public.repos_id_seq', 'USAGE') \
             OR has_sequence_privilege($2, 'public.repos_id_seq', 'SELECT'), \
           has_table_privilege($3, 'public.repos', 'SELECT') \
             OR has_table_privilege($3, 'public.repos', 'INSERT') \
             OR has_table_privilege($3, 'public.repos', 'UPDATE') \
             OR has_table_privilege($3, 'public.repos', 'DELETE'), \
           has_sequence_privilege($3, 'public.repos_id_seq', 'USAGE') \
             OR has_sequence_privilege($3, 'public.repos_id_seq', 'SELECT')",
    )
    .bind(&names.request)
    .bind(&names.maintenance)
    .bind(&names.worker)
    .fetch_one(&admin)
    .await
    .expect("inspect exact repository role authority");
    assert_eq!(repo_acl, (true, true, true, false, false, false, false));

    let bound = server.bind().await.expect("bind production hosted repository server");
    let addr = bound.local_addr();
    let base = format!("http://{addr}");
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    let server_handle = tokio::spawn(async move {
        bound
            .serve_with_shutdown(async move {
                let _ = shutdown_rx.await;
            })
            .await
    });
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("build hosted repository client");

    let (default_status, default_repos) =
        hosted_browser_json(&client, &base, &owner_session, "/api/v1/repos", None).await;
    assert_eq!(default_status, StatusCode::OK);
    let default_ids = default_repos
        .as_array()
        .expect("owner repository list")
        .iter()
        .filter_map(|repo| repo["id"].as_str().map(str::to_owned))
        .collect::<std::collections::HashSet<_>>();
    assert_eq!(
        default_ids,
        std::collections::HashSet::from([team_a_repo.to_string(), org_repo.to_string()])
    );

    let (beta_status, beta_repos) = hosted_browser_json(
        &client,
        &base,
        &owner_session,
        "/api/v1/repos",
        Some(&team_b),
    )
    .await;
    assert_eq!(beta_status, StatusCode::OK);
    let beta_ids = beta_repos
        .as_array()
        .expect("beta repository list")
        .iter()
        .filter_map(|repo| repo["id"].as_str().map(str::to_owned))
        .collect::<std::collections::HashSet<_>>();
    assert_eq!(
        beta_ids,
        std::collections::HashSet::from([team_b_repo.to_string(), org_repo.to_string()])
    );

    let (viewer_status, viewer_repos) =
        hosted_browser_json(&client, &base, &viewer_session, "/api/v1/repos", None).await;
    assert_eq!(viewer_status, StatusCode::OK);
    let viewer_ids = viewer_repos
        .as_array()
        .expect("viewer repository list")
        .iter()
        .filter_map(|repo| repo["id"].as_str().map(str::to_owned))
        .collect::<Vec<_>>();
    assert_eq!(viewer_ids, vec![team_a_repo.to_string()]);

    sqlx::query("UPDATE auth_sessions SET acting_team_id = NULL WHERE id_hash = $1")
        .bind(ah_auth::hash_session_id(&viewer_session))
        .execute(&admin)
        .await
        .expect("remove viewer persisted team hint");
    let (missing_hint_status, missing_hint_repos) =
        hosted_browser_json(&client, &base, &viewer_session, "/api/v1/repos", None).await;
    assert_eq!(missing_hint_status, StatusCode::OK);
    let missing_hint_ids = missing_hint_repos
        .as_array()
        .expect("missing-hint viewer repository list")
        .iter()
        .filter_map(|repo| repo["id"].as_str().map(str::to_owned))
        .collect::<Vec<_>>();
    assert_eq!(
        missing_hint_ids,
        vec![team_a_repo.to_string()],
        "a missing hint must resolve only from live membership, never to broad organization scope"
    );

    sqlx::query(
        "UPDATE team_members SET status = 'removed' \
         WHERE team_id = $1 AND org_id = $2::uuid AND user_id = $3",
    )
    .bind(&team_a)
    .bind(&org_a)
    .bind(&viewer_user)
    .execute(&admin)
    .await
    .expect("revoke viewer team membership");
    let (revoked_membership_status, revoked_membership_repos) =
        hosted_browser_json(&client, &base, &viewer_session, "/api/v1/repos", None).await;
    assert_eq!(revoked_membership_status, StatusCode::OK);
    assert!(
        revoked_membership_repos
            .as_array()
            .expect("revoked-membership viewer repository list")
            .is_empty(),
        "a viewer without live team membership must not fall back to organization-level rows"
    );
    sqlx::query(
        "UPDATE team_members SET status = 'active' \
         WHERE team_id = $1 AND org_id = $2::uuid AND user_id = $3",
    )
    .bind(&team_a)
    .bind(&org_a)
    .bind(&viewer_user)
    .execute(&admin)
    .await
    .expect("restore authoritative viewer team membership");
    sqlx::query("UPDATE auth_sessions SET acting_team_id = $1 WHERE id_hash = $2")
        .bind(&team_a)
        .bind(ah_auth::hash_session_id(&viewer_session))
        .execute(&admin)
        .await
        .expect("restore authoritative viewer team hint");

    for denied_team in [&nonmember_team, &other_org_team] {
        let (status, body) = hosted_browser_json(
            &client,
            &base,
            &owner_session,
            "/api/v1/repos",
            Some(denied_team),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "unowned team selection must fail"
        );
        assert_eq!(body["error"], "forbidden");
    }
    let (malformed_status, _) = hosted_browser_json(
        &client,
        &base,
        &owner_session,
        "/api/v1/repos",
        Some("not-a-team-uuid"),
    )
    .await;
    assert_eq!(malformed_status, StatusCode::FORBIDDEN);
    let conflicting_selection = client
        .get(format!("{base}/api/v1/repos?__ah_selected_team={team_b}"))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={owner_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .header("X-AH-Team", &team_a)
        .send()
        .await
        .expect("conflicting selected-team transports request");
    assert_eq!(conflicting_selection.status(), StatusCode::FORBIDDEN);
    let forged_org = client
        .get(format!("{base}/api/v1/repos"))
        .header("host", "agent-harbor.com")
        .header(
            "Authorization",
            bearer_for_org(&owner_user, &owner_email, &org_b),
        )
        .send()
        .await
        .expect("forged cross-org bearer request");
    assert_eq!(forged_org.status(), StatusCode::FORBIDDEN);

    sqlx::query("UPDATE auth_sessions SET acting_team_id = $1 WHERE id_hash = $2")
        .bind(&nonmember_team)
        .bind(ah_auth::hash_session_id(&owner_session))
        .execute(&admin)
        .await
        .expect("install forged nonmember session team hint");
    let (forged_hint_status, forged_hint_repos) =
        hosted_browser_json(&client, &base, &owner_session, "/api/v1/repos", None).await;
    assert_eq!(forged_hint_status, StatusCode::OK);
    let forged_hint_ids = forged_hint_repos
        .as_array()
        .expect("forged session-hint repository list")
        .iter()
        .filter_map(|repo| repo["id"].as_str().map(str::to_owned))
        .collect::<std::collections::HashSet<_>>();
    let fallback_repo = if team_a < team_b {
        team_a_repo
    } else {
        team_b_repo
    };
    assert_eq!(
        forged_hint_ids,
        std::collections::HashSet::from([fallback_repo.to_string(), org_repo.to_string()]),
        "a forged persisted hint must fall back only to a live membership and never expose its team"
    );
    assert!(!forged_hint_ids.contains(&nonmember_repo.to_string()));
    sqlx::query("UPDATE auth_sessions SET acting_team_id = $1 WHERE id_hash = $2")
        .bind(&team_a)
        .bind(ah_auth::hash_session_id(&owner_session))
        .execute(&admin)
        .await
        .expect("restore authoritative owner session team hint");

    let (branches_status, branches) = hosted_browser_json(
        &client,
        &base,
        &owner_session,
        &format!("/api/v1/repositories/{team_a_repo}/branches"),
        None,
    )
    .await;
    assert_eq!(branches_status, StatusCode::OK);
    assert!(
        branches["branches"]
            .as_array()
            .expect("repository branches")
            .iter()
            .any(|branch| branch["name"] == "alpha-feature")
    );
    let (files_status, files) = hosted_browser_json(
        &client,
        &base,
        &owner_session,
        &format!("/api/v1/repositories/{team_a_repo}/files"),
        None,
    )
    .await;
    assert_eq!(files_status, StatusCode::OK);
    assert!(
        files["files"]
            .as_array()
            .expect("repository files")
            .iter()
            .any(|file| file["path"] == "src/main.rs")
    );
    let (autocomplete_status, autocomplete) = hosted_browser_json(
        &client,
        &base,
        &owner_session,
        &format!("/api/v1/repositories/{team_a_repo}/autocomplete?types=files&q=main"),
        None,
    )
    .await;
    assert_eq!(autocomplete_status, StatusCode::OK);
    assert!(
        autocomplete["files"]
            .as_array()
            .expect("repository autocomplete files")
            .iter()
            .any(|file| file["path"] == "src/main.rs")
    );
    for forbidden_repo in [team_b_repo, other_org_repo] {
        let (status, _) = hosted_browser_json(
            &client,
            &base,
            &owner_session,
            &format!("/api/v1/repositories/{forbidden_repo}/files"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
    let (viewer_org_repo_status, _) = hosted_browser_json(
        &client,
        &base,
        &viewer_session,
        &format!("/api/v1/repositories/{org_repo}/files"),
        None,
    )
    .await;
    assert_eq!(viewer_org_repo_status, StatusCode::NOT_FOUND);

    let semantic_allowed = client
        .get(format!("{base}/api/v1/semantic-search/status"))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={owner_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .query(&[("workspace_path", team_a_root.to_string_lossy().as_ref())])
        .send()
        .await
        .expect("authorized semantic repository workspace status");
    assert_eq!(semantic_allowed.status(), StatusCode::OK);
    let semantic_forbidden = client
        .get(format!("{base}/api/v1/semantic-search/status"))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={owner_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .query(&[("workspace_path", team_b_root.to_string_lossy().as_ref())])
        .send()
        .await
        .expect("cross-team semantic repository workspace status");
    assert_eq!(semantic_forbidden.status(), StatusCode::NOT_FOUND);

    let viewer_team_session = client
        .get(format!("{base}/api/v1/semantic-search/status"))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={viewer_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .query(&[(
            "workspace_path",
            team_a_session_root.to_string_lossy().as_ref(),
        )])
        .send()
        .await
        .expect("viewer team-session workspace status");
    // Batch P1 review: in a hosted deployment a session's workspace path names
    // a directory on its executor, never one on this server, so it is not an
    // index a tenant may open here (only a registered repository root is, as
    // for `POST /api/v1/snapshots`). The session-path ownership rule applies
    // where sessions run on the server (`tenant_isolation`
    // `semantic-search-workspace-isolation`).
    assert_eq!(viewer_team_session.status(), StatusCode::NOT_FOUND);
    let viewer_org_session = client
        .get(format!("{base}/api/v1/semantic-search/status"))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={viewer_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .query(&[(
            "workspace_path",
            org_session_root.to_string_lossy().as_ref(),
        )])
        .send()
        .await
        .expect("viewer organization-session workspace status");
    assert_eq!(viewer_org_session.status(), StatusCode::NOT_FOUND);
    let owner_org_session = client
        .get(format!("{base}/api/v1/semantic-search/status"))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={owner_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .query(&[(
            "workspace_path",
            org_session_root.to_string_lossy().as_ref(),
        )])
        .send()
        .await
        .expect("owner organization-session workspace status");
    assert_eq!(owner_org_session.status(), StatusCode::NOT_FOUND);
    let owner_other_team_session = client
        .get(format!("{base}/api/v1/semantic-search/status"))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={owner_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .query(&[(
            "workspace_path",
            team_b_session_root.to_string_lossy().as_ref(),
        )])
        .send()
        .await
        .expect("cross-team session workspace status");
    assert_eq!(owner_other_team_session.status(), StatusCode::NOT_FOUND);

    let snapshot_allowed = client
        .post(format!("{base}/api/v1/snapshots"))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={owner_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .header("X-CSRF-Token", &owner_csrf)
        .json(&serde_json::json!({
            "workspacePath": team_a_root.to_string_lossy(),
            "name": "signed-request-team-a-repository"
        }))
        .send()
        .await
        .expect("authorized repository workspace snapshot");
    assert_eq!(snapshot_allowed.status(), StatusCode::CREATED);
    let snapshot_forbidden = client
        .post(format!("{base}/api/v1/snapshots"))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={owner_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .header("X-CSRF-Token", &owner_csrf)
        .json(&serde_json::json!({
            "workspacePath": team_b_root.to_string_lossy(),
            "name": "cross-team-repository-must-not-snapshot"
        }))
        .send()
        .await
        .expect("cross-team repository workspace snapshot");
    assert_eq!(snapshot_forbidden.status(), StatusCode::NOT_FOUND);
    let session_snapshot_forbidden = client
        .post(format!("{base}/api/v1/snapshots"))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={owner_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .header("X-CSRF-Token", &owner_csrf)
        .json(&serde_json::json!({
            "sessionId": team_b_session,
            "name": "cross-team-session-must-not-snapshot"
        }))
        .send()
        .await
        .expect("cross-team session snapshot");
    assert_eq!(session_snapshot_forbidden.status(), StatusCode::NOT_FOUND);
    let viewer_org_snapshot_forbidden = client
        .post(format!("{base}/api/v1/snapshots"))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={viewer_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .header("X-CSRF-Token", &viewer_csrf)
        .json(&serde_json::json!({
            "workspacePath": org_session_root.to_string_lossy(),
            "name": "viewer-org-session-must-not-snapshot"
        }))
        .send()
        .await
        .expect("viewer organization-session workspace snapshot");
    assert_eq!(
        viewer_org_snapshot_forbidden.status(),
        StatusCode::NOT_FOUND
    );

    log.record(format!(
        "request={} repos={{team_a:{team_a_repo},org:{org_repo},team_b:{team_b_repo},other:{other_org_repo}}}",
        names.request
    ));
    shutdown_tx.send(()).expect("request hosted repository shutdown");
    tokio::time::timeout(Duration::from_secs(20), server_handle)
        .await
        .expect("hosted repository server shutdown deadline")
        .expect("join hosted repository server")
        .expect("hosted repository server shutdown");
    for handle in dependency_abort_handles {
        handle.abort();
    }
    request_database.pool().close().await;
    drop(request_database);
    assert_no_restricted_backends(&admin, &names, "hosted repository shutdown", &mut log).await;
    admin.close().await;
    fixture.release().await;
}

// ============================================================================
// (c) agent-execution routes stay reachable through the unified app.
// ============================================================================

#[tokio::test]
async fn rest_server_agent_execution_routes_stay_reachable() {
    let mut log = TestLog::new("agent-routes-normal-shutdown");
    let _ = tracing_subscriber::fmt::try_init();
    let admin_url = postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    // The one-shot migrator prepares `public` before the full `Server` boot, so
    // give this test its own database. The prepared serving path then receives
    // only restricted request and maintenance identities.
    let dbname = format!("hostedboot_{}", uniq());
    let url = create_test_database(&admin_url, &dbname).await;
    let admin = admin_pool(&url).await;
    // Product and platform tables share production's `public` data schema while
    // cluster-global roles/security schemas stay unique under parallel tests.
    let names = shared_public_names();
    // Guard the cluster-global footprint from here on: an abort after this
    // point must still release it (see `HostedFixture`).
    let mut fixture = HostedFixture::with_database(&test_log_dir(), &admin_url, &dbname, &names);
    // The one-shot migrator creates the product schema from the genesis
    // migration and prepares the platform catalog; the server then boots
    // against that prepared database with restricted identities only.
    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_key: test_support::org_context_key_for_tests(),
        hosted_migrator: test_support::hosted_migrator_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("full-current one-shot must create product schema + prepare platform");
    let serving_url = test_support::prepare_request_login(&admin, &url, &names).await;
    let maintenance_url = test_support::prepare_maintenance_login(&admin, &url, &names).await;
    let worker_url = prepare_product_worker_login(&admin, &url, &names).await;
    let browser_e2e = std::env::var_os("AHPR_BROWSER_E2E").is_some();
    if browser_e2e {
        let webui_dir = std::env::var("AH_WEBUI_DIR")
            .expect("AHPR_BROWSER_E2E requires AH_WEBUI_DIR from webui-build-csr");
        assert!(
            std::path::Path::new(&webui_dir).join("index.html").is_file(),
            "AH_WEBUI_DIR must contain the production CSR index.html"
        );
    }
    let (_executor_ca_dir, executor_ca_cert, executor_ca_key) = test_executor_ca();

    let seed = schema_pool(&url, &names).await;
    const TEAM_DEFAULT: &str = "11111111-1111-4111-8111-111111111111";
    const TEAM_SECOND: &str = "22222222-2222-4222-8222-222222222222";
    const TEAM_CROSS_ORG: &str = "33333333-3333-4333-8333-333333333333";
    const TEAM_NONMEMBER: &str = "44444444-4444-4444-8444-444444444444";
    const TEAM_INACTIVE: &str = "55555555-5555-4555-8555-555555555555";
    const TEAM_SAME_ORG_NONMEMBER: &str = "66666666-6666-4666-8666-666666666666";
    const TEAM_UNKNOWN: &str = "99999999-9999-4999-8999-999999999999";
    const CROSS_ORG: &str = "ffffffff-ffff-4fff-bfff-fffffffffff1";
    const NONMEMBER_ORG: &str = "ffffffff-ffff-4fff-bfff-fffffffffff2";
    let web_email = format!("webui-{}@example.test", uniq());
    let web_user = create_user(&seed, &web_email).await;
    let web_org = create_org(&seed, &format!("webui-org-{}", uniq()), &web_user).await;
    let web_team = create_team(
        &seed,
        &web_org,
        &web_user,
        TEAM_DEFAULT,
        "Alpha",
        &format!("webui-team-{}", uniq()),
        "active",
    )
    .await;
    let second_team = create_team(
        &seed,
        &web_org,
        &web_user,
        TEAM_SECOND,
        "Beta",
        &format!("webui-team-second-{}", uniq()),
        "active",
    )
    .await;
    let cross_org = create_org_with_id(
        &seed,
        CROSS_ORG,
        &format!("cross-org-{}", uniq()),
        &web_user,
    )
    .await;
    let cross_team = create_team(
        &seed,
        &cross_org,
        &web_user,
        TEAM_CROSS_ORG,
        "Gamma",
        &format!("cross-team-{}", uniq()),
        "active",
    )
    .await;
    let inactive_team = create_team(
        &seed,
        &web_org,
        &web_user,
        TEAM_INACTIVE,
        "Inactive",
        &format!("inactive-team-{}", uniq()),
        "inactive",
    )
    .await;

    // A second user owns both a same-org team and a separate-org team. The
    // authenticated browser belongs to neither: the former is the decisive
    // intra-org ownership control, while the latter retains the hard RLS/org
    // isolation control.
    let other_user = create_user(&seed, &format!("other-{}@example.test", uniq())).await;
    let same_org_nonmember_team = create_team(
        &seed,
        &web_org,
        &other_user,
        TEAM_SAME_ORG_NONMEMBER,
        "Same Org Forbidden",
        &format!("same-org-forbidden-team-{}", uniq()),
        "active",
    )
    .await;
    let other_org = create_org_with_id(
        &seed,
        NONMEMBER_ORG,
        &format!("other-org-{}", uniq()),
        &other_user,
    )
    .await;
    let other_team = create_team(
        &seed,
        &other_org,
        &other_user,
        TEAM_NONMEMBER,
        "Forbidden",
        &format!("other-team-{}", uniq()),
        "active",
    )
    .await;
    let raw_session = format!("hosted-cookie-{}", uniq());
    let csrf_token = format!("csrf-{}", uniq());
    sqlx::query(
        "INSERT INTO auth_sessions \
         (id_hash, user_id, auth_level, csrf_token, acting_org_id, acting_team_id, expires_at) \
         VALUES ($1, $2, 'authenticated', $3, $4::uuid, $5, NOW() + INTERVAL '15 minutes')",
    )
    .bind(ah_auth::hash_session_id(&raw_session))
    .bind(&web_user)
    .bind(&csrf_token)
    .bind(&web_org)
    .bind(&web_team)
    .execute(&seed)
    .await
    .expect("seed real hosted WebUI cookie session");

    // Viewer control for the explicit `team_id IS NULL` policy: the user is a
    // live member of both the org and default team, but is not an org operator.
    let viewer_user = create_user(&seed, &format!("viewer-{}@example.test", uniq())).await;
    sqlx::query(
        "INSERT INTO org_members (id, org_id, user_id, role) VALUES ($1, $2::uuid, $3, 'viewer')",
    )
    .bind(format!("viewer-org-membership-{}", uniq()))
    .bind(&web_org)
    .bind(&viewer_user)
    .execute(&seed)
    .await
    .expect("seed viewer org membership");
    sqlx::query(
        "INSERT INTO team_members (id, team_id, org_id, user_id, role, status) \
         VALUES ($1, $2, $3::uuid, $4, 'viewer', 'active')",
    )
    .bind(format!("viewer-team-membership-{}", uniq()))
    .bind(&web_team)
    .bind(&web_org)
    .bind(&viewer_user)
    .execute(&seed)
    .await
    .expect("seed viewer team membership");
    let viewer_raw_session = format!("hosted-viewer-cookie-{}", uniq());
    sqlx::query(
        "INSERT INTO auth_sessions \
         (id_hash, user_id, auth_level, csrf_token, acting_org_id, acting_team_id, expires_at) \
         VALUES ($1, $2, 'authenticated', $3, $4::uuid, $5, NOW() + INTERVAL '15 minutes')",
    )
    .bind(ah_auth::hash_session_id(&viewer_raw_session))
    .bind(&viewer_user)
    .bind(format!("viewer-csrf-{}", uniq()))
    .bind(&web_org)
    .bind(&web_team)
    .execute(&seed)
    .await
    .expect("seed viewer hosted cookie session");
    assert_hosted_parity_store_paths(&url, &web_org).await;
    seed.close().await;

    let catalog_before_serving = hosted_catalog_fingerprint(&admin, &names).await;

    // Boot the FULL real ah-rest-server through the production `Server::new` path
    // with the real-hosted surface enabled (multi-tenant + platform + PG, NOT the
    // readiness fixtures), with the per-run-unique PgNames seam.
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: serving_url.clone(),
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        jwt_issuers: Some(vec!["https://platform.agentharbor.test".to_string()]),
        jwt_audiences: Some(vec!["agent-harbor-rest".to_string()]),
        platform: PlatformConfig {
            enabled: true,
            local_identity_fixtures_enabled: false,
            billing_service_url: None,
            serving_database_url: Some(serving_url.clone()),
            worker_database_url: Some(worker_url),
            maintenance_database_url: Some(maintenance_url),
            org_context_signer: Some(test_support::org_context_signer_for_tests()),
            sso_secrets_kek: Some(test_sso_kek()),
            canonical_origin: None,
            front_door_origin_hosts: Vec::new(),
            marketing_root: None,
            executor_svid_ca_cert_path: Some(executor_ca_cert),
            executor_svid_ca_key_path: Some(executor_ca_key),
            executor_trust_domain: Some("executors.agentharbor.test".to_string()),
            executor_gateway_url: Some("https://gateway.agentharbor.test".to_string()),
            byo_executor_enabled: true,
            managed_executor_enabled: false,
            self_enroll_mints_per_minute: None,
            sdk_token_key: ah_rest_server::sdk_auth::SdkTokenKey::from_bytes(&[0x5du8; 32]),
            executor_credential_key: ah_local_db::ExecutorCredentialKey::from_bytes(&[0x6eu8; 32]),
            max_session_lifetime_secs: None,
            executor_svid_lifetime_secs: None,
        },
        hosted_pg_names: Some(names.clone()),
        enable_webui: browser_e2e,
        ..Default::default()
    };

    let server = match Server::new(config).await {
        Ok(s) => s,
        Err(e) => {
            teardown(&admin, &names).await;
            admin.close().await;
            fixture.release().await;
            panic!("the unified real-hosted ah-rest-server must boot: {e}");
        }
    };
    let catalog_after_serving = hosted_catalog_fingerprint(&admin, &names).await;
    assert_eq!(
        catalog_after_serving, catalog_before_serving,
        "prepared real-hosted serving performed a migration or catalog write"
    );
    let default_data = seed_team_dashboard_fixture(&admin, &web_org, &web_team, "alpha", 1).await;
    let second_data = seed_team_dashboard_fixture(&admin, &web_org, &second_team, "beta", 2).await;
    let cross_data = seed_team_dashboard_fixture(&admin, &cross_org, &cross_team, "gamma", 3).await;
    let other_data =
        seed_team_dashboard_fixture(&admin, &other_org, &other_team, "forbidden", 4).await;
    let same_org_nonmember_data = seed_team_dashboard_fixture(
        &admin,
        &web_org,
        &same_org_nonmember_team,
        "same-org-forbidden",
        1,
    )
    .await;
    let slash_session_id = format!("session/beta-{}", uniq());
    let dot_session_id = format!("session.beta-{}", uniq());
    let org_level_session_id = format!("session-org-level-{}", uniq());
    seed_live_byo_gateways(&admin, &default_data, &web_org, &web_team, 'a').await;
    seed_live_byo_gateways(&admin, &second_data, &web_org, &second_team, 'b').await;
    seed_live_byo_gateways(&admin, &cross_data, &cross_org, &cross_team, 'c').await;
    seed_live_byo_gateways(&admin, &other_data, &other_org, &other_team, 'd').await;
    seed_live_byo_gateways(
        &admin,
        &same_org_nonmember_data,
        &web_org,
        &same_org_nonmember_team,
        'e',
    )
    .await;
    let bound = server.bind().await.expect("bind unified hosted server");
    let addr = bound.local_addr();
    let base = format!("http://{addr}");
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    let handle = tokio::spawn(async move {
        bound
            .serve_with_shutdown(async move {
                let _ = shutdown_rx.await;
            })
            .await
    });

    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();

    // `/api/v1/version` is a public agent-execution route: the front-door passes
    // `/api/*` through; the handler answers 200. It is NOT bounced.
    let version = tokio::time::timeout(
        Duration::from_secs(10),
        client.get(format!("{base}/api/v1/version")).send(),
    )
    .await
    .expect("version request timed out")
    .expect("version request reaches the already-bound listener");
    assert!(
        !version.status().is_redirection(),
        "/api/v1/version must not be redirected by the front-door"
    );
    assert!(version.status().is_success());

    let unauthenticated_me = client
        .get(format!("{base}/api/v1/user/me"))
        .header("host", "agent-harbor.com")
        .send()
        .await
        .expect("unauthenticated current-user request reaches front door");
    assert_eq!(
        unauthenticated_me.status(),
        StatusCode::UNAUTHORIZED,
        "the current-user route must stay authentication-gated"
    );
    assert!(
        unauthenticated_me.headers().get("location").is_none(),
        "an unauthenticated API request must return JSON 401, not redirect"
    );

    if browser_e2e {
        let unauthenticated_webui = client
            .get(&base)
            .header("host", "agent-harbor.com")
            .header(reqwest::header::ACCEPT, "text/html")
            .send()
            .await
            .expect("unauthenticated production WebUI navigation reaches front door");
        assert_eq!(
            unauthenticated_webui.status(),
            StatusCode::FOUND,
            "the outer production front door must deny an unauthenticated WebUI navigation"
        );
        assert!(
            unauthenticated_webui
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|location| location.starts_with("https://get.agent-harbor.com/")),
            "the denied WebUI navigation must point at the configured marketing boundary"
        );
    }

    let current_user = client
        .get(format!("{base}/api/v1/user/me"))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .send()
        .await
        .expect("authenticated current-user request reaches the real platform router");
    assert_eq!(
        current_user.status(),
        StatusCode::OK,
        "a live hosted cookie must resolve GET /api/v1/user/me on the unified production surface"
    );
    let current_user: serde_json::Value = current_user.json().await.expect("current-user JSON");
    assert_eq!(current_user["id"], web_user);
    assert_eq!(current_user["userId"], web_user);
    assert_eq!(current_user["email"], web_email);
    assert_eq!(current_user["tenantId"], web_org);
    assert_eq!(current_user["orgId"], web_org);
    assert_eq!(current_user["org_id"], web_org);
    assert_eq!(current_user["isPlatformAdmin"], false);
    let teams = current_user["teams"].as_array().expect("current-user teams");
    assert_eq!(teams.len(), 3, "every live team membership is returned");
    for expected in [&web_team, &second_team, &cross_team] {
        assert!(teams.iter().any(|team| team["team_id"] == *expected));
    }
    assert!(
        teams
            .iter()
            .any(|team| team["team_id"] == cross_team && team["org_id"] == cross_org),
        "an authorized cross-org team must be offered by the live profile"
    );
    assert!(
        teams.iter().all(|team| team["team_id"] != other_team),
        "another user's team must never leak through /api/v1/user/me"
    );
    assert!(
        teams.iter().all(|team| team["team_id"] != same_org_nonmember_team),
        "a same-org team without live membership must never leak through /api/v1/user/me"
    );
    assert!(
        teams.iter().all(|team| team["org_id"] != other_org),
        "another user's org must never leak through /api/v1/user/me"
    );
    assert!(
        teams.iter().all(|team| team["team_id"] != inactive_team),
        "an inactive team must disappear from the live switcher"
    );

    // Absence is explicitly deterministic: the live session's acting org plus
    // its re-verified acting team (TEAM_DEFAULT), not an org aggregate. Every
    // explicit case below must change all three user-visible data surfaces.
    for (label, selected_team, expected) in [
        ("absent deterministic default", None, &default_data),
        ("explicit default", Some(web_team.as_str()), &default_data),
        (
            "same-org non-default",
            Some(second_team.as_str()),
            &second_data,
        ),
        (
            "authorized cross-org",
            Some(cross_team.as_str()),
            &cross_data,
        ),
    ] {
        let (task_status, task_body) =
            hosted_browser_json(&client, &base, &raw_session, "/api/v1/tasks", selected_team).await;
        assert_eq!(task_status, StatusCode::OK, "{label}: task status");
        let task_ids: Vec<_> = task_body["tasks"]
            .as_array()
            .expect("task items")
            .iter()
            .filter_map(|item| item["id"].as_str())
            .collect();
        assert_eq!(
            task_ids,
            vec![expected.task_id.as_str()],
            "{label}: task scope"
        );

        let (session_status, session_body) = hosted_browser_json(
            &client,
            &base,
            &raw_session,
            "/api/v1/sessions",
            selected_team,
        )
        .await;
        assert_eq!(session_status, StatusCode::OK, "{label}: session status");
        let session_ids: Vec<_> = session_body["items"]
            .as_array()
            .expect("session items")
            .iter()
            .filter_map(|item| item["id"].as_str())
            .collect();
        assert_eq!(
            session_ids,
            vec![expected.session_id.as_str()],
            "{label}: session scope"
        );

        let (executor_status, executor_body) = hosted_browser_json(
            &client,
            &base,
            &raw_session,
            "/api/v1/executors",
            selected_team,
        )
        .await;
        assert_eq!(executor_status, StatusCode::OK, "{label}: executor status");
        let executor_ids: std::collections::HashSet<_> = executor_body["items"]
            .as_array()
            .expect("executor items")
            .iter()
            .filter_map(|item| item["id"].as_str())
            .collect();
        assert_eq!(
            executor_ids,
            expected.executor_ids.iter().map(String::as_str).collect(),
            "{label}: durable BYO inventory scope"
        );

        let (summary_status, summary_body) = hosted_browser_json(
            &client,
            &base,
            &raw_session,
            "/api/v1/executors/summary",
            selected_team,
        )
        .await;
        assert_eq!(
            summary_status,
            StatusCode::OK,
            "{label}: executor summary status"
        );
        assert_eq!(
            summary_body["total"],
            expected.executor_ids.len(),
            "{label}: executor summary total"
        );
        assert_eq!(
            summary_body["available"],
            expected.executor_ids.len(),
            "{label}: executor summary available"
        );
        assert_eq!(
            summary_body["byOs"]["unknown"]["total"],
            expected.executor_ids.len(),
            "{label}: executor summary durable unknown-OS bucket"
        );
    }

    // Keep special encoded-id fixtures out of the dashboard cardinality proof
    // above. They are inserted only for the following by-id route probes.
    let slash_task_id = seed_team_session_with_id(
        &admin,
        &web_org,
        &second_team,
        &slash_session_id,
        "beta-slash",
    )
    .await;
    let dot_task_id =
        seed_team_session_with_id(&admin, &web_org, &second_team, &dot_session_id, "beta-dot")
            .await;

    let websocket_request = |session_id: &str, selected_team: Option<&str>| {
        let selected = selected_team
            .map(|team| format!("&__ah_selected_team={team}"))
            .unwrap_or_default();
        client
            .get(format!(
                "{base}/api/v1/sessions/{session_id}/terminal?mode=observer{selected}"
            ))
            .header("host", "agent-harbor.com")
            .header(
                reqwest::header::COOKIE,
                format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
            )
            .header(reqwest::header::CONNECTION, "upgrade")
            .header(reqwest::header::UPGRADE, "websocket")
            .header("sec-websocket-version", "13")
            .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
    };

    // Middleware-order regression: this ordinary owning-team request can only
    // succeed when tenant middleware has populated TenantContext/TeamContext
    // before the session-scope middleware runs. Pair it with the same-org
    // foreign-team 404 below so bypassing the scope layer cannot make the test
    // pass accidentally.
    //
    // A selected team is resource ownership, not merely a way to choose the
    // surrounding org. Prove the same-org boundary on every transport class:
    // ordinary JSON detail, raw HTML, native EventSource and terminal WebSocket.
    let own_detail = client
        .get(format!(
            "{base}/api/v1/sessions/{}",
            default_data.session_id
        ))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .header("X-AH-Team", &web_team)
        .send()
        .await
        .expect("owning-team detail request");
    let own_detail_status = own_detail.status();
    if own_detail_status != StatusCode::OK {
        let body = own_detail.text().await.expect("owning-team detail error body");
        panic!("owning-team detail status={own_detail_status} body={body}");
    }

    sqlx::query(
        "INSERT INTO sessions (id, org_id, team_id, status, started_at) \
         VALUES ($1, $2::uuid, NULL, 'running', NOW())",
    )
    .bind(&org_level_session_id)
    .bind(&web_org)
    .execute(&admin)
    .await
    .expect("seed explicit org-level session");
    let owner_org_level = client
        .get(format!("{base}/api/v1/sessions/{org_level_session_id}"))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .header("X-AH-Team", &web_team)
        .send()
        .await
        .expect("owner org-level session request");
    assert_eq!(
        owner_org_level.status(),
        StatusCode::OK,
        "org owner may address an explicitly unassigned session"
    );
    let viewer_org_level = client
        .get(format!("{base}/api/v1/sessions/{org_level_session_id}"))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={viewer_raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .header("X-AH-Team", &web_team)
        .send()
        .await
        .expect("viewer org-level session request");
    assert_eq!(
        viewer_org_level.status(),
        StatusCode::NOT_FOUND,
        "org-level resources are reserved for owner/operator, not ordinary viewers"
    );
    sqlx::query("DELETE FROM sessions WHERE id = $1")
        .bind(&org_level_session_id)
        .execute(&admin)
        .await
        .expect("remove org-level role-policy fixture before dashboard assertions");

    let own_raw = client
        .get(format!(
            "{base}/api/v1/sessions/{}/conversation?format=html",
            default_data.session_id
        ))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .header("X-AH-Team", &web_team)
        .send()
        .await
        .expect("owning-team raw request");
    assert_eq!(own_raw.status(), StatusCode::OK);
    assert!(
        own_raw
            .text()
            .await
            .expect("owning-team raw body")
            .contains("alpha cross-org selected-team native event"),
        "owning Alpha raw resource must contain its durable event"
    );

    let mut own_sse = client
        .get(format!(
            "{base}/api/v1/sessions/{}/events?from=0&__ah_selected_team={}",
            default_data.session_id, web_team
        ))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .send()
        .await
        .expect("owning-team native SSE request");
    assert_eq!(own_sse.status(), StatusCode::OK);
    let mut own_sse_body = String::new();
    for _ in 0..8 {
        match tokio::time::timeout(Duration::from_secs(2), own_sse.chunk()).await {
            Ok(Ok(Some(chunk))) => {
                own_sse_body.push_str(&String::from_utf8_lossy(&chunk));
                if own_sse_body.contains("alpha cross-org selected-team native event") {
                    break;
                }
            }
            Ok(Ok(None)) => break,
            Ok(Err(error)) => panic!("read owning-team SSE body: {error}"),
            Err(_) => continue,
        }
    }
    assert!(
        own_sse_body.contains("alpha cross-org selected-team native event"),
        "owning Alpha SSE must deliver its durable event; body={own_sse_body:?}"
    );
    let own_ws = websocket_request(&default_data.session_id, Some(web_team.as_str()))
        .send()
        .await
        .expect("owning-team terminal request");
    assert_eq!(own_ws.status(), StatusCode::SWITCHING_PROTOCOLS);

    let other_selected_from_alpha = client
        .get(format!("{base}/api/v1/sessions/{}", second_data.session_id))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .header("X-AH-Team", &web_team)
        .send()
        .await
        .expect("same-org other-team detail control");
    assert_eq!(
        other_selected_from_alpha.status(),
        StatusCode::NOT_FOUND,
        "selected Alpha must not address a Beta-owned session despite membership in both"
    );
    let other_selected_from_beta = client
        .get(format!("{base}/api/v1/sessions/{}", second_data.session_id))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .header("X-AH-Team", &second_team)
        .send()
        .await
        .expect("same-org owning-team detail control");
    assert_eq!(other_selected_from_beta.status(), StatusCode::OK);

    // The router matches the encoded URI segment but every handler receives the
    // once-decoded Axum Path capture. The pre-handler ownership gate must use
    // that exact same capture. A raw-path gate would look up the literal `%2D`
    // alias, see no scope, and let the handler resolve this real Beta row under
    // Alpha's org-only context.
    let encoded_beta_id = second_data.session_id.replacen('-', "%2D", 1);
    assert_ne!(encoded_beta_id, second_data.session_id);
    let encoded_beta_detail_for_alpha = client
        .get(format!(
            "{base}/api/v1/sessions/{encoded_beta_id}?view=full"
        ))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .header("X-AH-Team", &web_team)
        .send()
        .await
        .expect("encoded Beta detail from selected Alpha");
    assert_eq!(
        encoded_beta_detail_for_alpha.status(),
        StatusCode::NOT_FOUND,
        "encoded alias must not bypass selected-team detail ownership"
    );

    let encoded_beta_raw_for_alpha = client
        .get(format!(
            "{base}/api/v1/sessions/{encoded_beta_id}/conversation?format=html"
        ))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .header("X-AH-Team", &web_team)
        .send()
        .await
        .expect("encoded Beta raw resource from selected Alpha");
    assert_eq!(encoded_beta_raw_for_alpha.status(), StatusCode::NOT_FOUND);

    let encoded_beta_sse_for_alpha = client
        .get(format!(
            "{base}/api/v1/sessions/{encoded_beta_id}/events?from=0&__ah_selected_team={web_team}"
        ))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .send()
        .await
        .expect("encoded Beta SSE from selected Alpha");
    assert_eq!(encoded_beta_sse_for_alpha.status(), StatusCode::NOT_FOUND);

    let encoded_beta_ws_for_alpha = websocket_request(&encoded_beta_id, Some(web_team.as_str()))
        .send()
        .await
        .expect("encoded Beta terminal from selected Alpha");
    assert_eq!(encoded_beta_ws_for_alpha.status(), StatusCode::NOT_FOUND);

    // Detail has GET/PUT/DELETE handlers, while HEAD is routed through GET.
    // State-changing cookie requests include the real CSRF token so each method
    // reaches the same ownership boundary instead of failing earlier on CSRF.
    for method in [
        reqwest::Method::GET,
        reqwest::Method::HEAD,
        reqwest::Method::PUT,
        reqwest::Method::DELETE,
    ] {
        let response = client
            .request(
                method.clone(),
                format!("{base}/api/v1/sessions/{encoded_beta_id}?method-probe=1"),
            )
            .header("host", "agent-harbor.com")
            .header(
                reqwest::header::COOKIE,
                format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
            )
            .header("X-AH-Team", &web_team)
            .header("X-CSRF-Token", &csrf_token)
            .send()
            .await
            .unwrap_or_else(|error| panic!("encoded Beta {method} request: {error}"));
        assert_eq!(
            response.status(),
            StatusCode::NOT_FOUND,
            "encoded alias must be denied for routed method {method}"
        );
    }

    // Selecting the owning Beta team makes the same encoded resource fully
    // interactive across JSON, raw, EventSource, and WebSocket transports.
    let encoded_beta_detail_for_beta = client
        .get(format!(
            "{base}/api/v1/sessions/{encoded_beta_id}?view=full"
        ))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .header("X-AH-Team", &second_team)
        .send()
        .await
        .expect("encoded Beta detail from selected Beta");
    assert_eq!(encoded_beta_detail_for_beta.status(), StatusCode::OK);
    let encoded_beta_detail_body: serde_json::Value =
        encoded_beta_detail_for_beta.json().await.expect("encoded Beta detail JSON");
    assert_eq!(
        encoded_beta_detail_body["id"], second_data.session_id,
        "handler and gate must resolve the same decoded session id"
    );

    let encoded_beta_raw_for_beta = client
        .get(format!(
            "{base}/api/v1/sessions/{encoded_beta_id}/conversation?format=html"
        ))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .header("X-AH-Team", &second_team)
        .send()
        .await
        .expect("encoded Beta raw resource from selected Beta");
    assert_eq!(encoded_beta_raw_for_beta.status(), StatusCode::OK);
    assert!(
        encoded_beta_raw_for_beta
            .text()
            .await
            .expect("encoded Beta raw body")
            .contains("beta cross-org selected-team native event")
    );

    let mut encoded_beta_sse_for_beta = client
        .get(format!(
            "{base}/api/v1/sessions/{encoded_beta_id}/events?from=0&__ah_selected_team={second_team}"
        ))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .send()
        .await
        .expect("encoded Beta SSE from selected Beta");
    assert_eq!(encoded_beta_sse_for_beta.status(), StatusCode::OK);
    let mut encoded_beta_sse_body = String::new();
    for _ in 0..8 {
        match tokio::time::timeout(Duration::from_secs(2), encoded_beta_sse_for_beta.chunk()).await
        {
            Ok(Ok(Some(chunk))) => {
                encoded_beta_sse_body.push_str(&String::from_utf8_lossy(&chunk));
                if encoded_beta_sse_body.contains("beta cross-org selected-team native event") {
                    break;
                }
            }
            Ok(Ok(None)) => break,
            Ok(Err(error)) => panic!("read encoded Beta SSE body: {error}"),
            Err(_) => continue,
        }
    }
    assert!(
        encoded_beta_sse_body.contains("beta cross-org selected-team native event"),
        "encoded Beta SSE must deliver the owning session event; body={encoded_beta_sse_body:?}"
    );

    let encoded_beta_ws_for_beta = websocket_request(&encoded_beta_id, Some(second_team.as_str()))
        .send()
        .await
        .expect("encoded Beta terminal from selected Beta");
    assert_eq!(
        encoded_beta_ws_for_beta.status(),
        StatusCode::SWITCHING_PROTOCOLS
    );

    // Dot and unreserved characters are valid encoded aliases and must retain
    // ownership; double encoding is decoded exactly once and cannot alias the
    // original id. Invalid UTF-8 is rejected by Axum before either gate/handler.
    let encoded_unreserved_beta_id = encoded_beta_id.replacen('s', "%73", 1);
    let encoded_unreserved = client
        .get(format!(
            "{base}/api/v1/sessions/{encoded_unreserved_beta_id}"
        ))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .header("X-AH-Team", &second_team)
        .send()
        .await
        .expect("encoded unreserved session request");
    assert_eq!(encoded_unreserved.status(), StatusCode::OK);

    let encoded_dot_id = dot_session_id.replace('.', "%2E");
    for (selected_team, expected_status) in [
        (web_team.as_str(), StatusCode::NOT_FOUND),
        (second_team.as_str(), StatusCode::OK),
    ] {
        let response = client
            .get(format!("{base}/api/v1/sessions/{encoded_dot_id}"))
            .header("host", "agent-harbor.com")
            .header(
                reqwest::header::COOKIE,
                format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
            )
            .header("X-AH-Team", selected_team)
            .send()
            .await
            .expect("encoded-dot session request");
        assert_eq!(
            response.status(),
            expected_status,
            "encoded dot selected_team={selected_team}"
        );
        if expected_status == StatusCode::OK {
            let body: serde_json::Value = response.json().await.expect("encoded-dot detail JSON");
            assert_eq!(body["id"], dot_session_id);
        }
    }

    for encoded_id in [
        encoded_beta_id.replacen("%2D", "%252D", 1),
        encoded_beta_id.replacen("%2D", "%ZZ", 1),
    ] {
        let response = client
            .get(format!("{base}/api/v1/sessions/{encoded_id}"))
            .header("host", "agent-harbor.com")
            .header(
                reqwest::header::COOKIE,
                format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
            )
            .header("X-AH-Team", &second_team)
            .send()
            .await
            .expect("non-alias encoded session request");
        assert_eq!(
            response.status(),
            StatusCode::NOT_FOUND,
            "encoded_id={encoded_id}"
        );
    }
    let invalid_utf8_beta = client
        .get(format!(
            "{base}/api/v1/sessions/{}",
            encoded_beta_id.replacen("%2D", "%FF", 1)
        ))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .header("X-AH-Team", &second_team)
        .send()
        .await
        .expect("invalid UTF-8 session request");
    assert_eq!(invalid_utf8_beta.status(), StatusCode::BAD_REQUEST);

    // Encoded slash remains a single route capture and is decoded before both
    // authorization and the handler. The raw slash form does not match this
    // route, and a double encoding is not decoded twice.
    let encoded_slash_id = slash_session_id.replace('/', "%2F");
    for (selected_team, expected_status) in [
        (web_team.as_str(), StatusCode::NOT_FOUND),
        (second_team.as_str(), StatusCode::OK),
    ] {
        let response = client
            .get(format!(
                "{base}/api/v1/sessions/{encoded_slash_id}?source=client"
            ))
            .header("host", "agent-harbor.com")
            .header(
                reqwest::header::COOKIE,
                format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
            )
            .header("X-AH-Team", selected_team)
            .send()
            .await
            .expect("encoded-slash session request");
        assert_eq!(
            response.status(),
            expected_status,
            "selected_team={selected_team}"
        );
        if expected_status == StatusCode::OK {
            let body: serde_json::Value = response.json().await.expect("encoded-slash detail JSON");
            assert_eq!(body["id"], slash_session_id);
        }
    }
    for non_alias in [
        slash_session_id.clone(),
        encoded_slash_id.replace("%2F", "%252F"),
        format!("{encoded_slash_id}/"),
    ] {
        let response = client
            .get(format!("{base}/api/v1/sessions/{non_alias}"))
            .header("host", "agent-harbor.com")
            .header(
                reqwest::header::COOKIE,
                format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
            )
            .header("X-AH-Team", &second_team)
            .send()
            .await
            .expect("slash non-alias session request");
        assert_eq!(
            response.status(),
            StatusCode::NOT_FOUND,
            "non_alias={non_alias}"
        );
    }

    // These deliberately unusual identifiers are route-contract fixtures, not
    // dashboard inventory. Remove them before the browser validates exact task
    // and session cardinality for the Alpha/Beta switcher.
    remove_team_session_with_id_fixture(&admin, &slash_session_id, &slash_task_id).await;
    remove_team_session_with_id_fixture(&admin, &dot_session_id, &dot_task_id).await;

    let same_org_forbidden_detail = client
        .get(format!(
            "{base}/api/v1/sessions/{}",
            same_org_nonmember_data.session_id
        ))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .header("X-AH-Team", &web_team)
        .send()
        .await
        .expect("same-org nonmember detail request");
    assert_eq!(same_org_forbidden_detail.status(), StatusCode::NOT_FOUND);

    let same_org_forbidden_raw = client
        .get(format!(
            "{base}/api/v1/sessions/{}/conversation?format=html",
            same_org_nonmember_data.session_id
        ))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .header("X-AH-Team", &web_team)
        .send()
        .await
        .expect("same-org nonmember raw request");
    assert_eq!(same_org_forbidden_raw.status(), StatusCode::NOT_FOUND);

    let same_org_forbidden_sse = client
        .get(format!(
            "{base}/api/v1/sessions/{}/events?from=0&__ah_selected_team={}",
            same_org_nonmember_data.session_id, web_team
        ))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .send()
        .await
        .expect("same-org nonmember native SSE request");
    assert_eq!(same_org_forbidden_sse.status(), StatusCode::NOT_FOUND);

    let same_org_forbidden_ws =
        websocket_request(&same_org_nonmember_data.session_id, Some(web_team.as_str()))
            .send()
            .await
            .expect("same-org nonmember terminal request");
    assert_eq!(same_org_forbidden_ws.status(), StatusCode::NOT_FOUND);

    let select_same_org_nonmember = client
        .get(format!(
            "{base}/api/v1/sessions/{}",
            same_org_nonmember_data.session_id
        ))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .header("X-AH-Team", &same_org_nonmember_team)
        .send()
        .await
        .expect("select same-org nonmember team");
    assert_eq!(
        select_same_org_nonmember.status(),
        StatusCode::FORBIDDEN,
        "a same-org team still requires live team membership at selection"
    );

    // Native EventSource cannot attach X-AH-Team. Drive the reserved query hint
    // through the real socket, production front door, cookie resolver, live
    // membership functions, tenant middleware, session ownership gate, and SSE
    // handler. The ordinary `from` cursor remains intact and the seeded durable
    // cross-org event must actually arrive, not merely produce a 200 header.
    let native_event_marker = "gamma cross-org selected-team native event";
    let mut sse = client
        .get(format!(
            "{base}/api/v1/sessions/{}/events?from=0&__ah_selected_team={}",
            cross_data.session_id, cross_team
        ))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .send()
        .await
        .expect("selected cross-org native SSE request");
    assert_eq!(
        sse.status(),
        StatusCode::OK,
        "selected cross-org SSE status"
    );
    assert!(
        sse.headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("text/event-stream")),
        "selected cross-org SSE must reach the real event-stream handler"
    );
    let mut sse_body = String::new();
    for _ in 0..8 {
        match tokio::time::timeout(Duration::from_secs(2), sse.chunk()).await {
            Ok(Ok(Some(chunk))) => {
                sse_body.push_str(&String::from_utf8_lossy(&chunk));
                if sse_body.contains(native_event_marker) {
                    break;
                }
            }
            Ok(Ok(None)) => break,
            Ok(Err(error)) => panic!("read selected cross-org SSE body: {error}"),
            Err(_) => continue,
        }
    }
    assert!(
        sse_body.contains("event: session") && sse_body.contains(native_event_marker),
        "selected cross-org SSE must deliver the seeded durable event; body={sse_body:?}"
    );

    // A raw session resource uses the normal selected-team header. Its HTML is
    // rendered from the same durable event, proving non-JSON/direct client
    // operations remain bound to the chosen cross-org session.
    let raw_conversation = client
        .get(format!(
            "{base}/api/v1/sessions/{}/conversation?format=html",
            cross_data.session_id
        ))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::COOKIE,
            format!("{}={raw_session}", ah_auth::SESSION_COOKIE_NAME),
        )
        .header("X-AH-Team", &cross_team)
        .send()
        .await
        .expect("selected cross-org raw conversation request");
    assert_eq!(
        raw_conversation.status(),
        StatusCode::OK,
        "selected cross-org raw session resource status"
    );
    assert!(
        raw_conversation
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("text/html")),
        "selected raw conversation must preserve its document content type"
    );
    let raw_conversation = raw_conversation.text().await.expect("raw conversation body");
    assert!(
        raw_conversation.contains(native_event_marker),
        "selected raw conversation must contain the cross-org durable event"
    );

    // Reach the actual WebSocket upgrade extractor. Without the reserved hint,
    // the cross-org session is invisible from the cookie's default team (404).
    // With it, authorization succeeds and the handler completes the real
    // WebSocket handshake (101). This proves more than URL construction or a
    // middleware-only probe: selected-team tenant resolution happens before
    // the real upgrade.
    let default_team_terminal = websocket_request(&cross_data.session_id, None)
        .send()
        .await
        .expect("default-team cross-org terminal control");
    assert_eq!(
        default_team_terminal.status(),
        StatusCode::NOT_FOUND,
        "without the native selected-team hint the cross-org session must stay invisible"
    );
    let selected_team_terminal = websocket_request(&cross_data.session_id, Some(&cross_team))
        .send()
        .await
        .expect("selected cross-org terminal upgrade request");
    assert_eq!(
        selected_team_terminal.status(),
        StatusCode::SWITCHING_PROTOCOLS,
        "selected cross-org terminal must pass tenant authorization and complete the WebSocket upgrade"
    );

    // Every selected-team rejection is a 403, never a fallback to TEAM_DEFAULT.
    for (label, rejected_team) in [
        ("malformed", "11111111111141118111111111111111"),
        ("unknown", TEAM_UNKNOWN),
        ("nonmember", other_team.as_str()),
        ("same-org nonmember", same_org_nonmember_team.as_str()),
        ("inactive", inactive_team.as_str()),
    ] {
        let (status, body) = hosted_browser_json(
            &client,
            &base,
            &raw_session,
            "/api/v1/tasks",
            Some(rejected_team),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{label} team hint");
        assert_eq!(body["error"], "forbidden", "{label} team error body");

        let (summary_status, summary_body) = hosted_browser_json(
            &client,
            &base,
            &raw_session,
            "/api/v1/executors/summary",
            Some(rejected_team),
        )
        .await;
        assert_eq!(
            summary_status,
            StatusCode::FORBIDDEN,
            "{label} executor-summary team hint"
        );
        assert_eq!(summary_body["error"], "forbidden");
    }

    if browser_e2e {
        let repo_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()
            .expect("resolve repository root");
        let output = tokio::process::Command::new("node")
            .arg("scripts/production-hosted-webui-browser-e2e.mjs")
            .current_dir(&repo_root)
            .env("BASE_URL", format!("http://localhost:{}", addr.port()))
            .env("SESSION_COOKIE_NAME", ah_auth::SESSION_COOKIE_NAME)
            .env("SESSION_COOKIE_VALUE", &raw_session)
            .env("EXPECTED_USER_ID", &web_user)
            .env("EXPECTED_EMAIL", &web_email)
            .env("EXPECTED_ORG_ID", &web_org)
            .env("DEFAULT_TEAM_ID", &web_team)
            .env("DEFAULT_TEAM_LABEL", "Hosted Boot Org / Alpha")
            .env("DEFAULT_TASK_ID", &default_data.task_id)
            .env("DEFAULT_SESSION_ID", &default_data.session_id)
            .env("DEFAULT_EXECUTOR_ID", &default_data.executor_ids[0])
            .env(
                "DEFAULT_EXECUTOR_COUNT",
                default_data.executor_ids.len().to_string(),
            )
            .env("SECOND_TEAM_ID", &second_team)
            .env("SECOND_TEAM_LABEL", "Hosted Boot Org / Beta")
            .env("SECOND_TASK_ID", &second_data.task_id)
            .env("SECOND_SESSION_ID", &second_data.session_id)
            .env("SECOND_EXECUTOR_ID", &second_data.executor_ids[0])
            .env(
                "SECOND_EXECUTOR_COUNT",
                second_data.executor_ids.len().to_string(),
            )
            .env("CROSS_ORG_ID", &cross_org)
            .env("CROSS_TEAM_ID", &cross_team)
            .env("CROSS_TASK_ID", &cross_data.task_id)
            .env("CROSS_SESSION_ID", &cross_data.session_id)
            .env("CROSS_EXECUTOR_ID", &cross_data.executor_ids[0])
            .env(
                "CROSS_EXECUTOR_COUNT",
                cross_data.executor_ids.len().to_string(),
            )
            .env(
                "CROSS_NATIVE_EVENT_MARKER",
                "gamma cross-org selected-team native event",
            )
            .env("FORBIDDEN_ORG_ID", &other_org)
            .env("FORBIDDEN_TEAM_ID", &other_team)
            .env("FORBIDDEN_EXECUTOR_ID", &other_data.executor_ids[0])
            .env("SAME_ORG_FORBIDDEN_TEAM_ID", &same_org_nonmember_team)
            .env(
                "SAME_ORG_FORBIDDEN_SESSION_ID",
                &same_org_nonmember_data.session_id,
            )
            .env("INACTIVE_TEAM_ID", &inactive_team)
            .env("UNKNOWN_TEAM_ID", TEAM_UNKNOWN)
            .output()
            .await
            .expect("launch production hosted WebUI browser assertion");
        assert!(
            output.status.success(),
            "production hosted WebUI browser assertion failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        eprintln!("{}", String::from_utf8_lossy(&output.stdout).trim_end());
    }

    // The bare `/vm-sessions/launch` agent-execution route is reachable: the
    // front-door passes it through to the handler (it is not bounced as an
    // unrecognized host or redirected to marketing). An unauthenticated POST with
    // an empty body reaches the handler, which rejects it (4xx) — NOT a front-door
    // 308/3xx redirect and NOT a 404 (which would mean the route vanished).
    let vm = client
        .post(format!("{base}/api/v1/vm-sessions/launch"))
        .header("content-type", "application/json")
        .body("{}")
        .send()
        .await
        .expect("vm-sessions/launch request");
    assert!(
        !vm.status().is_redirection(),
        "the agent-execution /vm-sessions/launch route must not be redirected by the front-door",
    );
    assert_ne!(
        vm.status(),
        StatusCode::NOT_FOUND,
        "the agent-execution /vm-sessions/launch route must still be mounted (reachable)",
    );

    shutdown_tx.send(()).expect("signal production server shutdown");
    handle
        .await
        .expect("hosted server task joins")
        .expect("production structured shutdown succeeds");

    // Deterministically exercise the bounded PostgreSQL observation path. The
    // extra request-role backend is independent of the server and is released
    // shortly after shutdown; any product-owned backend that is genuinely
    // retained still causes the exact-zero assertion to hit its hard deadline.
    let delayed_pool = AnyPoolOptions::new()
        .max_connections(1)
        .connect(&serving_url)
        .await
        .expect("open delayed request-role backend");
    let mut delayed_connection =
        delayed_pool.acquire().await.expect("acquire delayed request-role backend");
    sqlx::query("SELECT 1")
        .execute(&mut *delayed_connection)
        .await
        .expect("make delayed request-role backend observable");
    let observed = restricted_backend_count(&admin, &names, "delayed observer fixture").await;
    assert!(
        observed >= 1,
        "the delayed restricted backend must be visible before polling; log={}",
        log.path.display()
    );
    let release = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        drop(delayed_connection);
        delayed_pool.close().await;
    });
    let wait_started = tokio::time::Instant::now();
    assert_no_restricted_backends(&admin, &names, "normal production shutdown", &mut log).await;
    assert!(
        wait_started.elapsed() >= Duration::from_millis(50),
        "the shutdown observer must wait for a delayed PostgreSQL backend; log={}",
        log.path.display()
    );
    release.await.expect("join delayed backend release");
    teardown(&admin, &names).await;
    admin.close().await;
    fixture.release().await;
}

// ============================================================================
// OT7 team-management workspace list and move over the converged catalog.
// ============================================================================

/// Seed one workspace through the migration identity and return its id in the
/// wire form (text).
async fn seed_workspace(pool: &AnyPool, org_id: &str, name: &str) -> String {
    sqlx::query_scalar(
        "INSERT INTO workspaces (name, org_id) VALUES ($1, $2::uuid) \
         RETURNING CAST(id AS TEXT)",
    )
    .bind(name)
    .bind(org_id)
    .fetch_one(pool)
    .await
    .unwrap_or_else(|error| panic!("seed workspace {name}: {error}"))
}

/// One request through the served app, rendered as `status body`.
async fn served_call(
    app: &Router,
    method: &str,
    uri: String,
    bearer: &str,
    body: Option<String>,
) -> String {
    let mut request = Request::builder().method(method).uri(uri).header("Authorization", bearer);
    if body.is_some() {
        request = request.header("content-type", "application/json");
    }
    let response = app
        .clone()
        .oneshot(request.body(body.map_or_else(Body::empty, Body::from)).unwrap())
        .await
        .unwrap();
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
    format!("{status} {}", String::from_utf8_lossy(&bytes))
}

/// The commercial team-management workspace list and move
/// (`GET /api/v1/orgs/{org}/workspaces`,
/// `PATCH /api/v1/orgs/{org}/workspaces/{id}/team`) through the served
/// `platform_router` of the production hosted boot, over the production
/// catalog (product and platform both in `public`, `workspaces` converged by
/// ah-migrate to forced tenant RLS) and the genuine non-owner request serving
/// pool.
///
/// Before the platform port both handlers ran on the serving pool without a
/// signed org context: on this catalog the list answered `[]` and every move
/// answered 404 (a move to a team already failed in the destination-team
/// check, because `teams` is forced-RLS through the platform registry). Now an
/// org admin lists and moves its own workspaces; another org's workspace and
/// another org's team are 404; a non-member is refused; and the request pool
/// with no org context, or signed for another org, sees and changes nothing.
#[tokio::test(flavor = "multi_thread")]
async fn rest_server_team_management_moves_and_lists_workspaces_in_the_signed_org_context() {
    let mut log = TestLog::new("team-management-workspaces-signed-org-context");
    let admin_url = postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("hostedworkspaces_{}", uniq());
    let url = create_test_database(&admin_url, &dbname).await;
    let admin = admin_pool(&url).await;
    let names = shared_public_names();
    // Guard the cluster-global footprint from here on: an abort after this
    // point must still release it (see `HostedFixture`).
    let mut fixture = HostedFixture::with_database(&test_log_dir(), &admin_url, &dbname, &names);

    let (app, cell) = boot_unified_app(&url, &names).await;
    let serving_user: String = sqlx::query_scalar("SELECT current_user::text")
        .fetch_one(&cell.state.pool)
        .await
        .expect("inspect the serving identity");
    assert_eq!(
        serving_user, names.request,
        "the served platform_router must run over the request-role serving pool"
    );

    let seed = schema_pool(&url, &names).await;
    let suffix = uniq();
    let user_a = create_user(&seed, &format!("ws-a-{suffix}@hb.test")).await;
    let user_b = create_user(&seed, &format!("ws-b-{suffix}@hb.test")).await;
    let org_a = create_org(&seed, &format!("hb-ws-a-{suffix}"), &user_a).await;
    let org_b = create_org(&seed, &format!("hb-ws-b-{suffix}"), &user_b).await;
    let team_a = uuid::Uuid::new_v4().to_string();
    let team_b = uuid::Uuid::new_v4().to_string();
    create_team(
        &seed,
        &org_a,
        &user_a,
        &team_a,
        "Workspace Alpha",
        &format!("ws-alpha-{suffix}"),
        "active",
    )
    .await;
    create_team(
        &seed,
        &org_b,
        &user_b,
        &team_b,
        "Workspace Beta",
        &format!("ws-beta-{suffix}"),
        "active",
    )
    .await;
    let ws_a1 = seed_workspace(&seed, &org_a, &format!("ws-a-one-{suffix}")).await;
    let ws_a2 = seed_workspace(&seed, &org_a, &format!("ws-a-two-{suffix}")).await;
    let ws_b = seed_workspace(&seed, &org_b, &format!("ws-b-{suffix}")).await;
    let bearer_a = bearer_for(&user_a, "ws-a@hb.test");
    let bearer_b = bearer_for(&user_b, "ws-b@hb.test");

    let list = |org: &str| format!("/api/v1/orgs/{org}/workspaces");
    let move_uri =
        |org: &str, workspace: &str| format!("/api/v1/orgs/{org}/workspaces/{workspace}/team");
    let to_team = |team: &str| Some(format!(r#"{{"teamId":"{team}"}}"#));
    let to_org_level = || Some(r#"{"teamId":null}"#.to_string());
    let mut observed = vec![
        format!(
            "a lists a: {}",
            served_call(&app, "GET", list(&org_a), &bearer_a, None).await
        ),
        format!(
            "a moves a-one to team-a: {}",
            served_call(
                &app,
                "PATCH",
                move_uri(&org_a, &ws_a1),
                &bearer_a,
                to_team(&team_a)
            )
            .await
        ),
        format!(
            "a lists a after move: {}",
            served_call(&app, "GET", list(&org_a), &bearer_a, None).await
        ),
        format!(
            "a moves a-two to b's team: {}",
            served_call(
                &app,
                "PATCH",
                move_uri(&org_a, &ws_a2),
                &bearer_a,
                to_team(&team_b)
            )
            .await
        ),
        format!(
            "a moves b's workspace: {}",
            served_call(
                &app,
                "PATCH",
                move_uri(&org_a, &ws_b),
                &bearer_a,
                to_org_level()
            )
            .await
        ),
        format!(
            "a moves b's workspace via b: {}",
            served_call(
                &app,
                "PATCH",
                move_uri(&org_b, &ws_b),
                &bearer_a,
                to_org_level()
            )
            .await
        ),
        format!(
            "a lists b: {}",
            served_call(&app, "GET", list(&org_b), &bearer_a, None).await
        ),
        format!(
            "b lists b: {}",
            served_call(&app, "GET", list(&org_b), &bearer_b, None).await
        ),
    ];

    // The serving pool itself: no org context sees no row; org B's signed
    // context can neither see nor move org A's workspace.
    let unsigned: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM workspaces")
        .fetch_one(&cell.state.pool)
        .await
        .expect("unsigned workspace count");
    let mut signed_b = ah_platform_api::security::begin_org_tx(
        &cell.state.pool,
        &cell.state.org_context_signer,
        &org_b,
    )
    .await
    .expect("begin org B's signed transaction");
    let b_sees: Vec<String> = sqlx::query_scalar("SELECT CAST(id AS TEXT) FROM workspaces")
        .fetch_all(&mut *signed_b)
        .await
        .expect("org B's signed read");
    let b_moves_a = sqlx::query("UPDATE workspaces SET team_id = $1 WHERE CAST(id AS TEXT) = $2")
        .bind(&team_b)
        .bind(&ws_a2)
        .execute(&mut *signed_b)
        .await
        .map(|done| done.rows_affected());
    signed_b.rollback().await.expect("rollback org B's probe");
    observed.push(format!(
        "unsigned count={unsigned} b sees={} b moves a-two={b_moves_a:?}",
        b_sees == vec![ws_b.clone()]
    ));
    let stored: Vec<String> = sqlx::query_scalar(
        "SELECT CAST(id AS TEXT) || ':' || COALESCE(team_id, 'org-level') \
         FROM workspaces ORDER BY id",
    )
    .fetch_all(&seed)
    .await
    .expect("inspect stored workspaces");
    let audited: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM admin_audit_log \
         WHERE action = 'workspace_moved' AND target = $1 AND operator_id = $2",
    )
    .bind(&org_a)
    .bind(&user_a)
    .fetch_one(&seed)
    .await
    .expect("count audited moves");
    observed.push(format!("stored={stored:?} moves audited={audited}"));
    log.record(format!("observed={observed:#?}"));

    drop(seed);
    cell.shutdown().await.expect("hosted cell structured shutdown");
    teardown(&admin, &names).await;
    admin.close().await;
    fixture.release().await;

    let a_listing = |team: &str| {
        format!(
            r#"200 [{{"id":"{ws_a1}","name":"ws-a-one-{suffix}","teamId":{team}}},{{"id":"{ws_a2}","name":"ws-a-two-{suffix}","teamId":null}}]"#
        )
    };
    let not_found = |what: &str| {
        format!(r#"404 {{"error":"not_found","message":"{what} not found in this organization"}}"#)
    };
    assert_eq!(
        observed,
        vec![
            format!("a lists a: {}", a_listing("null")),
            "a moves a-one to team-a: 204 ".to_string(),
            format!(
                "a lists a after move: {}",
                a_listing(&format!("\"{team_a}\""))
            ),
            format!("a moves a-two to b's team: {}", not_found("team")),
            format!("a moves b's workspace: {}", not_found("workspace")),
            "a moves b's workspace via b: 403 {\"error\":\"forbidden\",\"message\":\"Not a \
             member of this organization\"}"
                .to_string(),
            "a lists b: 403 {\"error\":\"forbidden\",\"message\":\"Not a member of this \
             organization\"}"
                .to_string(),
            format!(r#"b lists b: 200 [{{"id":"{ws_b}","name":"ws-b-{suffix}","teamId":null}}]"#),
            "unsigned count=0 b sees=true b moves a-two=Ok(0)".to_string(),
            format!(
                "stored=[\"{ws_a1}:{team_a}\", \"{ws_a2}:org-level\", \"{ws_b}:org-level\"] \
                 moves audited=1"
            ),
        ],
        "the served team-management workspace list and move must work for their own org and \
         isolate every other org at the database"
    );
}

// ============================================================================
// OT7 team management: teams, members and executor enrollment in the signed
// org context over the converged catalog.
// ============================================================================

/// Add `user_id` to `org_id` with `role` through the migration identity.
async fn add_org_member(pool: &AnyPool, org_id: &str, user_id: &str, role: &str) {
    sqlx::query(
        "INSERT INTO org_members (id, org_id, user_id, role) VALUES ($1, $2::uuid, $3, $4)",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(org_id)
    .bind(user_id)
    .bind(role)
    .execute(pool)
    .await
    .unwrap_or_else(|error| panic!("seed org member {user_id}: {error}"));
}

/// Replace every generated id in `text` with a stable label so an observed
/// transcript can be compared against a literal expectation.
fn relabel(text: String, labels: &[(&str, &str)]) -> String {
    labels.iter().fold(text, |text, (id, label)| text.replace(id, label))
}

/// Every commercial team-management endpoint other than the workspace pair
/// (team CRUD, team membership, and team executor enrollment) through the
/// served `platform_router` of the production hosted boot, over the production
/// catalog (`teams`, `team_members`, `executor_team_authorizations`,
/// `managed_executors` and `org_members` forced-RLS through the platform tenant
/// registry) and the genuine non-owner request serving pool.
///
/// Before the platform port these handlers ran on the serving pool without a
/// signed org context: the team list answered `[]`, team creation failed the
/// row-security WITH CHECK, and every team-scoped endpoint answered 404 at the
/// team guard. Now an org admin drives the whole lifecycle for its own org, and
/// org B's admin, addressing org A's team, members and executor enrollment
/// through org B's routes, reads and changes nothing (404 throughout, no audit
/// row); the request pool with no org context sees none of the rows, and org
/// B's signed context can neither see nor change org A's.
#[tokio::test(flavor = "multi_thread")]
async fn rest_server_team_management_manages_teams_members_and_executors_in_the_signed_org_context()
{
    let mut log = TestLog::new("team-management-teams-members-executors-signed-org-context");
    let admin_url = postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("hostedteams_{}", uniq());
    let url = create_test_database(&admin_url, &dbname).await;
    let admin = admin_pool(&url).await;
    let names = shared_public_names();
    // Guard the cluster-global footprint from here on: an abort after this
    // point must still release it (see `HostedFixture`).
    let mut fixture = HostedFixture::with_database(&test_log_dir(), &admin_url, &dbname, &names);

    let (app, cell) = boot_unified_app(&url, &names).await;
    let serving_user: String = sqlx::query_scalar("SELECT current_user::text")
        .fetch_one(&cell.state.pool)
        .await
        .expect("inspect the serving identity");
    assert_eq!(
        serving_user, names.request,
        "the served platform_router must run over the request-role serving pool"
    );

    let seed = schema_pool(&url, &names).await;
    let suffix = uniq();
    let admin_a = create_user(&seed, &format!("tm-a-{suffix}@hb.test")).await;
    let mate_a = create_user(&seed, &format!("tm-mate-{suffix}@hb.test")).await;
    let admin_b = create_user(&seed, &format!("tm-b-{suffix}@hb.test")).await;
    let org_a = create_org(&seed, &format!("hb-tm-a-{suffix}"), &admin_a).await;
    let org_b = create_org(&seed, &format!("hb-tm-b-{suffix}"), &admin_b).await;
    add_org_member(&seed, &org_a, &mate_a, "operator").await;
    let team_b = uuid::Uuid::new_v4().to_string();
    create_team(
        &seed,
        &org_b,
        &admin_b,
        &team_b,
        "Beta",
        &format!("tm-beta-{suffix}"),
        "active",
    )
    .await;
    let exec_a = add_executor(&seed, &org_a).await;
    let exec_b = add_executor(&seed, &org_b).await;
    let bearer_a = bearer_for(&admin_a, "tm-a@hb.test");
    let bearer_b = bearer_for(&admin_b, "tm-b@hb.test");

    let teams = |org: &str| format!("/api/v1/orgs/{org}/teams");
    let team = |org: &str, team: &str| format!("/api/v1/orgs/{org}/teams/{team}");
    let members = |org: &str, team: &str| format!("/api/v1/orgs/{org}/teams/{team}/members");
    let member = |org: &str, team: &str, user: &str| {
        format!("/api/v1/orgs/{org}/teams/{team}/members/{user}")
    };
    let executors = |org: &str, team: &str| format!("/api/v1/orgs/{org}/teams/{team}/executors");
    let executor = |org: &str, team: &str, executor: &str| {
        format!("/api/v1/orgs/{org}/teams/{team}/executors/{executor}")
    };
    let json = |body: &str| Some(body.to_string());

    // Org A's admin creates the team; its id is generated by the server.
    let created = served_call(
        &app,
        "POST",
        teams(&org_a),
        &bearer_a,
        json(r#"{"name":"Alpha Team"}"#),
    )
    .await;
    let team_a = created
        .split_once(' ')
        .and_then(|(_, body)| serde_json::from_str::<serde_json::Value>(body).ok())
        .and_then(|body| body["id"].as_str().map(str::to_string))
        // A URL-safe stand-in keeps the transcript going when creation fails.
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let mut observed = vec![format!("a creates alpha: {created}")];
    for (label, method, uri, bearer, body) in [
        (
            "a creates a duplicate slug",
            "POST",
            teams(&org_a),
            &bearer_a,
            json(r#"{"name":"Alpha  Team!"}"#),
        ),
        ("a lists a", "GET", teams(&org_a), &bearer_a, None),
        (
            "a renames alpha",
            "PATCH",
            team(&org_a, &team_a),
            &bearer_a,
            json(r#"{"name":"Alpha Renamed"}"#),
        ),
        (
            "a adds mate",
            "POST",
            members(&org_a, &team_a),
            &bearer_a,
            json(&format!(r#"{{"userId":"{mate_a}","role":"viewer"}}"#)),
        ),
        (
            "a adds b's admin",
            "POST",
            members(&org_a, &team_a),
            &bearer_a,
            json(&format!(r#"{{"userId":"{admin_b}"}}"#)),
        ),
        (
            "a promotes mate",
            "PATCH",
            member(&org_a, &team_a, &mate_a),
            &bearer_a,
            json(r#"{"role":"team_admin"}"#),
        ),
        (
            "a lists members",
            "GET",
            members(&org_a, &team_a),
            &bearer_a,
            None,
        ),
        ("a lists a again", "GET", teams(&org_a), &bearer_a, None),
        (
            "a lists executors",
            "GET",
            executors(&org_a, &team_a),
            &bearer_a,
            None,
        ),
        (
            "a enrolls exec-a",
            "POST",
            executor(&org_a, &team_a, &exec_a),
            &bearer_a,
            None,
        ),
        (
            "a enrolls exec-a again",
            "POST",
            executor(&org_a, &team_a, &exec_a),
            &bearer_a,
            None,
        ),
        (
            "a lists executors after enroll",
            "GET",
            executors(&org_a, &team_a),
            &bearer_a,
            None,
        ),
        // Org B's admin addresses org A's team through org B's routes.
        ("b lists b", "GET", teams(&org_b), &bearer_b, None),
        (
            "b renames alpha",
            "PATCH",
            team(&org_b, &team_a),
            &bearer_b,
            json(r#"{"name":"Pwned"}"#),
        ),
        (
            "b lists alpha members",
            "GET",
            members(&org_b, &team_a),
            &bearer_b,
            None,
        ),
        (
            "b adds itself to alpha",
            "POST",
            members(&org_b, &team_a),
            &bearer_b,
            json(&format!(r#"{{"userId":"{admin_b}"}}"#)),
        ),
        (
            "b demotes mate",
            "PATCH",
            member(&org_b, &team_a, &mate_a),
            &bearer_b,
            json(r#"{"role":"viewer"}"#),
        ),
        (
            "b removes mate",
            "DELETE",
            member(&org_b, &team_a, &mate_a),
            &bearer_b,
            None,
        ),
        (
            "b lists alpha executors",
            "GET",
            executors(&org_b, &team_a),
            &bearer_b,
            None,
        ),
        (
            "b enrolls exec-b for alpha",
            "POST",
            executor(&org_b, &team_a, &exec_b),
            &bearer_b,
            None,
        ),
        (
            "b revokes exec-a from alpha",
            "DELETE",
            executor(&org_b, &team_a, &exec_a),
            &bearer_b,
            None,
        ),
        (
            "b deletes alpha",
            "DELETE",
            team(&org_b, &team_a),
            &bearer_b,
            None,
        ),
        ("b lists a", "GET", teams(&org_a), &bearer_b, None),
        (
            "b lists beta members",
            "GET",
            members(&org_b, &team_b),
            &bearer_b,
            None,
        ),
    ] {
        observed.push(format!(
            "{label}: {}",
            served_call(&app, method, uri, bearer, body).await
        ));
    }

    // The serving pool itself, while org A's team, membership and enrollment
    // are live: no org context sees no row, and org B's signed context sees
    // only org B's rows and can change none of org A's.
    let mut unsigned = Vec::new();
    for relation in ["teams", "team_members", "executor_team_authorizations"] {
        let count: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {relation}"))
            .fetch_one(&cell.state.pool)
            .await
            .unwrap_or_else(|error| panic!("unsigned {relation} count: {error}"));
        unsigned.push(format!("{relation}={count}"));
    }
    let mut signed_b = ah_platform_api::security::begin_org_tx(
        &cell.state.pool,
        &cell.state.org_context_signer,
        &org_b,
    )
    .await
    .expect("begin org B's signed transaction");
    let b_sees_teams: Vec<String> = sqlx::query_scalar("SELECT CAST(id AS TEXT) FROM teams")
        .fetch_all(&mut *signed_b)
        .await
        .expect("org B's signed team read");
    let b_sees_members: Vec<String> = sqlx::query_scalar("SELECT user_id FROM team_members")
        .fetch_all(&mut *signed_b)
        .await
        .expect("org B's signed member read");
    let b_sees_enrollments: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM executor_team_authorizations")
            .fetch_one(&mut *signed_b)
            .await
            .expect("org B's signed enrollment read");
    let mut b_changes = Vec::new();
    for (what, sql) in [
        (
            "renames alpha",
            "UPDATE teams SET name = 'Pwned' WHERE id = $1",
        ),
        (
            "removes alpha members",
            "DELETE FROM team_members WHERE team_id = $1",
        ),
        (
            "revokes alpha enrollments",
            "DELETE FROM executor_team_authorizations WHERE team_id = $1",
        ),
    ] {
        let changed = sqlx::query(sql)
            .bind(&team_a)
            .execute(&mut *signed_b)
            .await
            .map(|done| done.rows_affected());
        b_changes.push(format!("{what}={changed:?}"));
    }
    signed_b.rollback().await.expect("rollback org B's probe");
    observed.push(format!(
        "unsigned {} | b sees teams={} members={} enrollments={b_sees_enrollments} | b {}",
        unsigned.join(" "),
        b_sees_teams == vec![team_b.clone()],
        b_sees_members == vec![admin_b.clone()],
        b_changes.join(" ")
    ));

    // Org A winds the team down again; each repeat reports the real outcome.
    for (label, method, uri, body) in [
        (
            "a revokes exec-a",
            "DELETE",
            executor(&org_a, &team_a, &exec_a),
            None,
        ),
        (
            "a revokes exec-a again",
            "DELETE",
            executor(&org_a, &team_a, &exec_a),
            None,
        ),
        (
            "a removes mate",
            "DELETE",
            member(&org_a, &team_a, &mate_a),
            None,
        ),
        (
            "a removes mate again",
            "DELETE",
            member(&org_a, &team_a, &mate_a),
            None,
        ),
        (
            "a promotes removed mate",
            "PATCH",
            member(&org_a, &team_a, &mate_a),
            json(r#"{"role":"member"}"#),
        ),
        (
            "a lists members at the end",
            "GET",
            members(&org_a, &team_a),
            None,
        ),
    ] {
        observed.push(format!(
            "{label}: {}",
            served_call(&app, method, uri, &bearer_a, body).await
        ));
    }

    let stored_teams: Vec<String> = sqlx::query_scalar(
        "SELECT CAST(org_id AS TEXT) || ':' || id || ':' || name || ':' || status \
         FROM teams ORDER BY org_id = $1::uuid DESC",
    )
    .bind(&org_a)
    .fetch_all(&seed)
    .await
    .expect("inspect stored teams");
    let stored_members: Vec<String> = sqlx::query_scalar(
        "SELECT team_id || ':' || user_id || ':' || role || ':' || status \
         FROM team_members ORDER BY team_id = $1 DESC",
    )
    .bind(&team_a)
    .fetch_all(&seed)
    .await
    .expect("inspect stored team members");
    let stored_enrollments: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM executor_team_authorizations")
            .fetch_one(&seed)
            .await
            .expect("count stored enrollments");
    let audited: Vec<String> = sqlx::query_scalar(
        "SELECT target || ':' || operator_id || ':' || action FROM admin_audit_log ORDER BY id",
    )
    .fetch_all(&seed)
    .await
    .expect("inspect the audit trail");
    observed.push(format!(
        "stored teams={stored_teams:?} members={stored_members:?} \
         enrollments={stored_enrollments} audited={audited:?}"
    ));
    let observed: Vec<String> = observed
        .into_iter()
        .map(|line| {
            relabel(
                line,
                &[
                    (&team_a, "<team-a>"),
                    (&team_b, "<team-b>"),
                    (&org_a, "<org-a>"),
                    (&org_b, "<org-b>"),
                    (&admin_a, "<admin-a>"),
                    (&admin_b, "<admin-b>"),
                    (&mate_a, "<mate-a>"),
                    (&exec_a, "<exec-a>"),
                    (&exec_b, "<exec-b>"),
                    (&suffix, "<sfx>"),
                ],
            )
        })
        .collect();
    log.record(format!("observed={observed:#?}"));

    drop(seed);
    cell.shutdown().await.expect("hosted cell structured shutdown");
    teardown(&admin, &names).await;
    admin.close().await;
    fixture.release().await;

    let team_json = |name: &str, count: u32| {
        format!(
            r#"{{"id":"<team-a>","name":"{name}","slug":"alpha-team","status":"active","memberCount":{count}}}"#
        )
    };
    let mate_json = |role: &str| {
        format!(
            r#"{{"userId":"<mate-a>","email":"tm-mate-<sfx>@hb.test","name":"Hosted Boot User","role":"{role}"}}"#
        )
    };
    let exec_json = |scope: &str| {
        format!(
            r#"[{{"id":"<exec-a>","name":null,"machineClass":"standard","region":"us-east","status":"running","scope":"{scope}"}}]"#
        )
    };
    let not_found = |message: &str| format!(r#"404 {{"error":"not_found","message":"{message}"}}"#);
    let no_team = not_found("team not found in this organization");
    let no_enrollment = not_found("no such executor enrollment for this team");
    let no_member = not_found("user is not a member of this team");
    assert_eq!(
        observed,
        vec![
            format!("a creates alpha: 201 {}", team_json("Alpha Team", 0)),
            "a creates a duplicate slug: 409 {\"error\":\"conflict\",\"message\":\"a team with \
             slug 'alpha-team' already exists in this organization\"}"
                .to_string(),
            format!("a lists a: 200 [{}]", team_json("Alpha Team", 0)),
            format!("a renames alpha: 200 {}", team_json("Alpha Renamed", 0)),
            format!("a adds mate: 200 {}", mate_json("viewer")),
            "a adds b's admin: 400 {\"error\":\"bad_request\",\"message\":\"user is not a \
             member of this organization\"}"
                .to_string(),
            format!("a promotes mate: 200 {}", mate_json("team_admin")),
            format!("a lists members: 200 [{}]", mate_json("team_admin")),
            format!("a lists a again: 200 [{}]", team_json("Alpha Renamed", 1)),
            format!("a lists executors: 200 {}", exec_json("org")),
            "a enrolls exec-a: 204 ".to_string(),
            "a enrolls exec-a again: 204 ".to_string(),
            format!("a lists executors after enroll: 200 {}", exec_json("team")),
            "b lists b: 200 [{\"id\":\"<team-b>\",\"name\":\"Beta\",\"slug\":\"tm-beta-<sfx>\",\
             \"status\":\"active\",\"memberCount\":1}]"
                .to_string(),
            format!("b renames alpha: {no_team}"),
            format!("b lists alpha members: {no_team}"),
            format!("b adds itself to alpha: {no_team}"),
            format!("b demotes mate: {no_team}"),
            format!("b removes mate: {no_team}"),
            format!("b lists alpha executors: {no_team}"),
            format!("b enrolls exec-b for alpha: {no_team}"),
            format!("b revokes exec-a from alpha: {no_enrollment}"),
            format!("b deletes alpha: {no_team}"),
            "b lists a: 403 {\"error\":\"forbidden\",\"message\":\"Not a member of this \
             organization\"}"
                .to_string(),
            "b lists beta members: 200 [{\"userId\":\"<admin-b>\",\"email\":\
             \"tm-b-<sfx>@hb.test\",\"name\":\"Hosted Boot User\",\"role\":\"member\"}]"
                .to_string(),
            "unsigned teams=0 team_members=0 executor_team_authorizations=0 | b sees teams=true \
             members=true enrollments=0 | b renames alpha=Ok(0) removes alpha members=Ok(0) \
             revokes alpha enrollments=Ok(0)"
                .to_string(),
            "a revokes exec-a: 204 ".to_string(),
            format!("a revokes exec-a again: {no_enrollment}"),
            "a removes mate: 204 ".to_string(),
            format!("a removes mate again: {no_member}"),
            format!("a promotes removed mate: {no_member}"),
            "a lists members at the end: 200 []".to_string(),
            "stored teams=[\"<org-a>:<team-a>:Alpha Renamed:active\", \
             \"<org-b>:<team-b>:Beta:active\"] \
             members=[\"<team-a>:<mate-a>:team_admin:removed\", \
             \"<team-b>:<admin-b>:member:active\"] enrollments=0 \
             audited=[\"<org-a>:<admin-a>:team_created\", \
             \"<org-a>:<admin-a>:team_renamed\", \"<org-a>:<admin-a>:team_member_added\", \
             \"<org-a>:<admin-a>:team_member_role_changed\", \
             \"<org-a>:<admin-a>:executor_enrolled_for_team\", \
             \"<org-a>:<admin-a>:executor_enrolled_for_team\", \
             \"<org-a>:<admin-a>:executor_enrollment_revoked\", \
             \"<org-a>:<admin-a>:team_member_removed\"]"
                .to_string(),
        ],
        "the served team-management endpoints must work for their own org and isolate every \
         other org at the database"
    );
}

/// The stored status of `team_id` and the number of audited team deletes, read
/// through the migration identity.
async fn team_delete_state(seed: &AnyPool, team_id: &str) -> String {
    let status: String = sqlx::query_scalar("SELECT status FROM teams WHERE id = $1")
        .bind(team_id)
        .fetch_one(seed)
        .await
        .expect("inspect the stored team");
    let audited: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM admin_audit_log WHERE action = 'team_deleted'")
            .fetch_one(seed)
            .await
            .expect("count audited deletes");
    format!("status={status} audited={audited}")
}

/// `DELETE /api/v1/orgs/{org}/teams/{team}` through the served
/// `platform_router` over the production catalog: org A's admin really
/// soft-deletes org A's team (the row is `deleted`, the team leaves the list,
/// a repeat and a rename are 404), while org B's admin, addressing the same
/// team through org B's route, gets a 404 — not a 204 — and neither the row nor
/// the audit trail changes.
///
/// This pins the failure mode a half-port would introduce: with only the team
/// guard in the signed context and the soft-delete UPDATE left on the bare
/// serving pool, the UPDATE matches no row under forced RLS, and a handler
/// that ignores the row count answers 204 and audits a delete that never
/// happened.
#[tokio::test(flavor = "multi_thread")]
async fn rest_server_team_management_delete_team_really_deletes_in_the_signed_org_context() {
    let mut log = TestLog::new("team-management-delete-team-signed-org-context");
    let admin_url = postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("hostedteamdelete_{}", uniq());
    let url = create_test_database(&admin_url, &dbname).await;
    let admin = admin_pool(&url).await;
    let names = shared_public_names();
    // Guard the cluster-global footprint from here on: an abort after this
    // point must still release it (see `HostedFixture`).
    let mut fixture = HostedFixture::with_database(&test_log_dir(), &admin_url, &dbname, &names);

    let (app, cell) = boot_unified_app(&url, &names).await;
    let seed = schema_pool(&url, &names).await;
    let suffix = uniq();
    let admin_a = create_user(&seed, &format!("td-a-{suffix}@hb.test")).await;
    let admin_b = create_user(&seed, &format!("td-b-{suffix}@hb.test")).await;
    let org_a = create_org(&seed, &format!("hb-td-a-{suffix}"), &admin_a).await;
    let org_b = create_org(&seed, &format!("hb-td-b-{suffix}"), &admin_b).await;
    let team_a = uuid::Uuid::new_v4().to_string();
    create_team(
        &seed,
        &org_a,
        &admin_a,
        &team_a,
        "Doomed",
        &format!("td-doomed-{suffix}"),
        "active",
    )
    .await;
    let bearer_a = bearer_for(&admin_a, "td-a@hb.test");
    let bearer_b = bearer_for(&admin_b, "td-b@hb.test");
    let teams = |org: &str| format!("/api/v1/orgs/{org}/teams");
    let team = |org: &str| format!("/api/v1/orgs/{org}/teams/{team_a}");

    let mut observed = vec![format!(
        "b deletes a's team via b: {}",
        served_call(&app, "DELETE", team(&org_b), &bearer_b, None).await
    )];
    observed.push(format!(
        "after b: {}",
        team_delete_state(&seed, &team_a).await
    ));
    observed.push(format!(
        "a deletes: {}",
        served_call(&app, "DELETE", team(&org_a), &bearer_a, None).await
    ));
    observed.push(format!(
        "after a: {}",
        team_delete_state(&seed, &team_a).await
    ));
    for (label, method, uri, body) in [
        ("a lists a", "GET", teams(&org_a), None),
        ("a deletes again", "DELETE", team(&org_a), None),
        (
            "a renames the deleted team",
            "PATCH",
            team(&org_a),
            Some(r#"{"name":"Revived"}"#.to_string()),
        ),
        (
            "a lists the deleted team's members",
            "GET",
            format!("{}/members", team(&org_a)),
            None,
        ),
    ] {
        observed.push(format!(
            "{label}: {}",
            served_call(&app, method, uri, &bearer_a, body).await
        ));
    }
    observed.push(format!(
        "at the end: {}",
        team_delete_state(&seed, &team_a).await
    ));
    log.record(format!("observed={observed:#?}"));

    drop(seed);
    cell.shutdown().await.expect("hosted cell structured shutdown");
    teardown(&admin, &names).await;
    admin.close().await;
    fixture.release().await;

    let no_team = r#"404 {"error":"not_found","message":"team not found in this organization"}"#;
    assert_eq!(
        observed,
        vec![
            format!("b deletes a's team via b: {no_team}"),
            "after b: status=active audited=0".to_string(),
            "a deletes: 204 ".to_string(),
            "after a: status=deleted audited=1".to_string(),
            "a lists a: 200 []".to_string(),
            format!("a deletes again: {no_team}"),
            format!("a renames the deleted team: {no_team}"),
            format!("a lists the deleted team's members: {no_team}"),
            "at the end: status=deleted audited=1".to_string(),
        ],
        "a team delete must really delete the org's own team and must be a 404, never a \
         silent 204, for any other org's team"
    );
}

/// Seed one issued SVID — the enrollment record of a BYO executor — for
/// `org_id` through the migration identity. `owner_user_id` makes it a
/// self-enrolled, owner-scoped executor (Fleet Connect M1).
async fn seed_executor_identity(
    pool: &AnyPool,
    org_id: &str,
    executor_id: &str,
    owner_user_id: Option<&str>,
) -> String {
    let now = chrono::Utc::now().timestamp();
    let serial = uuid::Uuid::new_v4().simple().to_string();
    IssuedSvidStore::new(pool)
        .record_issued(&IssuedSvidRow {
            serial_hex: serial.clone(),
            tenant: org_id.to_string(),
            team_id: None,
            owner_user_id: owner_user_id.map(str::to_string),
            project: None,
            vm_id: executor_id.to_string(),
            spiffe_id: format!("spiffe://executors.agentharbor.test/ah/executor/{executor_id}"),
            issued_at: now - 1,
            expires_at: now + 3_600,
            revoked_at: None,
            session: None,
            managed: None,
        })
        .await
        .unwrap_or_else(|error| panic!("seed executor identity {executor_id}: {error}"));
    serial
}

/// `POST /api/v1/executors/{id}/share` through the served production hosted
/// `ah_rest_server::Server`, whose request database is the genuine non-owner
/// request login over the converged catalog (`org_executor_policies`,
/// `executor_team_authorizations` and `policy_decision_log` forced-RLS).
///
/// Before Batch 8c the handler granted on the bare request pool: every hosted
/// share answered `500 share_failed` (the INSERT failed the row-security WITH
/// CHECK) AFTER an allow row had been appended, so the decision log claimed a
/// widening that never happened. Now the policy read, the ownership and
/// membership checks, the grant and the decision record are one signed org
/// transaction:
///
///   * the owner shares her laptop into her team (and again, idempotently):
///     200, and the grant is visible in org A's signed context only;
///   * another org's executor is `404 active_executor_not_found` and another
///     org's team `403 team_membership_required`, each recorded as a deny,
///     never as an allow, and neither writes a grant;
///   * a grant that fails (INSERT revoked from the request role for one call)
///     is `500 share_failed` and leaves NO allow row: the decision and the
///     grant commit or roll back together;
///   * the request pool with no org context sees no grant and no decision, and
///     org B's signed context sees neither of org A's; and
///   * the pool-level `is_authorized` read is PostgreSQL-correct on the
///     converged catalog (UUID `org_id` compared as text).
#[tokio::test(flavor = "multi_thread")]
async fn rest_server_executor_share_runs_in_one_signed_org_transaction() {
    let mut log = TestLog::new("executor-share-signed-org-transaction");
    let admin_url = postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("hostedshare_{}", uniq());
    let url = create_test_database(&admin_url, &dbname).await;
    let admin = admin_pool(&url).await;
    let names = shared_public_names();
    // Guard the cluster-global footprint from here on: an abort after this
    // point must still release it (see `HostedFixture`).
    let mut fixture = HostedFixture::with_database(&test_log_dir(), &admin_url, &dbname, &names);

    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_key: test_support::org_context_key_for_tests(),
        hosted_migrator: test_support::hosted_migrator_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("prepare the product catalog and platform roles");
    let request_url = test_support::prepare_request_login(&admin, &url, &names).await;
    let maintenance_url = test_support::prepare_maintenance_login(&admin, &url, &names).await;
    let worker_url = prepare_product_worker_login(&admin, &url, &names).await;
    let raw_request = admin_pool(&request_url).await;
    let request_identity: String = sqlx::query_scalar("SELECT session_user::text")
        .fetch_one(&raw_request)
        .await
        .expect("read the request identity");
    assert_eq!(request_identity, names.request);

    let seed = schema_pool(&url, &names).await;
    let suffix = uniq();
    let email_a = format!("share-a-{suffix}@hb.test");
    let alice = create_user(&seed, &email_a).await;
    let bob = create_user(&seed, &format!("share-b-{suffix}@hb.test")).await;
    let org_a = create_org(&seed, &format!("hb-share-a-{suffix}"), &alice).await;
    let org_b = create_org(&seed, &format!("hb-share-b-{suffix}"), &bob).await;
    let mut teams = Vec::new();
    for (org, member, label) in [
        (&org_a, &alice, "alpha"),
        (&org_a, &alice, "alpha-2"),
        (&org_b, &bob, "beta"),
    ] {
        let team = uuid::Uuid::new_v4().to_string();
        create_team(
            &seed,
            org,
            member,
            &team,
            label,
            &format!("share-{label}-{suffix}"),
            "active",
        )
        .await;
        teams.push(team);
    }
    let (alpha, alpha_2, beta) = (teams[0].clone(), teams[1].clone(), teams[2].clone());
    let laptop = format!("byo-laptop-{suffix}");
    let exec_b = format!("byo-b-{suffix}");
    seed_executor_identity(&seed, &org_a, &laptop, Some(&alice)).await;
    seed_executor_identity(&seed, &org_b, &exec_b, None).await;
    // A non-default policy, so the pinned version/epoch prove the policy was
    // read in org A's signed context (an unsigned read answers the default).
    sqlx::query(
        "INSERT INTO org_executor_policies \
           (org_id, self_enroll_allowed, policy_name, policy_version, access_epoch) \
         VALUES ($1, 1, 'acme-fleet', 'v7', 3)",
    )
    .bind(&org_a)
    .execute(&seed)
    .await
    .expect("seed org A's executor policy");

    let (_executor_ca_dir, executor_ca_cert, executor_ca_key) = test_executor_ca();
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: request_url.clone(),
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        jwt_issuers: Some(vec!["https://platform.agentharbor.test".to_string()]),
        jwt_audiences: Some(vec!["agent-harbor-rest".to_string()]),
        platform: PlatformConfig {
            enabled: true,
            local_identity_fixtures_enabled: false,
            billing_service_url: None,
            serving_database_url: Some(request_url.clone()),
            worker_database_url: Some(worker_url),
            maintenance_database_url: Some(maintenance_url),
            org_context_signer: Some(test_support::org_context_signer_for_tests()),
            sso_secrets_kek: Some(test_sso_kek()),
            canonical_origin: None,
            front_door_origin_hosts: Vec::new(),
            marketing_root: None,
            executor_svid_ca_cert_path: Some(executor_ca_cert),
            executor_svid_ca_key_path: Some(executor_ca_key),
            executor_trust_domain: Some("executors.agentharbor.test".to_string()),
            executor_gateway_url: Some("https://gateway.agentharbor.test".to_string()),
            byo_executor_enabled: true,
            managed_executor_enabled: false,
            self_enroll_mints_per_minute: None,
            sdk_token_key: ah_rest_server::sdk_auth::SdkTokenKey::from_bytes(&[0x5du8; 32]),
            executor_credential_key: ah_local_db::ExecutorCredentialKey::from_bytes(&[0x6eu8; 32]),
            max_session_lifetime_secs: None,
            executor_svid_lifetime_secs: None,
        },
        hosted_pg_names: Some(names.clone()),
        ..Default::default()
    };
    let server = Server::new(config)
        .await
        .expect("production hosted server must accept the restricted principals");
    let bound = server.bind().await.expect("bind the production hosted server");
    let base = format!("http://{}", bound.local_addr());
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    let server_handle = tokio::spawn(async move {
        bound
            .serve_with_shutdown(async move {
                let _ = shutdown_rx.await;
            })
            .await
    });

    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("build HTTP client");
    let bearer_a = bearer_for_org(&alice, &email_a, &org_a);
    let share = |executor: String, team: String| {
        let client = client.clone();
        let base = base.clone();
        let bearer = bearer_a.clone();
        let org = org_a.clone();
        async move {
            let response = client
                .post(format!("{base}/api/v1/executors/{executor}/share"))
                .header("host", "agent-harbor.com")
                .header(reqwest::header::AUTHORIZATION, &bearer)
                .header("X-AH-Tenant", &org)
                .json(&serde_json::json!({ "team_id": team }))
                .send()
                .await
                .expect("send the executor share");
            let status = response.status().as_u16();
            format!(
                "{status} {}",
                response.text().await.expect("read the share body")
            )
        }
    };

    let mut observed = Vec::new();
    for (label, executor, team) in [
        ("a shares laptop into alpha", &laptop, &alpha),
        ("a shares laptop into alpha again", &laptop, &alpha),
        ("a shares b's executor into alpha", &exec_b, &alpha),
        ("a shares laptop into b's team", &laptop, &beta),
    ] {
        observed.push(format!(
            "{label}: {}",
            share(executor.clone(), team.clone()).await
        ));
    }
    // One grant that fails at the INSERT: the allow row appended earlier in the
    // same transaction must roll back with it.
    let revoke_insert = format!(
        "REVOKE INSERT ON TABLE public.executor_team_authorizations FROM {}",
        names.request
    );
    sqlx::raw_sql(&revoke_insert)
        .execute(&admin)
        .await
        .expect("revoke the request role's grant INSERT");
    observed.push(format!(
        "a shares laptop into alpha-2 while the grant fails: {}",
        share(laptop.clone(), alpha_2.clone()).await
    ));
    sqlx::raw_sql(&format!(
        "GRANT INSERT ON TABLE public.executor_team_authorizations TO {}",
        names.request
    ))
    .execute(&admin)
    .await
    .expect("restore the request role's grant INSERT");

    // The request login: no org context sees nothing; org A's signed context
    // sees exactly its grant; org B's sees none of org A's.
    let signer = test_support::org_context_signer_for_names(&names);
    let mut unsigned = Vec::new();
    for relation in ["executor_team_authorizations", "policy_decision_log"] {
        let count: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {relation}"))
            .fetch_one(&raw_request)
            .await
            .unwrap_or_else(|error| panic!("unsigned {relation} count: {error}"));
        unsigned.push(format!("{relation}={count}"));
    }
    let mut signed = Vec::new();
    for org in [&org_a, &org_b] {
        let mut tx = ah_platform_api::security::begin_org_tx(&raw_request, &signer, org)
            .await
            .expect("begin a signed org transaction on the request login");
        let grants: Vec<String> = sqlx::query_scalar(
            "SELECT executor_id || '@' || team_id FROM executor_team_authorizations \
             ORDER BY executor_id, team_id",
        )
        .fetch_all(&mut *tx)
        .await
        .expect("signed grant read");
        tx.rollback().await.expect("end the signed probe");
        signed.push(format!("{grants:?}"));
    }
    observed.push(format!(
        "unsigned {} | signed a={} b={}",
        unsigned.join(" "),
        signed[0],
        signed[1]
    ));

    // The decision chains, read through the migration identity.
    let decisions: Vec<String> = sqlx::query_scalar(
        "SELECT org_id || ':' || seq || ':' || decision || ':' || reason_code || ':' || \
                COALESCE(executor_id, '-') || ':' || policy_version || ':' || access_epoch \
         FROM policy_decision_log ORDER BY org_id = $1 DESC, seq",
    )
    .bind(&org_a)
    .fetch_all(&seed)
    .await
    .expect("read the decision chains");
    let pool_read = ah_local_db::ExecutorTeamAuthorizationStore::new(&seed);
    let is_authorized = pool_read
        .is_authorized(&laptop, &org_a, &alpha)
        .await
        .map_err(|error| error.to_string());
    let teams_for_laptop = pool_read
        .teams_for_executor(&laptop, &org_a)
        .await
        .map_err(|error| error.to_string());
    observed.push(format!(
        "decisions={decisions:?} | pool is_authorized={is_authorized:?} \
         teams_for_executor={teams_for_laptop:?}"
    ));
    let observed: Vec<String> = observed
        .into_iter()
        .map(|line| {
            relabel(
                line,
                &[
                    (&alpha_2, "<alpha-2>"),
                    (&alpha, "<alpha>"),
                    (&beta, "<beta>"),
                    (&laptop, "<laptop>"),
                    (&exec_b, "<exec-b>"),
                    (&org_a, "<org-a>"),
                    (&org_b, "<org-b>"),
                ],
            )
        })
        .collect();
    log.record(format!("observed={observed:#?}"));

    shutdown_tx.send(()).expect("signal the production server shutdown");
    server_handle
        .await
        .expect("hosted server task joins")
        .expect("production structured shutdown succeeds");
    raw_request.close().await;
    drop(seed);
    teardown(&admin, &names).await;
    admin.close().await;
    fixture.release().await;

    let shared = r#"200 {"executor_id":"<laptop>","team_id":"<alpha>"}"#;
    assert_eq!(
        observed,
        vec![
            format!("a shares laptop into alpha: {shared}"),
            format!("a shares laptop into alpha again: {shared}"),
            "a shares b's executor into alpha: 404 {\"error\":\"active_executor_not_found\",\
             \"detail\":\"no active executor identity exists in this organization\",\
             \"policy_name\":\"acme-fleet\"}"
                .to_string(),
            "a shares laptop into b's team: 403 {\"error\":\"team_membership_required\",\
             \"detail\":\"the authenticated user is not a live member of the requested team\",\
             \"policy_name\":\"acme-fleet\"}"
                .to_string(),
            "a shares laptop into alpha-2 while the grant fails: 500 {\"error\":\"share_failed\",\
             \"detail\":\"failed to record the executor team authorization\"}"
                .to_string(),
            "unsigned executor_team_authorizations=0 policy_decision_log=0 | \
             signed a=[\"<laptop>@<alpha>\"] b=[]"
                .to_string(),
            "decisions=[\"<org-a>:1:allow:share_granted:<laptop>:v7:3\", \
             \"<org-a>:2:allow:share_granted:<laptop>:v7:3\", \
             \"<org-a>:3:deny:active_executor_not_found:<exec-b>:v7:3\", \
             \"<org-a>:4:deny:team_membership_required:<laptop>:v7:3\"] | \
             pool is_authorized=Ok(true) teams_for_executor=Ok([\"<alpha>\"])"
                .to_string(),
        ],
        "a hosted executor share must grant and record in one signed org transaction, and \
         refuse another org's executor or team without a grant or an allow row"
    );
}

/// `POST /api/v1/orgs/{org}/teams/{team}/executors/{executor}` through the
/// served `platform_router` over the production catalog: an org admin may
/// enroll the org's OWN executors for its team — a platform-managed one
/// (`managed_executors`) and a BYO one (an `issued_svids` enrollment record) —
/// and nothing else. Another org's managed or BYO executor, and an id nothing
/// ever enrolled, are the endpoint's 404 and write no authorization and no
/// audit row.
///
/// `executor_team_authorizations.executor_id` is free text with no foreign
/// key, so before Batch 8c each of the three refusals answered 204 and stored
/// an (inert) authorization of a foreign executor for org A's team.
#[tokio::test(flavor = "multi_thread")]
async fn rest_server_team_management_enrolls_only_the_orgs_own_executors() {
    let mut log = TestLog::new("team-management-enrolls-only-own-executors");
    let admin_url = postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("hostedenroll_{}", uniq());
    let url = create_test_database(&admin_url, &dbname).await;
    let admin = admin_pool(&url).await;
    let names = shared_public_names();
    // Guard the cluster-global footprint from here on: an abort after this
    // point must still release it (see `HostedFixture`).
    let mut fixture = HostedFixture::with_database(&test_log_dir(), &admin_url, &dbname, &names);

    let (app, cell) = boot_unified_app(&url, &names).await;
    let seed = schema_pool(&url, &names).await;
    let suffix = uniq();
    let admin_a = create_user(&seed, &format!("te-a-{suffix}@hb.test")).await;
    let admin_b = create_user(&seed, &format!("te-b-{suffix}@hb.test")).await;
    let org_a = create_org(&seed, &format!("hb-te-a-{suffix}"), &admin_a).await;
    let org_b = create_org(&seed, &format!("hb-te-b-{suffix}"), &admin_b).await;
    let team = uuid::Uuid::new_v4().to_string();
    create_team(
        &seed,
        &org_a,
        &admin_a,
        &team,
        "Alpha",
        &format!("te-alpha-{suffix}"),
        "active",
    )
    .await;
    let managed_a = add_executor(&seed, &org_a).await;
    let managed_b = add_executor(&seed, &org_b).await;
    let byo_a = format!("byo-a-{suffix}");
    let byo_b = format!("byo-b-{suffix}");
    seed_executor_identity(&seed, &org_a, &byo_a, None).await;
    seed_executor_identity(&seed, &org_b, &byo_b, None).await;
    let never_enrolled = format!("never-enrolled-{suffix}");
    let bearer_a = bearer_for(&admin_a, "te-a@hb.test");

    let mut observed = Vec::new();
    for (label, executor) in [
        ("a enrolls its managed executor", &managed_a),
        ("a enrolls its BYO executor", &byo_a),
        ("a enrolls b's managed executor", &managed_b),
        ("a enrolls b's BYO executor", &byo_b),
        ("a enrolls a never-enrolled id", &never_enrolled),
    ] {
        observed.push(format!(
            "{label}: {}",
            served_call(
                &app,
                "POST",
                format!("/api/v1/orgs/{org_a}/teams/{team}/executors/{executor}"),
                &bearer_a,
                None,
            )
            .await
        ));
    }
    let stored: Vec<String> = sqlx::query_scalar(
        "SELECT executor_id || '@' || CAST(org_id AS TEXT) FROM executor_team_authorizations \
         ORDER BY executor_id",
    )
    .fetch_all(&seed)
    .await
    .expect("inspect stored authorizations");
    let audited: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM admin_audit_log WHERE action = 'executor_enrolled_for_team'",
    )
    .fetch_one(&seed)
    .await
    .expect("count audited enrollments");
    observed.push(format!("stored={stored:?} audited={audited}"));
    let observed: Vec<String> = observed
        .into_iter()
        .map(|line| {
            relabel(
                line,
                &[
                    (&managed_a, "<managed-a>"),
                    (&managed_b, "<managed-b>"),
                    (&byo_a, "<byo-a>"),
                    (&byo_b, "<byo-b>"),
                    (&never_enrolled, "<never>"),
                    (&org_a, "<org-a>"),
                ],
            )
        })
        .collect();
    log.record(format!("observed={observed:#?}"));

    drop(seed);
    cell.shutdown().await.expect("hosted cell structured shutdown");
    teardown(&admin, &names).await;
    admin.close().await;
    fixture.release().await;

    let not_found =
        r#"404 {"error":"not_found","message":"executor not found in this organization"}"#;
    // `stored` sorts `byo-…` before `exec-…` (the managed-executor ids).
    assert_eq!(
        observed,
        vec![
            "a enrolls its managed executor: 204 ".to_string(),
            "a enrolls its BYO executor: 204 ".to_string(),
            format!("a enrolls b's managed executor: {not_found}"),
            format!("a enrolls b's BYO executor: {not_found}"),
            format!("a enrolls a never-enrolled id: {not_found}"),
            "stored=[\"<byo-a>@<org-a>\", \"<managed-a>@<org-a>\"] audited=2".to_string(),
        ],
        "only the org's own managed and BYO executors may be enrolled for its team"
    );
}

/// Seed one pending invitation of `org_id` for `email` onto `team_id` through
/// the migration identity; returns the RAW accept token.
async fn seed_team_invitation(
    pool: &AnyPool,
    org_id: &str,
    inviter: &str,
    email: &str,
    team_id: &str,
) -> String {
    let token = format!("invite-{}", uniq());
    sqlx::query(
        "INSERT INTO invitations \
           (id, org_id, email, role, token_hash, invited_by, expires_at, team_id, team_role) \
         VALUES ($1, $2::uuid, $3, 'viewer', $4, $5, NOW() + INTERVAL '1 day', $6, 'member')",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(org_id)
    .bind(email)
    .bind(ah_auth::hash_refresh_token(&token))
    .bind(inviter)
    .bind(team_id)
    .execute(pool)
    .await
    .unwrap_or_else(|error| panic!("seed invitation for {email}: {error}"));
    token
}

/// The accepted state of one team invitation, read through the migration
/// identity.
async fn invitation_outcome(
    seed: &AnyPool,
    org_id: &str,
    team_id: &str,
    user_id: &str,
    token: &str,
) -> String {
    let org_members: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM org_members \
         WHERE org_id = $1::uuid AND user_id = $2 AND status = 'active'",
    )
    .bind(org_id)
    .bind(user_id)
    .fetch_one(seed)
    .await
    .expect("count org memberships");
    let team_members: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM team_members WHERE team_id = $1 AND user_id = $2 AND status = 'active'",
    )
    .bind(team_id)
    .bind(user_id)
    .fetch_one(seed)
    .await
    .expect("count team memberships");
    let consumed: bool =
        sqlx::query_scalar("SELECT accepted_at IS NOT NULL FROM invitations WHERE token_hash = $1")
            .bind(ah_auth::hash_refresh_token(token))
            .fetch_one(seed)
            .await
            .expect("read the invitation");
    let team_status: String = sqlx::query_scalar("SELECT status FROM teams WHERE id = $1")
        .bind(team_id)
        .fetch_one(seed)
        .await
        .expect("read the team");
    format!(
        "org_members={org_members} team_members={team_members} consumed={consumed} \
         team={team_status}"
    )
}

/// `POST /api/v1/auth/invite/{token}/accept` for a TEAM invitation, through the
/// served `platform_router` over the production catalog and the request role,
/// racing a concurrent soft-delete of the invitation's team.
///
/// The delete is staged first and left uncommitted; the accept starts; the
/// delete commits 500 ms later. The accept's team guard is a row lock (the
/// team-management write guard), so it WAITS for the delete and then sees the
/// team gone: it applies the org membership only — the documented "team
/// deleted between invite and accept" contract — and creates no team
/// membership. Before Batch 8c the guard was a plain `SELECT`: under READ
/// COMMITTED it read the not-yet-deleted team, and the accept inserted an
/// ACTIVE membership in a team deleted a moment later.
///
/// A second invitation onto a live team is the positive control: through the
/// same guard it applies both memberships.
///
/// The third invitation races a team-management member ADD on its team: the
/// add holds the team row lock (`lock_team_in_org`) and then INSERTs a
/// `team_members` row, whose foreign-key check takes `FOR KEY SHARE` on the
/// `orgs` row. The accept holds its org lock and waits for the team lock, so
/// an org lock of mode `FOR UPDATE` (which conflicts with `FOR KEY SHARE`)
/// closed a lock cycle PostgreSQL broke by aborting one side with `deadlock
/// detected`. With `FOR NO KEY UPDATE` the add commits and the accept then
/// applies both memberships.
#[tokio::test(flavor = "multi_thread")]
async fn rest_server_invitation_accept_waits_for_concurrent_team_writes() {
    let mut log = TestLog::new("invitation-accept-concurrent-team-delete");
    let admin_url = postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("hostedaccept_{}", uniq());
    let url = create_test_database(&admin_url, &dbname).await;
    let admin = admin_pool(&url).await;
    let names = shared_public_names();
    // Guard the cluster-global footprint from here on: an abort after this
    // point must still release it (see `HostedFixture`).
    let mut fixture = HostedFixture::with_database(&test_log_dir(), &admin_url, &dbname, &names);

    let (app, cell) = boot_unified_app(&url, &names).await;
    let seed = schema_pool(&url, &names).await;
    let suffix = uniq();
    let owner = create_user(&seed, &format!("ia-owner-{suffix}@hb.test")).await;
    let org = create_org(&seed, &format!("hb-ia-{suffix}"), &owner).await;
    let mut teams = Vec::new();
    for label in ["live", "doomed", "busy"] {
        let team = uuid::Uuid::new_v4().to_string();
        create_team(
            &seed,
            &org,
            &owner,
            &team,
            label,
            &format!("ia-{label}-{suffix}"),
            "active",
        )
        .await;
        teams.push(team);
    }
    let (live, doomed, busy) = (teams[0].clone(), teams[1].clone(), teams[2].clone());

    let mut observed = Vec::new();
    // Positive control: a live team.
    let email = format!("ia-live-{suffix}@hb.test");
    let invitee = create_user(&seed, &email).await;
    let token = seed_team_invitation(&seed, &org, &owner, &email, &live).await;
    let accepted = served_call(
        &app,
        "POST",
        format!("/api/v1/auth/invite/{token}/accept"),
        &bearer_for(&invitee, &email),
        None,
    )
    .await;
    observed.push(format!(
        "accept onto a live team: {} | {}",
        &accepted[..3],
        invitation_outcome(&seed, &org, &live, &invitee, &token).await
    ));

    // The race: the team delete holds the team row, uncommitted.
    let email = format!("ia-doomed-{suffix}@hb.test");
    let invitee = create_user(&seed, &email).await;
    let token = seed_team_invitation(&seed, &org, &owner, &email, &doomed).await;
    let mut deleter = seed.begin().await.expect("begin the concurrent team delete");
    sqlx::query("UPDATE teams SET status = 'deleted' WHERE id = $1")
        .bind(&doomed)
        .execute(&mut *deleter)
        .await
        .expect("stage the concurrent team delete");
    let invitee_bearer = bearer_for(&invitee, &email);
    let accept = served_call(
        &app,
        "POST",
        format!("/api/v1/auth/invite/{token}/accept"),
        &invitee_bearer,
        None,
    );
    let release = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        deleter.commit().await.expect("commit the concurrent team delete");
    };
    let (accepted, ()) = tokio::join!(accept, release);
    observed.push(format!(
        "accept racing the team delete: {} | {}",
        &accepted[..3],
        invitation_outcome(&seed, &org, &doomed, &invitee, &token).await
    ));

    // The race with a member add: the add holds the team row and, once the
    // accept is waiting for that row while holding its org lock, INSERTs a
    // membership (an FK check on `orgs`), then commits.
    let peer = create_user(&seed, &format!("ia-peer-{suffix}@hb.test")).await;
    let email = format!("ia-busy-{suffix}@hb.test");
    let invitee = create_user(&seed, &email).await;
    let token = seed_team_invitation(&seed, &org, &owner, &email, &busy).await;
    let mut adder = seed.begin().await.expect("begin the concurrent member add");
    sqlx::query("UPDATE teams SET status = status WHERE id = $1 AND status = 'active'")
        .bind(&busy)
        .execute(&mut *adder)
        .await
        .expect("take the team row lock as the member add does");
    let invitee_bearer = bearer_for(&invitee, &email);
    let accept = served_call(
        &app,
        "POST",
        format!("/api/v1/auth/invite/{token}/accept"),
        &invitee_bearer,
        None,
    );
    let add = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let inserted = sqlx::query(
            "INSERT INTO team_members (id, team_id, org_id, user_id, role, status) \
             VALUES ($1, $2, $3::uuid, $4, 'member', 'active')",
        )
        .bind(format!("membership-{}", uniq()))
        .bind(&busy)
        .bind(&org)
        .bind(&peer)
        .execute(&mut *adder)
        .await;
        match inserted {
            Ok(_) => match adder.commit().await {
                Ok(()) => "committed".to_string(),
                Err(error) => format!("commit failed: {error}"),
            },
            Err(error) => format!("insert failed: {error}"),
        }
    };
    let (accepted, added) = tokio::join!(accept, add);
    let peer_members: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM team_members \
         WHERE team_id = $1 AND user_id = $2 AND status = 'active'",
    )
    .bind(&busy)
    .bind(&peer)
    .fetch_one(&seed)
    .await
    .expect("count the added membership");
    observed.push(format!(
        "accept racing a member add: {} | {} | add {added} peer_members={peer_members}",
        &accepted[..3],
        invitation_outcome(&seed, &org, &busy, &invitee, &token).await
    ));
    log.record(format!("observed={observed:#?}"));

    drop(seed);
    cell.shutdown().await.expect("hosted cell structured shutdown");
    teardown(&admin, &names).await;
    admin.close().await;
    fixture.release().await;

    assert_eq!(
        observed,
        vec![
            "accept onto a live team: 200 | org_members=1 team_members=1 consumed=true \
             team=active"
                .to_string(),
            "accept racing the team delete: 200 | org_members=1 team_members=0 consumed=true \
             team=deleted"
                .to_string(),
            "accept racing a member add: 200 | org_members=1 team_members=1 consumed=true \
             team=active | add committed peer_members=1"
                .to_string(),
        ],
        "an invitation accept must wait for a concurrent team delete and then apply no \
         membership in the deleted team, and wait for a concurrent member add without a \
         lock cycle"
    );
}

// ============================================================================
// Batch 8d: hosted placement and BYO executor selection in the signed org
// context.
// ============================================================================

/// A feature descriptor advertising `name` at 1.0.0, healthy, system-wide.
fn placement_feature(name: &str) -> ah_domain_types::executor_features::FeatureDescriptor {
    use ah_domain_types::executor_features::{
        FeatureDescriptor, FeatureHealth, FeatureName, FeatureScope,
    };
    FeatureDescriptor {
        name: FeatureName::new(name).expect("canonical feature name"),
        version: "1.0.0".to_string(),
        attributes: Default::default(),
        scope: FeatureScope::SystemWide,
        health: FeatureHealth::Available,
    }
}

/// Record an executor's advertised inventory exactly the way the executor
/// gateway does on `Hello`: through `ExecutorFeaturesStore`, as the role
/// holding the gateway inventory policy, stamped with the organization its issued SVID
/// authorizes. Returns the outcome so a failure is part of the transcript.
async fn write_executor_inventory(
    gateway: &AnyPool,
    executor_id: &str,
    org_id: &str,
    features: &[&str],
) -> String {
    let features: Vec<_> = features.iter().map(|name| placement_feature(name)).collect();
    match ah_local_db::ExecutorFeaturesStore::new(gateway)
        .replace_features_for_org(executor_id, org_id, &features)
        .await
    {
        Ok(()) => "ok".to_string(),
        Err(error) => format!("error: {error}"),
    }
}

/// Grant `executor_id` to `team_id` of `org_id` through a raw
/// `executor_team_authorizations` row, bypassing every handler check. Used
/// both for a legitimate widening and for rows no handler would ever write
/// (another org's executor granted into this org, or this org's executor
/// granted into another org).
async fn seed_team_authorization(pool: &AnyPool, executor_id: &str, org_id: &str, team_id: &str) {
    sqlx::query(
        "INSERT INTO executor_team_authorizations (id, executor_id, org_id, team_id) \
         VALUES ($1, $2, $3::uuid, $4)",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(executor_id)
    .bind(org_id)
    .bind(team_id)
    .execute(pool)
    .await
    .unwrap_or_else(|error| panic!("seed authorization of {executor_id}: {error}"));
}

/// Seed one org-level task attributed to `created_by`; returns its id.
async fn seed_attributed_task(
    pool: &AnyPool,
    org_id: &str,
    created_by: &str,
    marker: &str,
) -> String {
    let task_id = format!("task-{marker}-{}", uniq());
    sqlx::query(
        "INSERT INTO tasks (id, org_id, prompt, status, created_by_user_id, workspace_path, \
                            created_at, updated_at) \
         VALUES ($1, $2::uuid, $3, 'running', $4, '/workspace/placement', NOW(), NOW())",
    )
    .bind(&task_id)
    .bind(org_id)
    .bind(format!("{marker} placement task"))
    .bind(created_by)
    .execute(pool)
    .await
    .unwrap_or_else(|error| panic!("seed task {marker}: {error}"));
    task_id
}

/// Hosted capability-aware placement (`POST /tasks/{id}/sub-sessions` with
/// `requires`, Task-Orchestration-SDK.md "Requirements, not resources",
/// Executor-Enrollment.md §6.8) through the served production hosted
/// `ah_rest_server::Server`, whose request database is the genuine non-owner
/// request login over the converged catalog.
///
/// Before Batch 8d hosted placement could not work at all: `executor_features`
/// did not exist in the PostgreSQL catalog (every requirement was a `500
/// placement store error`), the owner predicate compared the UUID
/// `executor_team_authorizations.org_id` with text (`operator does not exist:
/// uuid = text`), and the matcher read forced-RLS `team_members` /
/// `executor_team_authorizations` on the unsigned request pool, where they are
/// empty. Now the inventory is written through the gateway inventory policy,
/// stamped with the org of the executor's SVID, and placement reads it inside
/// the requesting org's signed transaction:
///
///   * a requirement lands on the org's own executor, even though another
///     org's executor that advertises it too sorts first;
///   * a requirement only another org's executor advertises is refused
///     (`409 no_matching_executor`), even when a forged
///     `executor_team_authorizations` row grants that executor into this org's
///     team;
///   * a self-enrolled laptop is placed only for its owner, and for a live
///     member of a team its owner widened it to; another member is refused,
///     and another org is refused even with a foreign authorization row
///     granting the laptop into its team;
///   * a spawn without requirements is left to the launch path (no executor);
///   * the request login with no org context sees no inventory and places
///     nothing; each org's signed context sees only its own; and the request
///     login cannot write inventory, while the gateway identity can.
#[tokio::test(flavor = "multi_thread")]
async fn rest_server_places_work_on_the_orgs_own_executors_in_the_signed_org_context() {
    let mut log = TestLog::new("placement-signed-org-context");
    let admin_url = postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("hostedplace_{}", uniq());
    let url = create_test_database(&admin_url, &dbname).await;
    let admin = admin_pool(&url).await;
    let names = shared_public_names();
    // Guard the cluster-global footprint from here on: an abort after this
    // point must still release it (see `HostedFixture`).
    let mut fixture = HostedFixture::with_database(&test_log_dir(), &admin_url, &dbname, &names);

    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_key: test_support::org_context_key_for_tests(),
        hosted_migrator: test_support::hosted_migrator_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("prepare the product catalog and platform roles");
    let request_url = test_support::prepare_request_login(&admin, &url, &names).await;
    let maintenance_url = test_support::prepare_maintenance_login(&admin, &url, &names).await;
    let worker_url = prepare_product_worker_login(&admin, &url, &names).await;
    let raw_request = admin_pool(&request_url).await;
    // The dedicated executor-gateway login, the only holder of the gateway
    // inventory policy.
    let gateway = admin_pool(&prepare_executor_gateway_login(&admin, &url, &names).await).await;

    let seed = schema_pool(&url, &names).await;
    let suffix = uniq();
    let email_a = format!("place-alice-{suffix}@hb.test");
    let email_b = format!("place-bob-{suffix}@hb.test");
    let alice = create_user(&seed, &email_a).await;
    let carol = create_user(&seed, &format!("place-carol-{suffix}@hb.test")).await;
    let bob = create_user(&seed, &email_b).await;
    let org_a = create_org(&seed, &format!("hb-place-a-{suffix}"), &alice).await;
    add_org_member(&seed, &org_a, &carol, "member").await;
    let org_b = create_org(&seed, &format!("hb-place-b-{suffix}"), &bob).await;
    let alpha = create_team(
        &seed,
        &org_a,
        &alice,
        &uuid::Uuid::new_v4().to_string(),
        "alpha",
        &format!("place-alpha-{suffix}"),
        "active",
    )
    .await;
    let bravo = create_team(
        &seed,
        &org_b,
        &bob,
        &uuid::Uuid::new_v4().to_string(),
        "bravo",
        &format!("place-bravo-{suffix}"),
        "active",
    )
    .await;

    // Org B's executor sorts FIRST, so a placement that could see it would
    // pick it: candidates are ordered by executor id.
    let foreign = format!("exec-0-b-{suffix}");
    let shared_a = format!("exec-1-a-shared-{suffix}");
    let laptop = format!("exec-2-a-laptop-{suffix}");
    let carol_box = format!("exec-3-a-carol-{suffix}");
    let identities = [
        (
            &foreign,
            &org_b,
            seed_executor_identity(&seed, &org_b, &foreign, None).await,
        ),
        (
            &shared_a,
            &org_a,
            seed_executor_identity(&seed, &org_a, &shared_a, None).await,
        ),
        (
            &laptop,
            &org_a,
            seed_executor_identity(&seed, &org_a, &laptop, Some(&alice)).await,
        ),
        (
            &carol_box,
            &org_a,
            seed_executor_identity(&seed, &org_a, &carol_box, Some(&carol)).await,
        ),
    ];
    // Every executor is connected: a hosted placement (Batch P1) chooses only
    // among the organization's live executors, through the gateway login's
    // own lease on each connection.
    let gateway_node = format!("place-gateway-{suffix}");
    ServerNodeStore::new(&gateway)
        .register(
            &gateway_node,
            "place-gateway",
            &format!("internal-{gateway_node}"),
        )
        .await
        .expect("the gateway login registers its node");
    for (executor, org, serial) in &identities {
        let claim = ExecutorGatewayStore::new(&gateway)
            .claim_authorized(DEFAULT_CELL_ID, executor, org, &gateway_node, 3_600, serial)
            .await
            .expect("the gateway login claims the executor connection");
        assert!(claim.claimed, "a fresh gateway claim must win");
    }
    // Carol widened her box to team alpha (alice is a live member). The other
    // two rows are ones no handler writes: org B's executor granted into org
    // A's team, and org A's laptop granted into org B's team.
    seed_team_authorization(&seed, &carol_box, &org_a, &alpha).await;
    seed_team_authorization(&seed, &foreign, &org_a, &alpha).await;
    seed_team_authorization(&seed, &laptop, &org_b, &bravo).await;

    let mut observed = Vec::new();
    // Every executor here is of this build, so each also advertises that it
    // delivers an assembled prompt (Enabled-Practices EP2), which placing a
    // sub-session of a built-in role requires.
    let prompt = ah_executor_control_proto::PROMPT_SNAPSHOT_FEATURE;
    for (executor, org, features) in [
        (
            &foreign,
            &org_b,
            // Everything but gpu.metal: only org A's laptop advertises that,
            // so a gpu.metal placement for org B has nowhere legitimate to go.
            vec!["os.linux", "os.windows", "vm.kvm", prompt],
        ),
        (&shared_a, &org_a, vec!["os.linux", prompt]),
        (&laptop, &org_a, vec!["gpu.metal", prompt]),
        (&carol_box, &org_a, vec!["vm.kvm", prompt]),
    ] {
        observed.push(format!(
            "gateway writes {executor}: {}",
            write_executor_inventory(&gateway, executor, org, &features).await
        ));
    }
    let task_alice = seed_attributed_task(&seed, &org_a, &alice, "alice").await;
    let task_carol = seed_attributed_task(&seed, &org_a, &carol, "carol").await;
    let task_bob = seed_attributed_task(&seed, &org_b, &bob, "bob").await;

    let (_executor_ca_dir, executor_ca_cert, executor_ca_key) = test_executor_ca();
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: request_url.clone(),
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        jwt_issuers: Some(vec!["https://platform.agentharbor.test".to_string()]),
        jwt_audiences: Some(vec!["agent-harbor-rest".to_string()]),
        platform: PlatformConfig {
            enabled: true,
            local_identity_fixtures_enabled: false,
            billing_service_url: None,
            serving_database_url: Some(request_url.clone()),
            worker_database_url: Some(worker_url),
            maintenance_database_url: Some(maintenance_url),
            org_context_signer: Some(test_support::org_context_signer_for_tests()),
            sso_secrets_kek: Some(test_sso_kek()),
            canonical_origin: None,
            front_door_origin_hosts: Vec::new(),
            marketing_root: None,
            executor_svid_ca_cert_path: Some(executor_ca_cert),
            executor_svid_ca_key_path: Some(executor_ca_key),
            executor_trust_domain: Some("executors.agentharbor.test".to_string()),
            executor_gateway_url: Some("https://gateway.agentharbor.test".to_string()),
            byo_executor_enabled: true,
            managed_executor_enabled: false,
            self_enroll_mints_per_minute: None,
            sdk_token_key: ah_rest_server::sdk_auth::SdkTokenKey::from_bytes(&[0x5du8; 32]),
            executor_credential_key: ah_local_db::ExecutorCredentialKey::from_bytes(&[0x6eu8; 32]),
            max_session_lifetime_secs: None,
            executor_svid_lifetime_secs: None,
        },
        hosted_pg_names: Some(names.clone()),
        ..Default::default()
    };
    let server = Server::new(config)
        .await
        .expect("production hosted server must accept the restricted principals");
    let bound = server.bind().await.expect("bind the production hosted server");
    let base = format!("http://{}", bound.local_addr());
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    let server_handle = tokio::spawn(async move {
        bound
            .serve_with_shutdown(async move {
                let _ = shutdown_rx.await;
            })
            .await
    });

    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("build HTTP client");
    let bearer_a = bearer_for_org(&alice, &email_a, &org_a);
    let bearer_b = bearer_for_org(&bob, &email_b, &org_b);
    // Spawn one sub-session the way a Manager does (a task-scoped SDK token
    // minted with the user's REST credential) and report
    // "<status> <placed executor | error>".
    let spawn = |bearer: String, org: String, task: String, requires: serde_json::Value| {
        let client = client.clone();
        let base = base.clone();
        async move {
            let minted: serde_json::Value = client
                .post(format!("{base}/api/v1/tasks/{task}/sdk-token"))
                .header("host", "agent-harbor.com")
                .header(reqwest::header::AUTHORIZATION, &bearer)
                .header("X-AH-Tenant", &org)
                .send()
                .await
                .expect("mint the task's SDK token")
                .json()
                .await
                .expect("decode the minted SDK token");
            let sdk_token = minted["token"]
                .as_str()
                .unwrap_or_else(|| panic!("no SDK token minted: {minted}"))
                .to_string();
            let response = client
                .post(format!("{base}/api/v1/tasks/{task}/sub-sessions"))
                .header("host", "agent-harbor.com")
                .header(
                    reqwest::header::AUTHORIZATION,
                    format!("AhSdkToken {sdk_token}"),
                )
                .json(&serde_json::json!({
                    "role": "reviewer",
                    "prompt": "run the placement probe",
                    "agent": {
                        "agent": {"software": "Codex", "version": "latest"},
                        "model": "b8d-placement-model",
                        "count": 1,
                        "settings": {}
                    },
                    "requires": requires,
                }))
                .send()
                .await
                .expect("send the sub-session spawn");
            let status = response.status().as_u16();
            let text = response.text().await.expect("read the spawn response");
            let body: serde_json::Value =
                serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text));
            if status != 201 {
                // The refusal's error code (or problem title) and the
                // requirement names it mentions; the full body goes to the log.
                let title = body
                    .get("error")
                    .or_else(|| body.get("title"))
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("<untitled>")
                    .to_string();
                let text = body.to_string();
                let unmet: Vec<&str> = ["os.windows", "gpu.metal", "vm.kvm", "os.linux"]
                    .into_iter()
                    .filter(|feature| text.contains(feature))
                    .collect();
                return format!("{status} {title} unmet={unmet:?} body={text}");
            }
            let session = body["id"].as_str().expect("spawned session id").to_string();
            let placements: serde_json::Value = client
                .get(format!("{base}/api/v1/tasks/{task}/placements"))
                .header("host", "agent-harbor.com")
                .header(reqwest::header::AUTHORIZATION, &bearer)
                .header("X-AH-Tenant", &org)
                .send()
                .await
                .expect("read the task's placements")
                .json()
                .await
                .expect("decode the task's placements");
            let executor = placements["placements"]
                .as_array()
                .and_then(|records| {
                    records.iter().find(|record| record["sessionId"] == session.as_str())
                })
                .map(|record| record["executorId"].as_str().unwrap_or("<launch path>").to_string())
                .unwrap_or_else(|| "<no placement record>".to_string());
            format!("{status} {executor}")
        }
    };
    let requires = |feature: &str| serde_json::json!([{ "feature": feature }]);

    for (label, bearer, org, task, required) in [
        (
            "alice, nothing required",
            &bearer_a,
            &org_a,
            &task_alice,
            serde_json::json!([]),
        ),
        (
            "alice, os.linux",
            &bearer_a,
            &org_a,
            &task_alice,
            requires("os.linux"),
        ),
        (
            "alice, os.windows (only org B's executor)",
            &bearer_a,
            &org_a,
            &task_alice,
            requires("os.windows"),
        ),
        (
            "alice, gpu.metal (her laptop)",
            &bearer_a,
            &org_a,
            &task_alice,
            requires("gpu.metal"),
        ),
        (
            "carol's task, gpu.metal (alice's laptop)",
            &bearer_a,
            &org_a,
            &task_carol,
            requires("gpu.metal"),
        ),
        (
            "alice, vm.kvm (carol's box, widened to alpha)",
            &bearer_a,
            &org_a,
            &task_alice,
            requires("vm.kvm"),
        ),
        (
            "bob, gpu.metal (org A's laptop, granted into bravo)",
            &bearer_b,
            &org_b,
            &task_bob,
            requires("gpu.metal"),
        ),
        (
            "bob, os.linux",
            &bearer_b,
            &org_b,
            &task_bob,
            requires("os.linux"),
        ),
    ] {
        let outcome = spawn(bearer.clone(), org.clone(), task.clone(), required).await;
        log.record(format!("{label}: {outcome}"));
        // Keep a refusal's status, title and unmet features, not its body.
        let outcome = match outcome.split_once(" body=") {
            Some((summary, _)) => summary.to_string(),
            None => outcome,
        };
        observed.push(format!("{label}: {outcome}"));
    }

    // The request login with no org context: the inventory is invisible, so
    // the matcher run on the bare pool places nothing.
    let unsigned_rows: Result<i64, sqlx::Error> =
        sqlx::query_scalar("SELECT COUNT(*) FROM executor_features")
            .fetch_one(&raw_request)
            .await;
    let unsigned_match = ah_local_db::placement::ExecutorPlacementMatcher::new(&raw_request)
        .with_owner_scope(ah_local_db::placement::PlacementScope::org(&org_a).for_user(&alice))
        .find_candidates(&[serde_json::from_value(requires("os.linux")[0].clone())
            .expect("decode the os.linux requirement")])
        .await
        .map(|candidates| {
            candidates
                .into_iter()
                .map(|candidate| candidate.executor_id)
                .collect::<Vec<_>>()
        })
        .map_err(|error| error.to_string());
    observed.push(format!(
        "unsigned rows={:?} match={unsigned_match:?}",
        unsigned_rows.map_err(|error| error.to_string())
    ));

    // Each org's signed context sees exactly its own inventory; the request
    // login may not write inventory for any org.
    let signer = test_support::org_context_signer_for_names(&names);
    for (label, org, other) in [("a", &org_a, &org_b), ("b", &org_b, &org_a)] {
        let mut tx = ah_platform_api::security::begin_org_tx(&raw_request, &signer, org)
            .await
            .expect("begin a signed org transaction on the request login");
        let visible: Result<Vec<String>, String> = sqlx::query_scalar(
            "SELECT DISTINCT executor_id FROM executor_features ORDER BY executor_id",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(|error| error.to_string());
        // The OT5 team-scoped matcher in the same signed transaction: its team
        // predicate compares the authorization's UUID `org_id` too.
        let team = if label == "a" { &alpha } else { &bravo };
        let principal = if label == "a" { &alice } else { &bob };
        let team_scoped = ah_local_db::placement::ExecutorPlacementMatcher::new(&raw_request)
            .with_scope(ah_local_db::placement::PlacementScope::team(org, team).for_user(principal))
            .find_candidates_on(&mut tx, &[])
            .await
            .map(|candidates| {
                candidates
                    .into_iter()
                    .map(|candidate| candidate.executor_id)
                    .collect::<Vec<_>>()
            })
            .map_err(|error| error.to_string());
        tx.rollback().await.expect("end the signed read");
        let mut write_outcomes = Vec::new();
        for target_org in [org, other] {
            let mut tx = ah_platform_api::security::begin_org_tx(&raw_request, &signer, org)
                .await
                .expect("begin a signed org transaction on the request login");
            let outcome = sqlx::query(
                "INSERT INTO executor_features (executor_id, feature_name, feature_version, \
                   attributes, scope, health, updated_at, org_id) \
                 VALUES ($1, 'gpu.cuda', '1.0.0', '\\x7b7d'::bytea, 'system_wide', \
                   'available', 'now', $2::uuid)",
            )
            .bind(&shared_a)
            .bind(target_org.as_str())
            .execute(&mut *tx)
            .await
            .map(|result| format!("inserted {}", result.rows_affected()))
            .unwrap_or_else(|error| {
                let text = error.to_string();
                if text.contains("permission denied for table executor_features") {
                    "permission denied".to_string()
                } else {
                    text
                }
            });
            tx.rollback().await.expect("end the signed write probe");
            write_outcomes.push(outcome);
        }
        observed.push(format!(
            "signed {label} sees={visible:?} team-scoped={team_scoped:?} writes own={} \
             other={}",
            write_outcomes[0], write_outcomes[1]
        ));
    }

    let observed: Vec<String> = observed
        .into_iter()
        .map(|line| {
            relabel(
                line,
                &[
                    (&foreign, "<b-box>"),
                    (&shared_a, "<a-shared>"),
                    (&laptop, "<a-laptop>"),
                    (&carol_box, "<a-carol-box>"),
                    (&org_a, "<org-a>"),
                    (&org_b, "<org-b>"),
                ],
            )
        })
        .collect();
    log.record(format!("observed={observed:#?}"));

    shutdown_tx.send(()).expect("signal the production server shutdown");
    server_handle
        .await
        .expect("hosted server task joins")
        .expect("production structured shutdown succeeds");
    raw_request.close().await;
    gateway.close().await;
    drop(seed);
    teardown(&admin, &names).await;
    admin.close().await;
    fixture.release().await;

    let unmet = |feature: &str| format!("409 no_matching_executor unmet=[\"{feature}\"]");
    assert_eq!(
        observed,
        vec![
            "gateway writes <b-box>: ok".to_string(),
            "gateway writes <a-shared>: ok".to_string(),
            "gateway writes <a-laptop>: ok".to_string(),
            "gateway writes <a-carol-box>: ok".to_string(),
            // Batch P1: a hosted sub-session is placed even when it requires
            // nothing; it never takes the server's own launch path.
            "alice, nothing required: 201 <a-shared>".to_string(),
            "alice, os.linux: 201 <a-shared>".to_string(),
            format!(
                "alice, os.windows (only org B's executor): {}",
                unmet("os.windows")
            ),
            "alice, gpu.metal (her laptop): 201 <a-laptop>".to_string(),
            format!(
                "carol's task, gpu.metal (alice's laptop): {}",
                unmet("gpu.metal")
            ),
            "alice, vm.kvm (carol's box, widened to alpha): 201 <a-carol-box>".to_string(),
            format!(
                "bob, gpu.metal (org A's laptop, granted into bravo): {}",
                unmet("gpu.metal")
            ),
            "bob, os.linux: 201 <b-box>".to_string(),
            "unsigned rows=Ok(0) match=Err(\"no executor satisfies the required features \
             (0 reason(s))\")"
                .to_string(),
            "signed a sees=Ok([\"<a-shared>\", \"<a-laptop>\", \"<a-carol-box>\"]) \
             team-scoped=Ok([\"<a-shared>\", \"<a-laptop>\", \"<a-carol-box>\"]) \
             writes own=permission denied other=permission denied"
                .to_string(),
            "signed b sees=Ok([\"<b-box>\"]) team-scoped=Ok([\"<b-box>\"]) \
             writes own=permission denied other=permission denied"
                .to_string(),
        ],
        "hosted placement must read the org's own inventory in its signed org context"
    );
}

/// Record a live BYO gateway lease for `executor_id`, bound to a fresh SVID of
/// `org_id` enrolled for `team_id` (or org-wide when `None`).
async fn seed_live_team_gateway(
    pool: &AnyPool,
    executor_id: &str,
    org_id: &str,
    team_id: Option<&str>,
) {
    let now = chrono::Utc::now().timestamp();
    let gateway_id = format!("gateway-{}", uniq());
    let serial = uuid::Uuid::new_v4().simple().to_string();
    ServerNodeStore::new(pool)
        .register(
            &gateway_id,
            "hosted-selection-test",
            &format!("internal-{gateway_id}"),
        )
        .await
        .expect("register BYO gateway node");
    IssuedSvidStore::new(pool)
        .record_issued(&IssuedSvidRow {
            serial_hex: serial.clone(),
            tenant: org_id.to_string(),
            team_id: team_id.map(str::to_string),
            owner_user_id: None,
            project: None,
            vm_id: executor_id.to_string(),
            spiffe_id: format!("spiffe://executors.agentharbor.test/ah/executor/{executor_id}"),
            issued_at: now - 1,
            expires_at: now + 3_600,
            revoked_at: None,
            session: None,
            managed: None,
        })
        .await
        .expect("record live BYO executor SVID");
    let claim = ExecutorGatewayStore::new(pool)
        .claim_authorized(
            DEFAULT_CELL_ID,
            executor_id,
            org_id,
            &gateway_id,
            300,
            &serial,
        )
        .await
        .expect("claim live BYO executor gateway");
    assert!(claim.claimed, "fresh BYO gateway claim must win");
}

/// Hosted BYO executor selection (`POST /api/v1/tasks` without requirements,
/// the executor inventory `GET /api/v1/executors` and the summary
/// `GET /api/v1/executors/summary`) through the served production hosted
/// `ah_rest_server::Server` over the converged catalog.
///
/// The selection joins a live gateway lease with the executor's issued SVID
/// and, for an active team, the forced-RLS `executor_team_authorizations`.
/// Before Batch 8d all three ran on the unsigned request pool, where that
/// table is empty: an executor authorized into the caller's team through an
/// authorization row was never selected (`503`) and never listed. Now they
/// read inside the requesting org's signed transaction:
///
///   * with team alpha active, the executor enrolled for team beta and
///     authorized into alpha is selected, both when requested by id and when
///     the server chooses, and it is listed and counted;
///   * org B's live executor is never selected or listed for org A, even with
///     a forged authorization row granting it into alpha and even when org A
///     requests it by id.
#[tokio::test(flavor = "multi_thread")]
async fn rest_server_selects_hosted_byo_executors_in_the_signed_org_context() {
    let mut log = TestLog::new("byo-selection-signed-org-context");
    let admin_url = postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("hostedselect_{}", uniq());
    let url = create_test_database(&admin_url, &dbname).await;
    let admin = admin_pool(&url).await;
    let names = shared_public_names();
    // Guard the cluster-global footprint from here on: an abort after this
    // point must still release it (see `HostedFixture`).
    let mut fixture = HostedFixture::with_database(&test_log_dir(), &admin_url, &dbname, &names);

    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_key: test_support::org_context_key_for_tests(),
        hosted_migrator: test_support::hosted_migrator_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("prepare the product catalog and platform roles");
    let request_url = test_support::prepare_request_login(&admin, &url, &names).await;
    let maintenance_url = test_support::prepare_maintenance_login(&admin, &url, &names).await;
    let worker_url = prepare_product_worker_login(&admin, &url, &names).await;

    let seed = schema_pool(&url, &names).await;
    let suffix = uniq();
    let email_a = format!("select-alice-{suffix}@hb.test");
    let alice = create_user(&seed, &email_a).await;
    let carol = create_user(&seed, &format!("select-carol-{suffix}@hb.test")).await;
    let bob = create_user(&seed, &format!("select-bob-{suffix}@hb.test")).await;
    let org_a = create_org(&seed, &format!("hb-select-a-{suffix}"), &alice).await;
    add_org_member(&seed, &org_a, &carol, "member").await;
    let org_b = create_org(&seed, &format!("hb-select-b-{suffix}"), &bob).await;
    // Alice's only team is alpha, so alpha is her active team: a bearer
    // without an `active_team_id` claim resolves to the caller's first live
    // team (the X-AH-Team hint below names the same one).
    let mut teams = Vec::new();
    for (org, member, label) in [
        (&org_a, &alice, "alpha"),
        (&org_a, &carol, "beta"),
        (&org_b, &bob, "bravo"),
    ] {
        teams.push(
            create_team(
                &seed,
                org,
                member,
                &uuid::Uuid::new_v4().to_string(),
                label,
                &format!("select-{label}-{suffix}"),
                "active",
            )
            .await,
        );
    }
    let (alpha, beta, bravo) = (teams[0].clone(), teams[1].clone(), teams[2].clone());
    // Org B's executor sorts FIRST, so a selection that could see it would
    // pick it: selection is ordered by executor id.
    let foreign = format!("exec-0-b-{suffix}");
    let beta_box = format!("exec-1-a-beta-{suffix}");
    seed_live_team_gateway(&seed, &foreign, &org_b, Some(&bravo)).await;
    seed_live_team_gateway(&seed, &beta_box, &org_a, Some(&beta)).await;
    seed_team_authorization(&seed, &beta_box, &org_a, &alpha).await;
    seed_team_authorization(&seed, &foreign, &org_a, &alpha).await;

    let (_executor_ca_dir, executor_ca_cert, executor_ca_key) = test_executor_ca();
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: request_url.clone(),
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        jwt_issuers: Some(vec!["https://platform.agentharbor.test".to_string()]),
        jwt_audiences: Some(vec!["agent-harbor-rest".to_string()]),
        platform: PlatformConfig {
            enabled: true,
            local_identity_fixtures_enabled: false,
            billing_service_url: None,
            serving_database_url: Some(request_url.clone()),
            worker_database_url: Some(worker_url),
            maintenance_database_url: Some(maintenance_url),
            org_context_signer: Some(test_support::org_context_signer_for_tests()),
            sso_secrets_kek: Some(test_sso_kek()),
            canonical_origin: None,
            front_door_origin_hosts: Vec::new(),
            marketing_root: None,
            executor_svid_ca_cert_path: Some(executor_ca_cert),
            executor_svid_ca_key_path: Some(executor_ca_key),
            executor_trust_domain: Some("executors.agentharbor.test".to_string()),
            executor_gateway_url: Some("https://gateway.agentharbor.test".to_string()),
            byo_executor_enabled: true,
            managed_executor_enabled: false,
            self_enroll_mints_per_minute: None,
            sdk_token_key: ah_rest_server::sdk_auth::SdkTokenKey::from_bytes(&[0x5du8; 32]),
            executor_credential_key: ah_local_db::ExecutorCredentialKey::from_bytes(&[0x6eu8; 32]),
            max_session_lifetime_secs: None,
            executor_svid_lifetime_secs: None,
        },
        hosted_pg_names: Some(names.clone()),
        ..Default::default()
    };
    let server = Server::new(config)
        .await
        .expect("production hosted server must accept the restricted principals");
    let bound = server.bind().await.expect("bind the production hosted server");
    let base = format!("http://{}", bound.local_addr());
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    let server_handle = tokio::spawn(async move {
        bound
            .serve_with_shutdown(async move {
                let _ = shutdown_rx.await;
            })
            .await
    });

    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("build HTTP client");
    let bearer_a = bearer_for_org(&alice, &email_a, &org_a);
    let mut observed = Vec::new();
    for (label, requested) in [
        ("requested beta box", Some(&beta_box)),
        ("requested org B's executor", Some(&foreign)),
        ("server's choice", None),
    ] {
        let mut labels = serde_json::Map::new();
        if let Some(executor) = requested {
            labels.insert(
                "agentHarbor.executorId".to_string(),
                serde_json::Value::String(executor.clone()),
            );
        }
        let task_request: ah_rest_api_contract::CreateTaskRequest =
            serde_json::from_value(serde_json::json!({
                "prompt": format!("B8d selection probe {label}"),
                "repo": {"mode": "none"},
                "runtime": {"type": "local"},
                "workspace_path": "/workspace/b8d-selection",
                "working_copy_mode": "in_place",
                "output": {"format": "text", "flavor": "native"},
                "agents": [{
                    "agent": {"software": "Codex", "version": "latest"},
                    "model": "b8d-selection-model",
                    "count": 1,
                    "settings": {}
                }],
                "taskExecutor": {"engine": "native"},
                "labels": labels,
            }))
            .expect("construct a contract-valid hosted BYO task request");
        let response = client
            .post(format!("{base}/api/v1/tasks"))
            .header("host", "agent-harbor.com")
            .header(reqwest::header::AUTHORIZATION, &bearer_a)
            .header("X-AH-Tenant", &org_a)
            .header("X-AH-Team", &alpha)
            .json(&task_request)
            .send()
            .await
            .expect("submit the hosted BYO task");
        let status = response.status().as_u16();
        let body = response.text().await.expect("read the create-task response");
        log.record(format!("{label}: {status} {body}"));
        let outcome = if status == 201 {
            let created: ah_rest_api_contract::CreateTaskResponse =
                serde_json::from_str(&body).expect("decode the create-task response");
            let mut executors = Vec::new();
            for session_id in &created.session_ids {
                let executor: Option<String> = sqlx::query_scalar(
                    "SELECT executor_id FROM hosted_executor_assignments WHERE session_id = $1",
                )
                .bind(session_id)
                .fetch_optional(&seed)
                .await
                .expect("read the hosted executor assignment");
                executors.push(executor.unwrap_or_else(|| "<unassigned>".to_string()));
            }
            format!("201 assigned={executors:?}")
        } else {
            let body: serde_json::Value =
                serde_json::from_str(&body).unwrap_or(serde_json::Value::String(body));
            format!(
                "{status} {}",
                body.get("detail")
                    .or_else(|| body.get("error"))
                    .map(ToString::to_string)
                    .unwrap_or_else(|| body.to_string())
            )
        };
        observed.push(format!("create task ({label}): {outcome}"));
    }

    for path in ["/api/v1/executors", "/api/v1/executors/summary"] {
        let response = client
            .get(format!("{base}{path}"))
            .header("host", "agent-harbor.com")
            .header(reqwest::header::AUTHORIZATION, &bearer_a)
            .header("X-AH-Tenant", &org_a)
            .header("X-AH-Team", &alpha)
            .send()
            .await
            .unwrap_or_else(|error| panic!("send GET {path}: {error}"));
        let status = response.status().as_u16();
        let body: serde_json::Value = response
            .json()
            .await
            .unwrap_or_else(|error| panic!("decode GET {path}: {error}"));
        log.record(format!("GET {path}: {status} {body}"));
        let summary = if path.ends_with("summary") {
            format!("total={}", body["total"])
        } else {
            let ids: Vec<&str> = body["items"]
                .as_array()
                .map(|items| items.iter().filter_map(|item| item["id"].as_str()).collect())
                .unwrap_or_default();
            format!("ids={ids:?}")
        };
        observed.push(format!("GET {path}: {status} {summary}"));
    }

    let observed: Vec<String> = observed
        .into_iter()
        .map(|line| {
            relabel(
                line,
                &[
                    (&foreign, "<b-box>"),
                    (&beta_box, "<a-beta-box>"),
                    (&org_a, "<org-a>"),
                    (&org_b, "<org-b>"),
                ],
            )
        })
        .collect();
    log.record(format!("observed={observed:#?}"));

    shutdown_tx.send(()).expect("signal the production server shutdown");
    server_handle
        .await
        .expect("hosted server task joins")
        .expect("production structured shutdown succeeds");
    drop(seed);
    teardown(&admin, &names).await;
    admin.close().await;
    fixture.release().await;

    assert_eq!(
        observed,
        vec![
            "create task (requested beta box): 201 assigned=[\"<a-beta-box>\"]".to_string(),
            "create task (requested org B's executor): 503 \"Requested BYO executor \
             '<b-box>' is not active for this tenant\""
                .to_string(),
            "create task (server's choice): 201 assigned=[\"<a-beta-box>\"]".to_string(),
            "GET /api/v1/executors: 200 ids=[\"<a-beta-box>\"]".to_string(),
            "GET /api/v1/executors/summary: 200 total=1".to_string(),
        ],
        "hosted BYO selection must read the team authorizations in the signed org context \
         and never select another org's executor"
    );
}

/// Seed a live issuance row of `serial` for `instance_id` into `org_id`: the
/// enrollment service's record of an executor SVID.
async fn seed_instance_svid(seed: &AnyPool, serial: &str, org_id: &str, instance_id: &str) {
    let now = chrono::Utc::now().timestamp();
    IssuedSvidStore::new(seed)
        .record_issued(&IssuedSvidRow {
            serial_hex: serial.to_string(),
            tenant: org_id.to_string(),
            team_id: None,
            owner_user_id: None,
            project: None,
            vm_id: instance_id.to_string(),
            spiffe_id: format!("spiffe://executors.agentharbor.test/ah/executor/{instance_id}"),
            issued_at: now - 1,
            expires_at: now + 3_600,
            revoked_at: None,
            session: None,
            managed: None,
        })
        .await
        .expect("record the executor's issued SVID");
}

/// Batch 11b: one cloud instance id enrolled by two organizations. An attested
/// executor id is the provider's instance id and `issued_svids` keys issuance
/// by serial alone, so both organizations hold a live SVID for the same id.
/// The gateway claims `commands` through a constant-true row policy (it serves
/// every organization and cannot sign an org context), so the organization
/// predicate lives in the claim itself: each connection, bound to the tenant
/// of the SVID it presented, claims only its own organization's command.
/// Before the claim matched `(executor_id, org_id)`, org B's connection claimed
/// org A's older command, and the dispatch tenant guard then dead-lettered it.
/// Runs on the converged catalog as the restricted gateway and delivery-worker
/// logins.
#[tokio::test(flavor = "multi_thread")]
async fn real_hosted_gateway_claims_only_the_connection_orgs_command_for_a_shared_executor_id() {
    let mut log = TestLog::new("shared-executor-id-claim");
    let admin_url = postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("hostedsharedclaim_{}", uniq());
    let url = create_test_database(&admin_url, &dbname).await;
    let admin = admin_pool(&url).await;
    let names = shared_public_names();
    // Guard the cluster-global footprint from here on: an abort after this
    // point must still release it (see `HostedFixture`).
    let mut fixture = HostedFixture::with_database(&test_log_dir(), &admin_url, &dbname, &names);

    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_key: test_support::org_context_key_for_tests(),
        hosted_migrator: test_support::hosted_migrator_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("prepare the product catalog and platform roles");
    let worker = admin_pool(&prepare_product_worker_login(&admin, &url, &names).await).await;
    let gateway = admin_pool(&prepare_executor_gateway_login(&admin, &url, &names).await).await;

    let seed = schema_pool(&url, &names).await;
    let suffix = uniq();
    let alice = create_user(&seed, &format!("shared-id-alice-{suffix}@hb.test")).await;
    let bob = create_user(&seed, &format!("shared-id-bob-{suffix}@hb.test")).await;
    let org_a = create_org(&seed, &format!("hb-shared-a-{suffix}"), &alice).await;
    let org_b = create_org(&seed, &format!("hb-shared-b-{suffix}"), &bob).await;
    let instance_id = format!("i-0shared{suffix}");
    let serial_a = format!("a11ce{suffix}");
    let serial_b = format!("b0b{suffix}");
    seed_instance_svid(&seed, &serial_a, &org_a, &instance_id).await;
    seed_instance_svid(&seed, &serial_b, &org_b, &instance_id).await;
    seed.close().await;

    // Each connection's tenant is the tenant of the SVID it presented, which
    // the gateway login resolves by serial (as `authoritative_executor_tenant`
    // does at the handshake).
    let svids = IssuedSvidStore::new(&gateway);
    let tenant_a = svids.get_by_serial(&serial_a).await.expect("look up A").expect("A").tenant;
    let tenant_b = svids.get_by_serial(&serial_b).await.expect("look up B").expect("B").tenant;

    // Org A's command is the older one, then org B's; the delivery worker
    // enqueues both, as the hosted BYO job does.
    let command_a = format!("cmd-a-{suffix}");
    let command_b = format!("cmd-b-{suffix}");
    for (command_id, org_id) in [(&command_a, &org_a), (&command_b, &org_b)] {
        CommandStore::new(&worker)
            .enqueue(&EnqueueCommand {
                command_id: command_id.clone(),
                executor_id: instance_id.clone(),
                cell_id: DEFAULT_CELL_ID.to_string(),
                shard_id: shard_id_for(org_id, "session", command_id),
                org_id: org_id.clone(),
                shard_epoch: 1,
                verb: "execute_agent".to_string(),
                payload: None,
                idempotent: false,
                priority: 0,
                expires_in_secs: Some(600),
            })
            .await
            .expect("the delivery worker enqueues the org's command");
    }

    let commands = CommandStore::new(&gateway);
    let connection_a = [OwnedExecutor::in_org(instance_id.clone(), tenant_a.clone())];
    let connection_b = [OwnedExecutor::in_org(instance_id.clone(), tenant_b.clone())];
    let render = |claimed: Option<ah_local_db::ClaimedCommand>| {
        claimed.map(|command| format!("{} of {}", command.command_id, command.org_id))
    };
    let mut observed = Vec::new();
    // Org B's gateway drains first: it must not take org A's older command.
    for attempt in ["claims", "claims again"] {
        let claimed = commands
            .claim_next_for("gateway-b", &connection_b, 60)
            .await
            .expect("the gateway login claims");
        observed.push(format!(
            "org B's connection {attempt} {:?}",
            render(claimed)
        ));
    }
    let claimed = commands
        .claim_next_for("gateway-a", &connection_a, 60)
        .await
        .expect("the gateway login claims");
    observed.push(format!("org A's connection claims {:?}", render(claimed)));
    let rows: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
        "SELECT command_id, org_id, state, claim_owner FROM commands \
         WHERE executor_id = $1 ORDER BY command_id",
    )
    .bind(&instance_id)
    .fetch_all(&worker)
    .await
    .expect("read the commands as the delivery worker");
    observed.push(format!("rows {rows:?}"));

    let observed: Vec<String> = observed
        .into_iter()
        .map(|line| {
            relabel(
                line,
                &[
                    (&command_a, "<cmd-a>"),
                    (&command_b, "<cmd-b>"),
                    (&org_a, "<org-a>"),
                    (&org_b, "<org-b>"),
                ],
            )
        })
        .collect();
    log.record(format!("observed={observed:#?}"));

    worker.close().await;
    gateway.close().await;
    teardown(&admin, &names).await;
    admin.close().await;
    fixture.release().await;

    assert_eq!(
        observed,
        vec![
            "org B's connection claims Some(\"<cmd-b> of <org-b>\")".to_string(),
            "org B's connection claims again None".to_string(),
            "org A's connection claims Some(\"<cmd-a> of <org-a>\")".to_string(),
            "rows [(\"<cmd-a>\", \"<org-a>\", \"claimed\", Some(\"gateway-a\")), \
             (\"<cmd-b>\", \"<org-b>\", \"claimed\", Some(\"gateway-b\"))]"
                .to_string(),
        ],
        "each connection must claim exactly its own organization's command; nothing is \
         dead-lettered or lost"
    );
}

/// Hosted-Tenant-Isolation Batch 11d: the executor-gateway ownership lease is
/// one row per `(cell_id, executor_id, org_id)` on the converged catalog, as
/// the restricted gateway login sees it, and a signed request sees only its
/// own organization's lease through the presence resolver.
///
/// One instance id is enrolled by org A and org B. On one gateway node both
/// claim their own lease at epoch 1 and both renew; org B's release leaves
/// org A's lease owned; org A's lease lapsing lets a second node take over
/// org A's lease alone (epoch 2) while org B's live lease refuses it. The
/// store refuses to bind a lease to an organization its SVID does not name.
/// A lease row the gateway login writes for org B but binds to org A's serial
/// (only the organization-agnostic gateway policy admits such a write) is
/// returned to neither organization by the resolver: the lease is not org A's,
/// and its SVID is not org B's. The request role cannot read the relation
/// directly, unsigned requests see nothing, and maintenance reads it only
/// with its audited setting.
#[tokio::test(flavor = "multi_thread")]
async fn real_hosted_gateway_leases_are_per_org_and_presence_returns_only_the_callers_lease() {
    let mut log = TestLog::new("per-org-gateway-lease");
    let admin_url = postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("hostedorglease_{}", uniq());
    let url = create_test_database(&admin_url, &dbname).await;
    let admin = admin_pool(&url).await;
    let names = shared_public_names();
    // Guard the cluster-global footprint from here on: an abort after this
    // point must still release it (see `HostedFixture`).
    let mut fixture = HostedFixture::with_database(&test_log_dir(), &admin_url, &dbname, &names);

    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_key: test_support::org_context_key_for_tests(),
        hosted_migrator: test_support::hosted_migrator_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("prepare the product catalog and platform roles");
    let gateway = admin_pool(&prepare_executor_gateway_login(&admin, &url, &names).await).await;
    let raw_request =
        admin_pool(&test_support::prepare_request_login(&admin, &url, &names).await).await;
    let signer = test_support::org_context_signer_for_names(&names);

    let seed = schema_pool(&url, &names).await;
    let suffix = uniq();
    let alice = create_user(&seed, &format!("lease-alice-{suffix}@hb.test")).await;
    let bob = create_user(&seed, &format!("lease-bob-{suffix}@hb.test")).await;
    let org_a = create_org(&seed, &format!("hb-lease-a-{suffix}"), &alice).await;
    let org_b = create_org(&seed, &format!("hb-lease-b-{suffix}"), &bob).await;
    let shared = format!("i-0lease{suffix}");
    let stray = format!("i-0stray{suffix}");
    let serial_a = format!("a11ce{suffix}");
    let serial_b = format!("b0b{suffix}");
    let serial_stray_a = format!("5a{suffix}");
    seed_instance_svid(&seed, &serial_a, &org_a, &shared).await;
    seed_instance_svid(&seed, &serial_b, &org_b, &shared).await;
    seed_instance_svid(&seed, &serial_stray_a, &org_a, &stray).await;
    seed.close().await;
    for node in ["gw-1", "gw-2"] {
        ServerNodeStore::new(&gateway)
            .register(node, "lease-test", &format!("internal-{node}"))
            .await
            .expect("the gateway login registers its node");
    }

    let leases = ExecutorGatewayStore::new(&gateway);
    let mut observed = Vec::new();
    let claim_a = leases
        .claim_authorized(DEFAULT_CELL_ID, &shared, &org_a, "gw-1", 300, &serial_a)
        .await
        .expect("org A's lease");
    let claim_b = leases
        .claim_authorized(DEFAULT_CELL_ID, &shared, &org_b, "gw-1", 300, &serial_b)
        .await
        .expect("org B's lease");
    observed.push(format!(
        "claims A={:?} B={:?}",
        (claim_a.claimed, claim_a.epoch),
        (claim_b.claimed, claim_b.epoch)
    ));
    observed.push(format!(
        "renew A@1={} B@1={}",
        leases
            .renew(DEFAULT_CELL_ID, &shared, &org_a, "gw-1", 1, 300)
            .await
            .expect("renew A"),
        leases
            .renew(DEFAULT_CELL_ID, &shared, &org_b, "gw-1", 1, 300)
            .await
            .expect("renew B")
    ));
    let forged = leases
        .claim_authorized(DEFAULT_CELL_ID, &shared, &org_b, "gw-2", 300, &serial_a)
        .await;
    observed.push(format!(
        "bind org B's lease to org A's SVID: {}",
        match forged {
            Err(ah_local_db::GatewayError::SvidNotForLease { .. }) => "refused".to_string(),
            other => format!("{other:?}"),
        }
    ));

    // The presence resolver, per signed organization and unsigned.
    sqlx::query(
        "INSERT INTO executor_gateways (cell_id, executor_id, org_id, owner_node, epoch, \
           lease_deadline, svid_serial) \
         VALUES ($1, $2, $3, 'gw-1', 1, '2100-01-01T00:00:00.000Z', $4)",
    )
    .bind(DEFAULT_CELL_ID)
    .bind(&stray)
    .bind(&org_b)
    .bind(&serial_stray_a)
    .execute(&gateway)
    .await
    .expect("the gateway login writes a lease of org B bound to org A's serial");
    let presence_sql = format!(
        "SELECT executor_id || '@' || org_id FROM {}() ORDER BY 1",
        ah_local_db::HOSTED_EXECUTOR_GATEWAY_PRESENCE_FUNCTION
    );
    for (label, org) in [("A", Some(&org_a)), ("B", Some(&org_b)), ("unsigned", None)] {
        let mut tx = match org {
            Some(org) => ah_platform_api::security::begin_org_tx(&raw_request, &signer, org)
                .await
                .expect("a signed organization transaction"),
            None => raw_request.begin().await.expect("an unsigned transaction"),
        };
        let seen: Vec<String> = sqlx::query_scalar(&presence_sql)
            .fetch_all(&mut *tx)
            .await
            .expect("read the presence resolver");
        let direct = sqlx::query("SELECT 1 FROM executor_gateways").execute(&mut *tx).await;
        tx.rollback().await.expect("end the read");
        observed.push(format!(
            "presence for {label}: {seen:?}; direct read: {}",
            match direct {
                Ok(_) => "allowed".to_string(),
                Err(error) if error.to_string().contains("permission denied") => {
                    "permission denied".to_string()
                }
                Err(error) => error.to_string(),
            }
        ));
    }

    // Org B releases; org A's lease lapses and another node takes it over.
    observed.push(format!(
        "release B@1={}",
        leases
            .release(DEFAULT_CELL_ID, &shared, &org_b, "gw-1", 1)
            .await
            .expect("release B")
    ));
    let claim_b = leases
        .claim_authorized(DEFAULT_CELL_ID, &shared, &org_b, "gw-1", 300, &serial_b)
        .await
        .expect("org B reconnects");
    leases
        .set_deadline_for_test(DEFAULT_CELL_ID, &shared, &org_a, -10)
        .await
        .expect("org A's gateway dies");
    let takeover_a = leases
        .claim_authorized(DEFAULT_CELL_ID, &shared, &org_a, "gw-2", 300, &serial_a)
        .await
        .expect("a peer claims org A's lapsed lease");
    let takeover_b = leases
        .claim_authorized(DEFAULT_CELL_ID, &shared, &org_b, "gw-2", 300, &serial_b)
        .await
        .expect("a peer tries org B's live lease");
    observed.push(format!(
        "B back at epoch {}; peer takes A={:?} B={:?}",
        claim_b.epoch,
        (takeover_a.claimed, takeover_a.epoch, takeover_a.owner_node),
        (takeover_b.claimed, takeover_b.epoch, takeover_b.owner_node)
    ));
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT executor_id || '@' || org_id || ':' || COALESCE(owner_node, '-') || ':' || epoch \
         FROM executor_gateways ORDER BY 1",
    )
    .fetch_all(&admin)
    .await
    .expect("read every lease as the superuser");
    let mut rows: Vec<String> = rows
        .into_iter()
        .map(|row| {
            relabel(
                row,
                &[
                    (&shared, "<shared>"),
                    (&stray, "<stray>"),
                    (&org_a, "<org-a>"),
                    (&org_b, "<org-b>"),
                ],
            )
        })
        .collect();
    rows.sort();
    observed.push(format!("leases {rows:?}"));

    // Maintenance reads the relation only with its audited setting.
    let maintenance_login = test_support::prepare_maintenance_login(&admin, &url, &names).await;
    let maintenance = admin_pool(&maintenance_login).await;
    let mut tx = maintenance.begin().await.expect("a maintenance transaction");
    let closed: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM executor_gateways")
        .fetch_one(&mut *tx)
        .await
        .expect("maintenance reads without the setting");
    sqlx::query("SELECT set_config('ah.maintenance', 'on', true)")
        .execute(&mut *tx)
        .await
        .expect("enable the audited maintenance context");
    let gated: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM executor_gateways")
        .fetch_one(&mut *tx)
        .await
        .expect("maintenance reads with the setting");
    tx.rollback().await.expect("end the maintenance read");
    observed.push(format!("maintenance closed={closed} gated={gated}"));

    let observed: Vec<String> = observed
        .into_iter()
        .map(|line| {
            relabel(
                line,
                &[
                    (&shared, "<shared>"),
                    (&stray, "<stray>"),
                    (&org_a, "<org-a>"),
                    (&org_b, "<org-b>"),
                ],
            )
        })
        .collect();
    log.record(format!("observed={observed:#?}"));

    maintenance.close().await;
    raw_request.close().await;
    gateway.close().await;
    teardown(&admin, &names).await;
    admin.close().await;
    fixture.release().await;

    assert_eq!(
        observed,
        vec![
            "claims A=(true, 1) B=(true, 1)".to_string(),
            "renew A@1=true B@1=true".to_string(),
            "bind org B's lease to org A's SVID: refused".to_string(),
            "presence for A: [\"<shared>@<org-a>\"]; direct read: permission denied".to_string(),
            "presence for B: [\"<shared>@<org-b>\"]; direct read: permission denied".to_string(),
            "presence for unsigned: []; direct read: permission denied".to_string(),
            "release B@1=true".to_string(),
            "B back at epoch 2; peer takes A=(true, 2, Some(\"gw-2\")) \
             B=(false, 2, Some(\"gw-1\"))"
                .to_string(),
            "leases [\"<shared>@<org-a>:gw-2:2\", \"<shared>@<org-b>:gw-1:2\", \
             \"<stray>@<org-b>:gw-1:1\"]"
                .to_string(),
            "maintenance closed=0 gated=3".to_string(),
        ],
        "each organization's lease on one executor id must be its own, and the presence \
         resolver must return a lease only to its own organization through its own SVID"
    );
}

/// `org_id`'s view of `executor_id`'s inventory, read the way hosted placement
/// reads it: in that organization's signed transaction on the request login.
async fn signed_inventory(
    raw_request: &AnyPool,
    signer: &ah_platform_api::security::OrgContextSigner,
    org_id: &str,
    executor_id: &str,
) -> Result<Vec<String>, String> {
    let mut tx = ah_platform_api::security::begin_org_tx(raw_request, signer, org_id)
        .await
        .expect("begin a signed org transaction on the request login");
    let features = ah_local_db::ExecutorFeaturesStore::list_for_executor_on(&mut tx, executor_id)
        .await
        .map(|features| {
            features.into_iter().map(|feature| feature.name.as_str().to_string()).collect()
        })
        .map_err(|error| error.to_string());
    tx.rollback().await.expect("end the signed read");
    features
}

/// Batch 11b: an instance id re-enrolled into another organization while the
/// first organization's inventory rows still exist (its gateway crashed before
/// the disconnect clear). The inventory key includes the organization, so the
/// new organization's `Hello` write, as the gateway login, succeeds — it used
/// to collide on the `(executor_id, feature_name)` key until the old rows were
/// cleared — the old organization's rows are untouched, and each
/// organization's signed context sees only its own inventory. Runs on the
/// converged catalog as the restricted gateway and request logins.
#[tokio::test(flavor = "multi_thread")]
async fn real_hosted_executor_inventory_survives_reenrolment_into_another_org() {
    let mut log = TestLog::new("inventory-reenrolment");
    let admin_url = postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("hostedreenrol_{}", uniq());
    let url = create_test_database(&admin_url, &dbname).await;
    let admin = admin_pool(&url).await;
    let names = shared_public_names();
    // Guard the cluster-global footprint from here on: an abort after this
    // point must still release it (see `HostedFixture`).
    let mut fixture = HostedFixture::with_database(&test_log_dir(), &admin_url, &dbname, &names);

    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_key: test_support::org_context_key_for_tests(),
        hosted_migrator: test_support::hosted_migrator_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("prepare the product catalog and platform roles");
    let raw_request =
        admin_pool(&test_support::prepare_request_login(&admin, &url, &names).await).await;
    let gateway = admin_pool(&prepare_executor_gateway_login(&admin, &url, &names).await).await;
    let signer = test_support::org_context_signer_for_names(&names);

    let seed = schema_pool(&url, &names).await;
    let suffix = uniq();
    let alice = create_user(&seed, &format!("reenrol-alice-{suffix}@hb.test")).await;
    let bob = create_user(&seed, &format!("reenrol-bob-{suffix}@hb.test")).await;
    let org_a = create_org(&seed, &format!("hb-reenrol-a-{suffix}"), &alice).await;
    let org_b = create_org(&seed, &format!("hb-reenrol-b-{suffix}"), &bob).await;
    seed.close().await;
    let instance_id = format!("i-0reenrol{suffix}");

    let mut observed = vec![format!(
        "org A's gateway writes: {}",
        write_executor_inventory(&gateway, &instance_id, &org_a, &["os.linux", "vm.kvm"]).await
    )];
    // The gateway crashes: org A's rows are never cleared. The same instance
    // id is re-enrolled into org B, whose gateway writes on `Hello` and later
    // re-announces a changed set.
    observed.push(format!(
        "org B's gateway writes: {}",
        write_executor_inventory(&gateway, &instance_id, &org_b, &["os.linux", "gpu.metal"]).await
    ));
    observed.push(format!(
        "org B re-announces: {}",
        write_executor_inventory(&gateway, &instance_id, &org_b, &["os.linux"]).await
    ));
    observed.push(format!(
        "signed A sees {:?}",
        signed_inventory(&raw_request, &signer, &org_a, &instance_id).await
    ));
    observed.push(format!(
        "signed B sees {:?}",
        signed_inventory(&raw_request, &signer, &org_b, &instance_id).await
    ));
    // Org B's connection closes: its clear leaves org A's rows alone.
    let cleared = ah_local_db::ExecutorFeaturesStore::new(&gateway)
        .clear_for_executor_of_org(&instance_id, &org_b)
        .await
        .map_err(|error| error.to_string());
    observed.push(format!("org B clears: {cleared:?}"));
    observed.push(format!(
        "signed A sees {:?}",
        signed_inventory(&raw_request, &signer, &org_a, &instance_id).await
    ));
    observed.push(format!(
        "signed B sees {:?}",
        signed_inventory(&raw_request, &signer, &org_b, &instance_id).await
    ));
    let stored: Vec<(String, String)> = sqlx::query_as(
        "SELECT CAST(org_id AS TEXT), feature_name FROM executor_features \
         WHERE executor_id = $1 ORDER BY 1, 2",
    )
    .bind(&instance_id)
    .fetch_all(&admin)
    .await
    .expect("read every stored inventory row as the superuser");
    observed.push(format!("stored {stored:?}"));

    let observed: Vec<String> = observed
        .into_iter()
        .map(|line| relabel(line, &[(&org_a, "<org-a>"), (&org_b, "<org-b>")]))
        .collect();
    log.record(format!("observed={observed:#?}"));

    raw_request.close().await;
    gateway.close().await;
    teardown(&admin, &names).await;
    admin.close().await;
    fixture.release().await;

    assert_eq!(
        observed,
        vec![
            "org A's gateway writes: ok".to_string(),
            "org B's gateway writes: ok".to_string(),
            "org B re-announces: ok".to_string(),
            "signed A sees Ok([\"os.linux\", \"vm.kvm\"])".to_string(),
            "signed B sees Ok([\"os.linux\"])".to_string(),
            "org B clears: Ok(())".to_string(),
            "signed A sees Ok([\"os.linux\", \"vm.kvm\"])".to_string(),
            "signed B sees Ok([])".to_string(),
            "stored [(\"<org-a>\", \"os.linux\"), (\"<org-a>\", \"vm.kvm\")]".to_string(),
        ],
        "a re-enrolled instance id's inventory must be written beside the old organization's \
         rows without touching them, and each organization must see only its own"
    );
}

/// Hosted-Tenant-Isolation M6 (Batch 11c): every executor inventory endpoint
/// answers for the calling organization's executors, read in that
/// organization's signed transaction on the restricted request login.
///
/// Org A and org B each hold an executor under the same attested instance id,
/// with different inventories, plus one executor of their own. Before this
/// batch every endpoint below read the bare request pool, where forced row
/// security shows no row: each answered empty or 404 for the caller's own
/// executors (failing closed). Now each answers the caller's own inventory and
/// never the other organization's, not even for the shared id.
#[tokio::test(flavor = "multi_thread")]
async fn hosted_executor_inventory_endpoints_read_in_the_signed_org_context() {
    let mut log = TestLog::new("executor-inventory-signed-org-context");
    let admin_url = postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("hostedinv_{}", uniq());
    let url = create_test_database(&admin_url, &dbname).await;
    let admin = admin_pool(&url).await;
    let names = shared_public_names();
    // Guard the cluster-global footprint from here on: an abort after this
    // point must still release it (see `HostedFixture`).
    let mut fixture = HostedFixture::with_database(&test_log_dir(), &admin_url, &dbname, &names);

    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_key: test_support::org_context_key_for_tests(),
        hosted_migrator: test_support::hosted_migrator_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("prepare the product catalog and platform roles");
    let request_url = test_support::prepare_request_login(&admin, &url, &names).await;
    let maintenance_url = test_support::prepare_maintenance_login(&admin, &url, &names).await;
    let worker_url = prepare_product_worker_login(&admin, &url, &names).await;
    let raw_request = admin_pool(&request_url).await;
    let gateway = admin_pool(&prepare_executor_gateway_login(&admin, &url, &names).await).await;

    let seed = schema_pool(&url, &names).await;
    let suffix = uniq();
    let email_a = format!("inv-alice-{suffix}@hb.test");
    let email_b = format!("inv-bob-{suffix}@hb.test");
    let alice = create_user(&seed, &email_a).await;
    let bob = create_user(&seed, &email_b).await;
    let org_a = create_org(&seed, &format!("hb-inv-a-{suffix}"), &alice).await;
    let org_b = create_org(&seed, &format!("hb-inv-b-{suffix}"), &bob).await;
    drop(seed);

    // The same attested instance id is enrolled in both orgs, with different
    // inventories; each org also has an executor of its own.
    let shared = format!("i-0shared{suffix}");
    let only_a = format!("exec-a-{suffix}");
    let only_b = format!("exec-b-{suffix}");
    let mut observed = Vec::new();
    for (executor, org, features) in [
        (&shared, &org_a, vec!["os.linux", "vm.kvm"]),
        (&only_a, &org_a, vec!["os.linux"]),
        (&shared, &org_b, vec!["os.windows"]),
        (&only_b, &org_b, vec!["os.linux", "gpu.metal"]),
    ] {
        let outcome = write_executor_inventory(&gateway, executor, org, &features).await;
        observed.push(format!("gateway writes {executor} for {org}: {outcome}"));
    }

    let (_executor_ca_dir, executor_ca_cert, executor_ca_key) = test_executor_ca();
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: request_url.clone(),
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        jwt_issuers: Some(vec!["https://platform.agentharbor.test".to_string()]),
        jwt_audiences: Some(vec!["agent-harbor-rest".to_string()]),
        platform: PlatformConfig {
            enabled: true,
            local_identity_fixtures_enabled: false,
            billing_service_url: None,
            serving_database_url: Some(request_url.clone()),
            worker_database_url: Some(worker_url),
            maintenance_database_url: Some(maintenance_url),
            org_context_signer: Some(test_support::org_context_signer_for_tests()),
            sso_secrets_kek: Some(test_sso_kek()),
            canonical_origin: None,
            front_door_origin_hosts: Vec::new(),
            marketing_root: None,
            executor_svid_ca_cert_path: Some(executor_ca_cert),
            executor_svid_ca_key_path: Some(executor_ca_key),
            executor_trust_domain: Some("executors.agentharbor.test".to_string()),
            executor_gateway_url: Some("https://gateway.agentharbor.test".to_string()),
            byo_executor_enabled: true,
            managed_executor_enabled: false,
            self_enroll_mints_per_minute: None,
            sdk_token_key: ah_rest_server::sdk_auth::SdkTokenKey::from_bytes(&[0x5du8; 32]),
            executor_credential_key: ah_local_db::ExecutorCredentialKey::from_bytes(&[0x6eu8; 32]),
            max_session_lifetime_secs: None,
            executor_svid_lifetime_secs: None,
        },
        hosted_pg_names: Some(names.clone()),
        ..Default::default()
    };
    let server = Server::new(config)
        .await
        .expect("production hosted server must accept the restricted principals");
    let bound = server.bind().await.expect("bind the production hosted server");
    let base = format!("http://{}", bound.local_addr());
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    let server_handle = tokio::spawn(async move {
        bound
            .serve_with_shutdown(async move {
                let _ = shutdown_rx.await;
            })
            .await
    });

    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("build HTTP client");
    let bearer_a = bearer_for_org(&alice, &email_a, &org_a);
    let bearer_b = bearer_for_org(&bob, &email_b, &org_b);
    // "<status> <the part of the body that answers the question>".
    let call = |bearer: String, org: String, method: reqwest::Method, path: String| {
        let client = client.clone();
        let base = base.clone();
        async move {
            let response = client
                .request(method, format!("{base}/api/v1{path}"))
                .header("host", "agent-harbor.com")
                .header(reqwest::header::AUTHORIZATION, &bearer)
                .header("X-AH-Tenant", &org)
                .send()
                .await
                .expect("send the inventory request");
            let status = response.status().as_u16();
            let text = response.text().await.expect("read the inventory response");
            let body: serde_json::Value =
                serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text));
            let answer = if let Some(executors) = body.get("executors") {
                executors.to_string()
            } else if let Some(features) = body.get("features") {
                let names: Vec<&str> = features
                    .as_array()
                    .map(|features| {
                        features.iter().filter_map(|feature| feature["name"].as_str()).collect()
                    })
                    .unwrap_or_default();
                format!("features={names:?}")
            } else if body.get("dispatched").is_some() {
                format!("known={}", body["known"])
            } else {
                body.get("error").map(ToString::to_string).unwrap_or_else(|| body.to_string())
            };
            format!("{status} {answer}")
        }
    };

    for (who, bearer, org, other_only) in [
        ("A", &bearer_a, &org_a, &only_b),
        ("B", &bearer_b, &org_b, &only_a),
    ] {
        for (label, method, path) in [
            (
                "list known",
                reqwest::Method::GET,
                "/executors?features=".to_string(),
            ),
            (
                "list os.linux",
                reqwest::Method::GET,
                "/executors?features=os.linux".to_string(),
            ),
            (
                "list os.windows",
                reqwest::Method::GET,
                "/executors?features=os.windows".to_string(),
            ),
            (
                "detail shared",
                reqwest::Method::GET,
                format!("/executors/{shared}"),
            ),
            (
                "detail other org's",
                reqwest::Method::GET,
                format!("/executors/{other_only}"),
            ),
            (
                "features shared",
                reqwest::Method::GET,
                format!("/executors/{shared}/features"),
            ),
            (
                "features other org's",
                reqwest::Method::GET,
                format!("/executors/{other_only}/features"),
            ),
            (
                "by-name os.linux",
                reqwest::Method::GET,
                "/executor-features/by-name/os.linux".to_string(),
            ),
            (
                "by-name os.windows",
                reqwest::Method::GET,
                "/executor-features/by-name/os.windows".to_string(),
            ),
            (
                "reannounce shared",
                reqwest::Method::POST,
                format!("/executors/{shared}/features/reannounce"),
            ),
            (
                "reannounce other org's",
                reqwest::Method::POST,
                format!("/executors/{other_only}/features/reannounce"),
            ),
        ] {
            let outcome = call(bearer.clone(), org.clone(), method, path).await;
            observed.push(format!("{who} {label}: {outcome}"));
        }
    }

    // The request login with no org context sees no inventory at all.
    let unsigned = ah_local_db::ExecutorFeaturesStore::new(&raw_request)
        .list_known_executors()
        .await
        .map_err(|error| error.to_string());
    observed.push(format!("unsigned list known: {unsigned:?}"));

    let observed: Vec<String> = observed
        .into_iter()
        .map(|line| {
            relabel(
                line,
                &[
                    (&shared, "<shared>"),
                    (&only_a, "<a-only>"),
                    (&only_b, "<b-only>"),
                    (&org_a, "<org-a>"),
                    (&org_b, "<org-b>"),
                ],
            )
        })
        .collect();
    log.record(format!("observed={observed:#?}"));

    shutdown_tx.send(()).expect("signal the production server shutdown");
    server_handle
        .await
        .expect("hosted server task joins")
        .expect("production structured shutdown succeeds");
    raw_request.close().await;
    gateway.close().await;
    teardown(&admin, &names).await;
    admin.close().await;
    fixture.release().await;

    let mut expected = vec![
        "gateway writes <shared> for <org-a>: ok".to_string(),
        "gateway writes <a-only> for <org-a>: ok".to_string(),
        "gateway writes <shared> for <org-b>: ok".to_string(),
        "gateway writes <b-only> for <org-b>: ok".to_string(),
    ];
    for line in [
        "A list known: 200 [\"<a-only>\",\"<shared>\"]",
        "A list os.linux: 200 [\"<a-only>\",\"<shared>\"]",
        "A list os.windows: 200 []",
        "A detail shared: 200 features=[\"os.linux\", \"vm.kvm\"]",
        "A detail other org's: 404 \"executor_not_found\"",
        "A features shared: 200 features=[\"os.linux\", \"vm.kvm\"]",
        "A features other org's: 200 features=[]",
        "A by-name os.linux: 200 [\"<a-only>\",\"<shared>\"]",
        "A by-name os.windows: 200 []",
        "A reannounce shared: 202 known=true",
        "A reannounce other org's: 202 known=false",
        "B list known: 200 [\"<b-only>\",\"<shared>\"]",
        "B list os.linux: 200 [\"<b-only>\"]",
        "B list os.windows: 200 [\"<shared>\"]",
        "B detail shared: 200 features=[\"os.windows\"]",
        "B detail other org's: 404 \"executor_not_found\"",
        "B features shared: 200 features=[\"os.windows\"]",
        "B features other org's: 200 features=[]",
        "B by-name os.linux: 200 [\"<b-only>\"]",
        "B by-name os.windows: 200 [\"<shared>\"]",
        "B reannounce shared: 202 known=true",
        "B reannounce other org's: 202 known=false",
    ] {
        expected.push(line.to_string());
    }
    expected.push("unsigned list known: Ok([])".to_string());
    assert_eq!(
        observed, expected,
        "each inventory endpoint must answer the caller's own org and never the other org's \
         executor under the same id"
    );
}

/// Signs every `Database::begin_tenant_tx` of a test `Database` with the
/// platform org-context signer, exactly as the hosted server's request
/// database does.
#[derive(Debug)]
struct SignedOrgContext {
    signer: ah_platform_api::security::OrgContextSigner,
}

#[async_trait::async_trait]
impl ah_local_db::TenantTransactionContext for SignedOrgContext {
    async fn establish(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Any>,
        org_id: &str,
    ) -> Result<(), sqlx::Error> {
        ah_platform_api::security::set_org_context(tx, &self.signer, org_id).await
    }
}

/// An install lookup the signed evaluation never consults: the caller resolves
/// the install before it opens the transaction.
struct UnusedInstallLookup;

#[async_trait::async_trait]
impl ah_ampa_placement::InstallChannelLookup for UnusedInstallLookup {
    async fn lookup_channel_type(
        &self,
        _install_id: i64,
    ) -> Result<Option<String>, ah_ampa_placement::InstallPlacementError> {
        Ok(None)
    }
}

/// Hosted-Tenant-Isolation M6 (Batch 11c): the other executor inventory
/// readers stay within one organization when two organizations hold an
/// executor under the same attested instance id.
///
/// * The org-qualified store functions, read the way the executor gateway reads
///   them (through its organization-agnostic inventory policy), list and hash
///   one organization's inventory only. A heartbeat health diff (Executor-Enrollment
///   M8.e, Batch 11d) updates the diff's own organization's rows only, through
///   the gateway login's UPDATE of the health columns, which covers no other
///   column; the request role cannot update the inventory at all.
/// * The chat-install placement evaluation and the cross-agent directory's
///   capability snapshot, read in the organization's signed transaction on the
///   restricted request login, see that organization's executors only. On the
///   bare request pool the placement evaluation sees none (fail closed).
#[tokio::test(flavor = "multi_thread")]
async fn hosted_inventory_readers_stay_within_one_org_under_a_shared_executor_id() {
    let mut log = TestLog::new("inventory-readers-one-org");
    let admin_url = postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("hostedinvread_{}", uniq());
    let url = create_test_database(&admin_url, &dbname).await;
    let admin = admin_pool(&url).await;
    let names = shared_public_names();
    // Guard the cluster-global footprint from here on: an abort after this
    // point must still release it (see `HostedFixture`).
    let mut fixture = HostedFixture::with_database(&test_log_dir(), &admin_url, &dbname, &names);

    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_key: test_support::org_context_key_for_tests(),
        hosted_migrator: test_support::hosted_migrator_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("prepare the product catalog and platform roles");
    let request_url = test_support::prepare_request_login(&admin, &url, &names).await;
    let raw_request = admin_pool(&request_url).await;
    let request_db = Arc::new(
        Database::connect_existing_postgres(&request_url, &PoolConfig::default())
            .await
            .expect("connect as the prepared request login")
            .with_tenant_transaction_context(Arc::new(SignedOrgContext {
                signer: test_support::org_context_signer_for_names(&names),
            })),
    );
    let gateway = admin_pool(&prepare_executor_gateway_login(&admin, &url, &names).await).await;

    let seed = schema_pool(&url, &names).await;
    let suffix = uniq();
    let alice = create_user(&seed, &format!("invread-alice-{suffix}@hb.test")).await;
    let bob = create_user(&seed, &format!("invread-bob-{suffix}@hb.test")).await;
    let org_a = create_org(&seed, &format!("hb-invread-a-{suffix}"), &alice).await;
    let org_b = create_org(&seed, &format!("hb-invread-b-{suffix}"), &bob).await;
    let shared = format!("i-0shared{suffix}");
    let only_a = format!("exec-a-{suffix}");
    let only_b = format!("exec-b-{suffix}");
    let mut observed = Vec::new();
    for (executor, org, features) in [
        (&shared, &org_a, vec!["os.linux", "vm.kvm"]),
        (&only_a, &org_a, vec!["os.linux"]),
        (&shared, &org_b, vec!["os.windows"]),
        (&only_b, &org_b, vec!["os.linux"]),
    ] {
        let outcome = write_executor_inventory(&gateway, executor, org, &features).await;
        observed.push(format!("gateway writes {executor} for {org}: {outcome}"));
    }

    // Each org's shared executor runs one session (the cross-agent directory
    // only lists an executor with a running session).
    let mut session_fixtures = Vec::new();
    for (org, owner, label) in [(&org_a, &alice, "a"), (&org_b, &bob, "b")] {
        let team = create_team(
            &seed,
            org,
            owner,
            &uuid::Uuid::new_v4().to_string(),
            &format!("invread-{label}"),
            &format!("invread-{label}-{suffix}"),
            "active",
        )
        .await;
        let session_id = format!("sess-{label}-{suffix}");
        let task_id = seed_team_session_with_id(&seed, org, &team, &session_id, label).await;
        sqlx::query(
            "INSERT INTO hosted_executor_assignments (session_id, org_id, executor_id, \
               executor_session_id, command_id, request_payload, status, assigned_at, \
               updated_at) \
             VALUES ($1, $2, $3, $1, $4, '{}', 'running', 'now', 'now')",
        )
        .bind(&session_id)
        .bind(org.as_str())
        .bind(&shared)
        .bind(format!("cmd-{label}-{suffix}"))
        .execute(&seed)
        .await
        .expect("seed the org's executor assignment");
        session_fixtures.push((session_id, task_id));
    }

    // The executor gateway's view: its inventory policy is
    // organization-agnostic, so the organization predicate is the boundary.
    let store = ah_local_db::ExecutorFeaturesStore::new(&gateway);
    for org in [&org_a, &org_b] {
        let listed = store
            .list_for_executor_of_org(&shared, org)
            .await
            .map(|features| {
                features
                    .iter()
                    .map(|feature| feature.name.as_str().to_string())
                    .collect::<Vec<_>>()
            })
            .map_err(|error| error.to_string());
        let hash = store.get_feature_set_hash_of_org(&shared, org).await.map_err(|e| e.to_string());
        let own = store
            .list_for_executor_of_org(&shared, org)
            .await
            .map(|features| ah_domain_types::executor_features::feature_set_hash(&features))
            .map_err(|error| error.to_string());
        observed.push(format!(
            "gateway lists {org}'s shared executor: {listed:?}; its hash is its own \
             inventory's: {}",
            hash.map(|hash| hash == own.ok()).unwrap_or(false)
        ));
    }
    let hash_a = store.get_feature_set_hash_of_org(&shared, &org_a).await.ok().flatten();
    let hash_b = store.get_feature_set_hash_of_org(&shared, &org_b).await.ok().flatten();
    observed.push(format!("the two orgs' hashes differ: {}", hash_a != hash_b));
    let diff = ah_domain_types::executor_features::FeatureHealthDiff::new().with_change(
        ah_domain_types::executor_features::FeatureName::new("vm.kvm").expect("feature name"),
        ah_domain_types::executor_features::FeatureHealth::Degraded {
            reason: "org A's kvm".to_string(),
        },
    );
    let applied = store.apply_health_diff_of_org(&shared, &org_a, &diff).await.map_err(|error| {
        let text = error.to_string();
        if text.contains("permission denied for table executor_features") {
            "permission denied".to_string()
        } else {
            text
        }
    });
    observed.push(format!("gateway applies org A's health diff: {applied:?}"));
    // Executor-Enrollment M8.e: the gateway login updates the health columns
    // of the diff's own organization only, and no other column; the request
    // role updates none, even in its own organization's signed transaction.
    let health_of = |features: Vec<ah_domain_types::executor_features::FeatureDescriptor>| {
        features
            .into_iter()
            .map(|feature| {
                format!(
                    "{}={}",
                    feature.name.as_str(),
                    match feature.health {
                        ah_domain_types::executor_features::FeatureHealth::Available => "available",
                        _ => "not-available",
                    }
                )
            })
            .collect::<Vec<_>>()
    };
    for org in [&org_a, &org_b] {
        let listed = store
            .list_for_executor_of_org(&shared, org)
            .await
            .map(health_of)
            .map_err(|error| error.to_string());
        observed.push(format!("after the diff {org} holds {listed:?}"));
    }
    let denied = |result: Result<sqlx::any::AnyQueryResult, sqlx::Error>| match result {
        Ok(done) => format!("ok:{}", done.rows_affected()),
        Err(error) if error.to_string().contains("permission denied") => {
            "permission denied".to_string()
        }
        Err(error) => error.to_string(),
    };
    let mut gateway_tx = gateway.begin().await.expect("a gateway transaction");
    let other_column = sqlx::query(
        "UPDATE executor_features SET feature_version = '9.9.9' WHERE executor_id = $1",
    )
    .bind(&shared)
    .execute(&mut *gateway_tx)
    .await;
    gateway_tx.rollback().await.expect("roll back the gateway probe");
    observed.push(format!(
        "gateway updates another column: {}",
        denied(other_column)
    ));
    let mut signed_a = request_db.begin_tenant_tx(&org_a).await.expect("signed org transaction");
    let request_update = sqlx::query(
        "UPDATE executor_features SET health = 'unavailable', health_detail = 'forged', \
           updated_at = 'now' WHERE executor_id = $1",
    )
    .bind(&shared)
    .execute(&mut *signed_a)
    .await;
    drop(signed_a);
    observed.push(format!(
        "request role updates its own org's health: {}",
        denied(request_update)
    ));

    // The chat-install placement evaluation, in each org's signed transaction
    // and on the bare request pool.
    let service = ah_ampa_placement::InstallPlacementService::new(
        ah_ampa_placement::ManifestStore::new(),
        Arc::new(UnusedInstallLookup),
        request_db.pool(),
    );
    let resolved = ah_ampa_placement::ResolvedFeatures {
        channel_type: "b11c-test".to_string(),
        manifest_registered: true,
        required_features: vec![
            serde_json::from_value(serde_json::json!({ "feature": "os.linux" }))
                .expect("decode the os.linux requirement"),
        ],
        capabilities: None,
    };
    let render = |placement: Result<ah_ampa_placement::InstallPlacement, String>| match placement {
        Ok(placement) => format!(
            "candidates={:?} report={:?}",
            placement.candidates.iter().map(|c| c.executor_id.clone()).collect::<Vec<_>>(),
            placement
                .unmet_report
                .executors
                .iter()
                .map(|report| (report.executor_id.clone(), report.unmet.len()))
                .collect::<Vec<_>>()
        ),
        Err(error) => format!("error: {error}"),
    };
    for (label, org) in [("A", &org_a), ("B", &org_b)] {
        let mut tx = request_db.begin_tenant_tx(org).await.expect("signed org transaction");
        let placement = service
            .evaluate_resolved_on(&mut tx, 1, resolved.clone())
            .await
            .map_err(|error| error.to_string());
        tx.commit().await.expect("end the signed read");
        observed.push(format!(
            "install placement for {label}: {}",
            render(placement)
        ));
    }
    let mut unsigned = raw_request.acquire().await.expect("a bare request connection");
    let placement = service
        .evaluate_resolved_on(&mut unsigned, 1, resolved.clone())
        .await
        .map_err(|error| error.to_string());
    drop(unsigned);
    observed.push(format!("install placement unsigned: {}", render(placement)));

    // The cross-agent directory's capability snapshot for each org.
    for (label, org) in [("A", &org_a), ("B", &org_b)] {
        let sources = ah_rest_server::cross_agent_directory::LiveDirectorySources::new(
            Arc::new(ah_rest_server::models::InMemorySessionStore::new()),
            request_db.clone(),
            org.as_str(),
            false,
            None,
        );
        use ah_rest_server::cross_agent_directory::DirectorySources as _;
        let agents: Vec<(String, String, Vec<String>, bool)> = sources
            .capability_agents()
            .await
            .into_iter()
            .map(|agent| {
                (
                    agent.session_id,
                    agent.display_name,
                    agent.features.iter().map(|f| f.name.as_str().to_string()).collect(),
                    agent.reachable,
                )
            })
            .collect();
        observed.push(format!(
            "directory capability agents for {label}: {agents:?}"
        ));
    }

    let (session_a, _) = session_fixtures[0].clone();
    let (session_b, _) = session_fixtures[1].clone();
    let observed: Vec<String> = observed
        .into_iter()
        .map(|line| {
            relabel(
                line,
                &[
                    (&shared, "<shared>"),
                    (&only_a, "<a-only>"),
                    (&only_b, "<b-only>"),
                    (&session_a, "<sess-a>"),
                    (&session_b, "<sess-b>"),
                    (&org_a, "<org-a>"),
                    (&org_b, "<org-b>"),
                ],
            )
        })
        .collect();
    log.record(format!("observed={observed:#?}"));

    for (session_id, task_id) in &session_fixtures {
        sqlx::query("DELETE FROM hosted_executor_assignments WHERE session_id = $1")
            .bind(session_id)
            .execute(&seed)
            .await
            .expect("remove the executor assignment fixture");
        remove_team_session_with_id_fixture(&seed, session_id, task_id).await;
    }
    drop(seed);
    request_db.pool().close().await;
    raw_request.close().await;
    gateway.close().await;
    teardown(&admin, &names).await;
    admin.close().await;
    fixture.release().await;

    assert_eq!(
        observed,
        vec![
            "gateway writes <shared> for <org-a>: ok".to_string(),
            "gateway writes <a-only> for <org-a>: ok".to_string(),
            "gateway writes <shared> for <org-b>: ok".to_string(),
            "gateway writes <b-only> for <org-b>: ok".to_string(),
            "gateway lists <org-a>'s shared executor: Ok([\"os.linux\", \"vm.kvm\"]); its hash \
             is its own inventory's: true"
                .to_string(),
            "gateway lists <org-b>'s shared executor: Ok([\"os.windows\"]); its hash is its own \
             inventory's: true"
                .to_string(),
            "the two orgs' hashes differ: true".to_string(),
            "gateway applies org A's health diff: Ok(1)".to_string(),
            "after the diff <org-a> holds Ok([\"os.linux=available\", \"vm.kvm=not-available\"])"
                .to_string(),
            "after the diff <org-b> holds Ok([\"os.windows=available\"])".to_string(),
            "gateway updates another column: permission denied".to_string(),
            "request role updates its own org's health: permission denied".to_string(),
            "install placement for A: candidates=[\"<a-only>\", \"<shared>\"] \
             report=[(\"<a-only>\", 0), (\"<shared>\", 0)]"
                .to_string(),
            "install placement for B: candidates=[\"<b-only>\"] \
             report=[(\"<b-only>\", 0), (\"<shared>\", 1)]"
                .to_string(),
            "install placement unsigned: candidates=[] report=[]".to_string(),
            "directory capability agents for A: [(\"<sess-a>\", \"<shared>\", \
             [\"os.linux\", \"vm.kvm\"], true)]"
                .to_string(),
            "directory capability agents for B: [(\"<sess-b>\", \"<shared>\", \
             [\"os.windows\"], true)]"
                .to_string(),
        ],
        "every inventory reader must stay within one organization under a shared executor id"
    );
}

/// Hosted-Tenant-Isolation Batch 10: `instance_leases` is in the platform
/// registry, so in the production layout (product and platform sharing
/// `public`) the hosted serving boot refuses each drift of its posture, one at
/// a time and reverted exactly: FORCE off, an extra permissive policy, a
/// request DELETE grant (the registry withholds it) and any worker authority.
/// The reverted catalog boots again, so each refusal is attributable to its
/// drift.
#[tokio::test]
async fn hosted_boot_refuses_drifted_instance_leases_posture() {
    let mut log = TestLog::new("instance-leases-boot-drift");
    let admin_url = postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("hostedleasedrift_{}", uniq());
    let url = create_test_database(&admin_url, &dbname).await;
    let admin = admin_pool(&url).await;
    let names = shared_public_names();
    let mut fixture = HostedFixture::with_database(&test_log_dir(), &admin_url, &dbname, &names);
    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_key: test_support::org_context_key_for_tests(),
        hosted_migrator: test_support::hosted_migrator_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("prepare the product catalog and platform roles");
    let request_url = test_support::prepare_request_login(&admin, &url, &names).await;
    let maintenance_url = test_support::prepare_maintenance_login(&admin, &url, &names).await;
    let worker_url = prepare_product_worker_login(&admin, &url, &names).await;
    let boot = || async {
        match boot_prepared_hosted_serving_cell(PreparedHostedServingParams {
            serving_url: request_url.clone(),
            maintenance_url: maintenance_url.clone(),
            worker_url: worker_url.clone(),
            org_context_hmac_key: test_support::TEST_ORG_CONTEXT_KEY.to_vec(),
            jwt_config: trusted_jwt(),
            sso_kek: test_sso_kek(),
            names: Some(names.clone()),
            accrual_interval: Duration::from_secs(60),
            drain_interval: Duration::from_secs(60),
            billing_client_override: None,
            // TPWI M20a: the default-closed third-party posture. `arm` returns
            // disarmed for a request of nothing before any other boot step, so
            // every refusal here still comes from the `instance_leases`
            // posture check alone.
            third_party_flags: ThirdPartyFeatureFlagRequest::none(),
            third_party_harness_dir: None,
            third_party_api_contract: ApiContractAttestationSource::MeasuredInProcess,
            relay_store_topology: RelayStoreTopology::SingleReplica,
        })
        .await
        {
            Ok(cell) => {
                cell.shutdown().await.expect("hosted cell structured shutdown");
                None
            }
            Err(error) => Some(error.to_string()),
        }
    };

    // (drift, exact revert, the violation the refusal must name)
    let drifts = [
        (
            "ALTER TABLE public.instance_leases NO FORCE ROW LEVEL SECURITY".to_string(),
            "ALTER TABLE public.instance_leases FORCE ROW LEVEL SECURITY".to_string(),
            "tenant table `instance_leases` has RLS enabled but not FORCED",
        ),
        (
            "CREATE POLICY stale_lease_policy ON public.instance_leases \
               USING (true) WITH CHECK (true)"
                .to_string(),
            "DROP POLICY stale_lease_policy ON public.instance_leases".to_string(),
            "tenant table `instance_leases` has RLS enabled but no policy applies",
        ),
        (
            format!(
                "GRANT DELETE ON TABLE public.instance_leases TO {}",
                names.request
            ),
            format!(
                "REVOKE DELETE ON TABLE public.instance_leases FROM {}",
                names.request
            ),
            "request role holds DELETE on `instance_leases`",
        ),
        (
            format!(
                "GRANT SELECT ON TABLE public.instance_leases TO {}",
                names.worker
            ),
            format!(
                "REVOKE SELECT ON TABLE public.instance_leases FROM {}",
                names.worker
            ),
            "relation `instance_leases`",
        ),
    ];
    let mut refusals = Vec::new();
    for (drift, revert, expected) in &drifts {
        sqlx::raw_sql(drift)
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("seed drift `{drift}`: {error}"));
        let refusal = boot().await;
        sqlx::raw_sql(revert)
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("revert drift `{drift}`: {error}"));
        log.record(format!("drift={drift} boot_refusal={refusal:?}"));
        refusals.push((drift.clone(), *expected, refusal));
    }
    let restored = boot().await;
    log.record(format!("restored_boot_refusal={restored:?}"));
    admin.close().await;
    fixture.release().await;

    for (drift, expected, refusal) in refusals {
        let refusal =
            refusal.unwrap_or_else(|| panic!("drift `{drift}` must refuse the hosted boot"));
        assert!(
            refusal.contains("refusing to start") && refusal.contains(expected),
            "the refusal for `{drift}` must name `{expected}`: {refusal}"
        );
    }
    assert_eq!(restored, None, "the reverted catalog must boot");
}

// ============================================================================
// Batch 9: the vault-sync service over the split, forced-RLS vault relations.
// ============================================================================

/// Split a [`served_call`] transcript into its status and parsed JSON body.
fn served_json(transcript: &str) -> (u16, serde_json::Value) {
    let (status, body) = transcript.split_once(' ').unwrap_or((transcript, ""));
    (
        status.parse().unwrap_or(0),
        serde_json::from_str(body).unwrap_or(serde_json::Value::Null),
    )
}

/// The status of one served request whose body is never read (the vault's SSE
/// stream does not end).
async fn served_status(app: &Router, uri: &str, bearer: &str) -> u16 {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(uri)
                .header("Authorization", bearer)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    response.status().as_u16()
}

/// Batch 9 (Hosted-Tenant-Isolation M2), part (k): the vault-sync service
/// through the served `platform_router` of the production hosted boot, over
/// the production catalog (the split vault relations forced-RLS by ah-migrate)
/// and the genuine non-owner request serving pool.
///
/// Before the split, an organization token's every vault request answered
/// 500 here (the membership guard compared the `uuid` `org_members.org_id`
/// with a text parameter, and unsigned would have seen no row of the forced
/// relation anyway), the audit rows were lost, and the relations had no row
/// security at all. Now:
///
/// * the personal vault works end to end (objects, devices, directory) and is
///   the caller's alone: another user, personally or in a shared organization,
///   sees none of it;
/// * the organization vault works end to end for an active member (objects
///   with optimistic concurrency, devices, the team directory, the advisory
///   refresher ACL), its devices and objects are each user's own, its team
///   directory is readable organization-wide, and another organization reaches
///   none of it;
/// * a user who is not, or is no longer, an active member is refused, the SSE
///   stream included;
/// * every write is audited under its organization (the system tenant for the
///   personal vault), and the serving pool without a context sees no vault row.
#[tokio::test(flavor = "multi_thread")]
async fn rest_server_vault_isolates_personal_and_org_vaults_through_the_served_router() {
    let mut log = TestLog::new("vault-split-served-router");
    let admin_url = postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("hostedvault_{}", uniq());
    let url = create_test_database(&admin_url, &dbname).await;
    let admin = admin_pool(&url).await;
    let names = shared_public_names();
    // Guard the cluster-global footprint from here on: an abort after this
    // point must still release it (see `HostedFixture`).
    let mut fixture = HostedFixture::with_database(&test_log_dir(), &admin_url, &dbname, &names);

    let (app, cell) = boot_unified_app(&url, &names).await;
    let serving_user: String = sqlx::query_scalar("SELECT current_user::text")
        .fetch_one(&cell.state.pool)
        .await
        .expect("inspect the serving identity");
    assert_eq!(
        serving_user, names.request,
        "the served platform_router must run over the request-role serving pool"
    );

    let seed = schema_pool(&url, &names).await;
    let suffix = uniq();
    let x = create_user(&seed, &format!("vault-x-{suffix}@hb.test")).await;
    let y = create_user(&seed, &format!("vault-y-{suffix}@hb.test")).await;
    let z = create_user(&seed, &format!("vault-z-{suffix}@hb.test")).await;
    let w = create_user(&seed, &format!("vault-w-{suffix}@hb.test")).await;
    let org_a = create_org(&seed, &format!("hb-vault-a-{suffix}"), &x).await;
    add_org_member(&seed, &org_a, &y, "member").await;
    let org_b = create_org(&seed, &format!("hb-vault-b-{suffix}"), &z).await;

    let x_personal = bearer_for(&x, "x@hb.test");
    let y_personal = bearer_for(&y, "y@hb.test");
    let x_a = bearer_for_org(&x, "x@hb.test", &org_a);
    let y_a = bearer_for_org(&y, "y@hb.test", &org_a);
    let z_b = bearer_for_org(&z, "z@hb.test", &org_b);
    let w_a = bearer_for_org(&w, "w@hb.test", &org_a);
    let x_b = bearer_for_org(&x, "x@hb.test", &org_b);

    let object = |id: &str| format!("/api/v1/vault/objects/{id}");
    let objects = || "/api/v1/vault/objects".to_string();
    let devices = || "/api/v1/vault/devices".to_string();
    let members = |team: &str| format!("/api/v1/vault/teams/{team}/members");
    let put = |ciphertext: &str, version: i64, extra: &str| {
        Some(format!(
            r#"{{"ciphertext":"{ciphertext}","version":{version}{extra}}}"#
        ))
    };
    let device = |id: &str| {
        Some(
            serde_json::json!({
                "deviceId": id,
                "deviceName": "Device",
                "x25519Public": "11".repeat(32),
                "ed25519Public": "22".repeat(32),
                "wrappedUmk": "ab".repeat(16),
                "identityX25519Public": "33".repeat(32),
                "identityEd25519Public": "44".repeat(32),
            })
            .to_string(),
        )
    };
    let member = |id: &str, refresher: bool| {
        Some(
            serde_json::json!({
                "memberId": id,
                "x25519Public": "55".repeat(32),
                "ed25519Public": "66".repeat(32),
                "isRefresher": refresher,
            })
            .to_string(),
        )
    };
    let status = |transcript: String| served_json(&transcript).0;
    let member_ids = |transcript: String| {
        let (status, body) = served_json(&transcript);
        let ids: Vec<String> = body["members"]
            .as_array()
            .map(|members| {
                members
                    .iter()
                    .map(|member| {
                        format!(
                            "{}{}",
                            member["memberId"].as_str().unwrap_or("?"),
                            if member["isRefresher"] == true {
                                "*"
                            } else {
                                ""
                            }
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        format!("{status} {ids:?}")
    };
    let object_ids = |transcript: String| {
        let (status, body) = served_json(&transcript);
        let ids: Vec<String> = body["objects"]
            .as_array()
            .map(|objects| {
                objects
                    .iter()
                    .map(|object| {
                        format!(
                            "{}@{}",
                            object["objectId"].as_str().unwrap_or("?"),
                            object["version"]
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        format!("{status} {ids:?}")
    };
    let device_ids = |transcript: String| {
        let (status, body) = served_json(&transcript);
        let ids: Vec<String> = body["devices"]
            .as_array()
            .map(|devices| {
                devices
                    .iter()
                    .map(|device| device["deviceId"].as_str().unwrap_or("?").to_string())
                    .collect()
            })
            .unwrap_or_default();
        format!("{status} {ids:?}")
    };
    let read = |transcript: String| {
        let (status, body) = served_json(&transcript);
        format!(
            "{status} {}@{}",
            body["ciphertext"].as_str().unwrap_or("-"),
            body["version"]
        )
    };

    let mut observed = Vec::new();
    // The personal vault.
    observed.push(format!(
        "x personal put: {}",
        status(served_call(&app, "PUT", object("cred"), &x_personal, put("aa", 1, "")).await)
    ));
    observed.push(format!(
        "x personal replace: {}",
        status(
            served_call(
                &app,
                "PUT",
                object("cred"),
                &x_personal,
                put("ab", 2, r#","baseVersion":1"#)
            )
            .await
        )
    ));
    observed.push(format!(
        "x personal stale: {}",
        status(served_call(&app, "PUT", object("cred"), &x_personal, put("ac", 2, "")).await)
    ));
    observed.push(format!(
        "x personal get: {}",
        read(served_call(&app, "GET", object("cred"), &x_personal, None).await)
    ));
    observed.push(format!(
        "y personal get x's: {}",
        status(served_call(&app, "GET", object("cred"), &y_personal, None).await)
    ));
    observed.push(format!(
        "y personal list: {}",
        object_ids(served_call(&app, "GET", objects(), &y_personal, None).await)
    ));
    observed.push(format!(
        "x personal enroll: {}",
        status(served_call(&app, "POST", devices(), &x_personal, device("laptop")).await)
    ));
    observed.push(format!(
        "x personal devices: {}",
        device_ids(served_call(&app, "GET", devices(), &x_personal, None).await)
    ));
    observed.push(format!(
        "y personal devices: {}",
        device_ids(served_call(&app, "GET", devices(), &y_personal, None).await)
    ));
    observed.push(format!(
        "x personal publish: {}",
        status(served_call(&app, "POST", members("eng"), &x_personal, member("x", true)).await)
    ));
    observed.push(format!(
        "y personal directory: {}",
        member_ids(served_call(&app, "GET", members("eng"), &y_personal, None).await)
    ));
    // The organization vault.
    observed.push(format!(
        "x org A put: {}",
        status(served_call(&app, "PUT", object("cred"), &x_a, put("ba", 1, "")).await)
    ));
    observed.push(format!(
        "x org A get: {}",
        read(served_call(&app, "GET", object("cred"), &x_a, None).await)
    ));
    observed.push(format!(
        "y org A get x's: {}",
        status(served_call(&app, "GET", object("cred"), &y_a, None).await)
    ));
    observed.push(format!(
        "y org A put own: {}",
        status(served_call(&app, "PUT", object("cred"), &y_a, put("ca", 1, "")).await)
    ));
    observed.push(format!(
        "z org B get: {}",
        status(served_call(&app, "GET", object("cred"), &z_b, None).await)
    ));
    observed.push(format!(
        "x org A list: {}",
        object_ids(served_call(&app, "GET", objects(), &x_a, None).await)
    ));
    observed.push(format!(
        "x org A enroll: {}",
        status(served_call(&app, "POST", devices(), &x_a, device("laptop")).await)
    ));
    observed.push(format!(
        "y org A devices: {}",
        device_ids(served_call(&app, "GET", devices(), &y_a, None).await)
    ));
    observed.push(format!(
        "x org A publishes x: {}",
        status(served_call(&app, "POST", members("eng"), &x_a, member("x", true)).await)
    ));
    observed.push(format!(
        "x org A publishes y: {}",
        status(served_call(&app, "POST", members("eng"), &x_a, member("y", false)).await)
    ));
    observed.push(format!(
        "y org A directory: {}",
        member_ids(served_call(&app, "GET", members("eng"), &y_a, None).await)
    ));
    observed.push(format!(
        "z org B directory: {}",
        member_ids(served_call(&app, "GET", members("eng"), &z_b, None).await)
    ));
    observed.push(format!(
        "y shared put as y: {}",
        status(
            served_call(
                &app,
                "PUT",
                object("shared"),
                &y_a,
                put("da", 1, r#","team":"eng","signerId":"y""#)
            )
            .await
        )
    ));
    observed.push(format!(
        "x shared put as x: {}",
        status(
            served_call(
                &app,
                "PUT",
                object("shared"),
                &x_a,
                put("db", 1, r#","team":"eng","signerId":"x""#)
            )
            .await
        )
    ));
    // Membership.
    observed.push(format!(
        "w (no member) org A put: {}",
        status(served_call(&app, "PUT", object("cred"), &w_a, put("ea", 1, "")).await)
    ));
    observed.push(format!(
        "x (no member) org B list: {}",
        status(served_call(&app, "GET", objects(), &x_b, None).await)
    ));
    observed.push(format!(
        "y org A events: {}",
        served_status(&app, "/api/v1/vault/events", &y_a).await
    ));
    sqlx::query(
        "UPDATE org_members SET status = 'removed' \
         WHERE org_id = $1::uuid AND user_id = $2",
    )
    .bind(&org_a)
    .bind(&y)
    .execute(&seed)
    .await
    .expect("remove y from org A");
    observed.push(format!(
        "removed y org A list: {}",
        status(served_call(&app, "GET", objects(), &y_a, None).await)
    ));
    observed.push(format!(
        "removed y org A directory: {}",
        status(served_call(&app, "GET", members("eng"), &y_a, None).await)
    ));
    observed.push(format!(
        "removed y org A events: {}",
        served_status(&app, "/api/v1/vault/events", &y_a).await
    ));
    observed.push(format!(
        "removed y personal list: {}",
        object_ids(served_call(&app, "GET", objects(), &y_personal, None).await)
    ));

    // Where the rows landed, as the migration identity.
    let stored: Vec<String> = sqlx::query_scalar(
        "SELECT 'personal-object:' || (user_id = $1)::text || ':' || object_id || '@' || version \
           FROM user_vault_objects \
         UNION ALL SELECT 'personal-device:' || (user_id = $1)::text || ':' || device_id \
           FROM user_vault_devices \
         UNION ALL SELECT 'personal-member:' || (user_id = $1)::text || ':' || member_id \
           FROM user_vault_team_members \
         UNION ALL SELECT 'org-object:' || (org_id = $2)::text || ':' || (user_id = $1)::text \
             || ':' || object_id || '@' || version FROM vault_objects \
         UNION ALL SELECT 'org-device:' || (org_id = $2)::text || ':' || (user_id = $1)::text \
             || ':' || device_id FROM vault_devices \
         UNION ALL SELECT 'org-member:' || (org_id = $2)::text || ':' || (user_id = $1)::text \
             || ':' || member_id FROM vault_team_members \
         ORDER BY 1",
    )
    .bind(&x)
    .bind(&org_a)
    .fetch_all(&seed)
    .await
    .expect("inspect stored vault rows");
    let mut stored = stored;
    stored.sort();
    observed.push(format!("stored={stored:?}"));
    let audited: Vec<String> = sqlx::query_scalar(
        "SELECT CASE WHEN org_id::text = $1 THEN 'org-a' \
                     WHEN org_id::text = '00000000-0000-0000-0000-000000000000' THEN 'system' \
                     ELSE org_id::text END || ':' || path \
         FROM audit_events WHERE path LIKE 'vault_%' ORDER BY 1",
    )
    .bind(&org_a)
    .fetch_all(&seed)
    .await
    .expect("inspect vault audit rows");
    let mut audited = audited;
    audited.sort();
    observed.push(format!("audited={audited:?}"));
    // The serving pool with no context sees no vault row at all.
    let mut unsigned = Vec::new();
    for table in [
        "user_vault_devices",
        "user_vault_objects",
        "user_vault_team_members",
        "vault_devices",
        "vault_objects",
        "vault_team_members",
    ] {
        let count: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {table}"))
            .fetch_one(&cell.state.pool)
            .await
            .unwrap_or_else(|error| panic!("unsigned count of {table}: {error}"));
        unsigned.push(format!("{table}={count}"));
    }
    observed.push(format!("unsigned={unsigned:?}"));
    log.record(format!("observed={observed:#?}"));

    drop(seed);
    cell.shutdown().await.expect("hosted cell structured shutdown");
    teardown(&admin, &names).await;
    admin.close().await;
    fixture.release().await;

    assert_eq!(
        observed,
        vec![
            "x personal put: 200".to_string(),
            "x personal replace: 200".to_string(),
            "x personal stale: 409".to_string(),
            "x personal get: 200 ab@2".to_string(),
            "y personal get x's: 404".to_string(),
            "y personal list: 200 []".to_string(),
            "x personal enroll: 200".to_string(),
            "x personal devices: 200 [\"laptop\"]".to_string(),
            "y personal devices: 200 []".to_string(),
            "x personal publish: 200".to_string(),
            "y personal directory: 200 []".to_string(),
            "x org A put: 200".to_string(),
            "x org A get: 200 ba@1".to_string(),
            "y org A get x's: 404".to_string(),
            "y org A put own: 200".to_string(),
            "z org B get: 404".to_string(),
            "x org A list: 200 [\"cred@1\"]".to_string(),
            "x org A enroll: 200".to_string(),
            "y org A devices: 200 []".to_string(),
            "x org A publishes x: 200".to_string(),
            "x org A publishes y: 200".to_string(),
            "y org A directory: 200 [\"x*\", \"y\"]".to_string(),
            "z org B directory: 200 []".to_string(),
            "y shared put as y: 403".to_string(),
            "x shared put as x: 200".to_string(),
            "w (no member) org A put: 403".to_string(),
            "x (no member) org B list: 403".to_string(),
            "y org A events: 200".to_string(),
            "removed y org A list: 403".to_string(),
            "removed y org A directory: 403".to_string(),
            "removed y org A events: 403".to_string(),
            "removed y personal list: 200 []".to_string(),
            "stored=[\"org-device:true:true:laptop\", \"org-member:true:true:x\", \
             \"org-member:true:true:y\", \"org-object:true:false:cred@1\", \
             \"org-object:true:true:cred@1\", \"org-object:true:true:shared@1\", \
             \"personal-device:true:laptop\", \"personal-member:true:x\", \
             \"personal-object:true:cred@2\"]"
                .to_string(),
            "audited=[\"org-a:vault_device:laptop\", \"org-a:vault_object:cred\", \
             \"org-a:vault_object:cred\", \"org-a:vault_object:shared\", \
             \"system:vault_device:laptop\", \"system:vault_object:cred\", \
             \"system:vault_object:cred\"]"
                .to_string(),
            "unsigned=[\"user_vault_devices=0\", \"user_vault_objects=0\", \
             \"user_vault_team_members=0\", \"vault_devices=0\", \"vault_objects=0\", \
             \"vault_team_members=0\"]"
                .to_string(),
        ],
        "the vault must work end to end for personal and organization vaults and isolate \
         every other user and organization at the database"
    );
}

/// Wait until a statement of the request login that touches `relation` is
/// blocked on a lock (`pg_stat_activity.wait_event_type = 'Lock'`), so a test
/// can release the competing transaction at a known point of the handler.
/// Returns whether the wait was observed within ten seconds.
async fn wait_for_request_lock_wait(admin: &AnyPool, request_login: &str, relation: &str) -> bool {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM pg_catalog.pg_stat_activity \
             WHERE usename = $1 AND wait_event_type = 'Lock' AND query LIKE $2",
        )
        .bind(request_login)
        .bind(format!("%{relation}%"))
        .fetch_one(admin)
        .await
        .expect("inspect lock waits");
        if waiting > 0 {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

/// Batch 9 (Hosted-Tenant-Isolation M2), part (l): a vault object write is a
/// compare-and-set, through the served `platform_router` on the production
/// catalog.
///
/// Each race is made deterministic by a competing transaction that the test
/// holds open on the same row, so the handler reads the pre-race state and
/// then blocks on the row (or the unique key) until the test commits:
///
/// * a **replacement** that read version 1 while another writer moved the
///   object to version 2 is a `409`, and the other writer's ciphertext is kept.
///   Before Batch 9 the replacement's `UPDATE` named no version, so it
///   overwrote the concurrent write and answered `200` (a lost update);
/// * a **first write** that raced another first write of the same object is a
///   `409` rather than the raw unique violation's `500`.
///
/// The replacement runs in the personal vault and the first write in an
/// organization vault, so both relation families are covered. A client that
/// gets the `409` re-reads and re-resolves (`ah-vault-sync-client`'s
/// `resolve_conflict`), so the conflict is the retry signal, never data loss.
#[tokio::test(flavor = "multi_thread")]
async fn rest_server_vault_object_writes_are_compare_and_set_under_concurrency() {
    let mut log = TestLog::new("vault-object-compare-and-set");
    let admin_url = postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("hostedvaultcas_{}", uniq());
    let url = create_test_database(&admin_url, &dbname).await;
    let admin = admin_pool(&url).await;
    let names = shared_public_names();
    // Guard the cluster-global footprint from here on: an abort after this
    // point must still release it (see `HostedFixture`).
    let mut fixture = HostedFixture::with_database(&test_log_dir(), &admin_url, &dbname, &names);

    let (app, cell) = boot_unified_app(&url, &names).await;
    let seed = schema_pool(&url, &names).await;
    let suffix = uniq();
    let x = create_user(&seed, &format!("vault-cas-x-{suffix}@hb.test")).await;
    let org_a = create_org(&seed, &format!("hb-vault-cas-a-{suffix}"), &x).await;
    let x_personal = bearer_for(&x, "x@hb.test");
    let x_a = bearer_for_org(&x, "x@hb.test", &org_a);
    let object = |id: &str| format!("/api/v1/vault/objects/{id}");
    let put = |ciphertext: &str, version: i64, base: i64| {
        Some(format!(
            r#"{{"ciphertext":"{ciphertext}","version":{version},"baseVersion":{base}}}"#
        ))
    };
    let read = |transcript: String| {
        let (status, body) = served_json(&transcript);
        format!(
            "{status} {}@{}",
            body["ciphertext"].as_str().unwrap_or("-"),
            body["version"]
        )
    };

    let mut observed = Vec::new();
    observed.push(format!(
        "personal put v1: {}",
        served_json(&served_call(&app, "PUT", object("cred"), &x_personal, put("v1", 1, 0)).await)
            .0
    ));

    // The replacement race: another writer holds version 2 uncommitted.
    let mut racer = admin.begin().await.expect("begin the competing replacement");
    sqlx::query(
        "UPDATE user_vault_objects SET version = 2, ciphertext = 'racer', updated_at = 'r' \
         WHERE user_id = $1 AND object_id = 'cred'",
    )
    .bind(&x)
    .execute(&mut *racer)
    .await
    .expect("stage the competing replacement");
    let replace = tokio::spawn({
        let app = app.clone();
        let bearer = x_personal.clone();
        let body = put("mine", 2, 1);
        let uri = object("cred");
        async move { served_call(&app, "PUT", uri, &bearer, body).await }
    });
    let replace_blocked =
        wait_for_request_lock_wait(&admin, &names.request, "user_vault_objects").await;
    racer.commit().await.expect("commit the competing replacement");
    let replaced = replace.await.expect("join the racing replacement");
    observed.push(format!("replacement blocked on the row: {replace_blocked}"));
    observed.push(format!("racing replacement: {}", served_json(&replaced).0));
    observed.push(format!(
        "personal get: {}",
        read(served_call(&app, "GET", object("cred"), &x_personal, None).await)
    ));

    // The first-write race: another writer holds the same object's first
    // version uncommitted in the organization vault.
    let mut racer = admin.begin().await.expect("begin the competing first write");
    sqlx::query(
        "INSERT INTO vault_objects \
           (id, org_id, user_id, object_id, version, ciphertext, created_at, updated_at) \
         VALUES ($1, $2, $3, 'fresh', 1, 'racer', 'r', 'r')",
    )
    .bind(format!("racer-{suffix}"))
    .bind(&org_a)
    .bind(&x)
    .execute(&mut *racer)
    .await
    .expect("stage the competing first write");
    let insert = tokio::spawn({
        let app = app.clone();
        let bearer = x_a.clone();
        let body = put("mine", 1, 0);
        let uri = object("fresh");
        async move { served_call(&app, "PUT", uri, &bearer, body).await }
    });
    let insert_blocked = wait_for_request_lock_wait(&admin, &names.request, "vault_objects").await;
    racer.commit().await.expect("commit the competing first write");
    let inserted = insert.await.expect("join the racing first write");
    observed.push(format!("first write blocked on the key: {insert_blocked}"));
    observed.push(format!("racing first write: {}", served_json(&inserted).0));
    observed.push(format!(
        "org get: {}",
        read(served_call(&app, "GET", object("fresh"), &x_a, None).await)
    ));
    log.record(format!(
        "observed={observed:#?} replaced={replaced} inserted={inserted}"
    ));

    drop(seed);
    cell.shutdown().await.expect("hosted cell structured shutdown");
    teardown(&admin, &names).await;
    admin.close().await;
    fixture.release().await;

    assert_eq!(
        observed,
        vec![
            "personal put v1: 200".to_string(),
            "replacement blocked on the row: true".to_string(),
            "racing replacement: 409".to_string(),
            "personal get: 200 racer@2".to_string(),
            "first write blocked on the key: true".to_string(),
            "racing first write: 409".to_string(),
            "org get: 200 racer@1".to_string(),
        ],
        "a racing vault write must be a 409 that keeps the concurrent write, never a lost \
         update or a server error"
    );
}

// ============================================================================
// P1: every hosted session-creation path places its session on the org's own
// executors and never runs it on the hosted server.
// ============================================================================

/// One organization of a [`ByoCell`]: a user who owns it, an active team, and a
/// live BYO executor the org enrolled.
struct ByoTenant {
    /// The user who owns the organization (the bearer's subject).
    user_id: String,
    org_id: String,
    team_id: String,
    executor_id: String,
    serial: String,
    bearer: String,
}

/// A served hosted server ([`ByoCell::start`]) and what a test needs to drive
/// it and to stop it the way production does.
struct RunningByoServer {
    base: String,
    acp_url: Option<String>,
    sdk_tokens: Arc<ah_rest_server::sdk_auth::SdkTokenIssuer>,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    handle: Option<tokio::task::JoinHandle<Result<(), ah_rest_server::error::ServerError>>>,
    background: Vec<tokio::task::AbortHandle>,
}

/// A real-hosted, BYO-gated deployment for the P1 placement tests.
///
/// Production shape throughout: forced-RLS PostgreSQL migrated by `ah-migrate`,
/// the restricted request / worker / maintenance logins, the dedicated executor
/// gateway login, and `platform.byo_executor_enabled`. Two organizations each
/// own one live BYO executor, so every test can also prove the work never
/// reaches the OTHER organization's executor. The executor itself is played by
/// the gateway login: it claims the durable command the server enqueued for the
/// executor and records the executor's result, exactly as
/// `real_hosted_byo_task_command_roundtrip_uses_restricted_roles` does.
struct ByoCell {
    log: std::sync::Mutex<TestLog>,
    admin: AnyPool,
    names: PgNames,
    fixture: HostedFixture,
    worker: AnyPool,
    gateway: AnyPool,
    /// The executor gateway login as a [`Database`], for a real gateway
    /// (`ah_cli::agent::access_point::handle_executor_connection`).
    gateway_db: Arc<Database>,
    gateway_id: String,
    config: ServerConfig,
    a: ByoTenant,
    b: ByoTenant,
    client: reqwest::Client,
    server: Option<RunningByoServer>,
    _executor_ca: tempfile::TempDir,
}

/// Who a [`ByoCell`] request is sent as.
enum ByoAuth<'a> {
    /// The tenant's user, through the REST bearer plus `X-AH-Tenant` /
    /// `X-AH-Team`, as the WebUI and CLI send it.
    Member(&'a ByoTenant),
    /// A task-scoped SDK token (`AhSdkToken`), as a Manager sends it.
    Sdk(&'a str),
}

impl ByoCell {
    async fn new(name: &str, acp: bool) -> Self {
        let mut log = TestLog::new(name);
        let admin_url = postgres_url().expect(
            "DATABASE_URL must name the real ephemeral PostgreSQL; refusing a vacuous pass",
        );
        let dbname = format!("p1byo_{}", uniq());
        let url = create_test_database(&admin_url, &dbname).await;
        let admin = admin_pool(&url).await;
        let names = shared_public_names();
        let fixture = HostedFixture::with_database(&test_log_dir(), &admin_url, &dbname, &names);
        run_migration(MigrationConfig {
            migration_database_url: url.clone(),
            org_context_key: test_support::org_context_key_for_tests(),
            hosted_migrator: test_support::hosted_migrator_for_tests(),
            phase: MigrationPhase::FullCurrent,
            platform_names: Some(names.clone()),
        })
        .await
        .expect("prepare the product catalog and platform roles");
        let request_url = test_support::prepare_request_login(&admin, &url, &names).await;
        let maintenance_url = test_support::prepare_maintenance_login(&admin, &url, &names).await;
        let worker_url = prepare_product_worker_login(&admin, &url, &names).await;
        let gateway_url = prepare_executor_gateway_login(&admin, &url, &names).await;
        let worker = admin_pool(&worker_url).await;
        let gateway_db = Database::connect_existing_postgres(&gateway_url, &PoolConfig::default())
            .await
            .expect("connect as the executor gateway login");
        let gateway = gateway_db.pool().clone();
        let gateway_db = Arc::new(gateway_db);
        let gateway_id = format!("p1-gateway-{}", uniq());
        ServerNodeStore::new(&gateway)
            .register(&gateway_id, "p1-gateway", &format!("internal-{gateway_id}"))
            .await
            .expect("the gateway login registers its node");

        let seed = schema_pool(&url, &names).await;
        let a = Self::seed_tenant(&seed, &gateway, &gateway_id, "a").await;
        let b = Self::seed_tenant(&seed, &gateway, &gateway_id, "b").await;
        seed.close().await;
        log.record(format!(
            "org a={} executor={} | org b={} executor={}",
            a.org_id, a.executor_id, b.org_id, b.executor_id
        ));

        let (executor_ca, executor_ca_cert, executor_ca_key) = test_executor_ca();
        let mut config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            database_path: request_url.clone(),
            deployment_mode: DeploymentMode::MultiTenant,
            jwt_secret: Some(TEST_JWT_SECRET.to_string()),
            jwt_issuers: Some(vec!["https://platform.agentharbor.test".to_string()]),
            jwt_audiences: Some(vec!["agent-harbor-rest".to_string()]),
            platform: PlatformConfig {
                enabled: true,
                local_identity_fixtures_enabled: false,
                billing_service_url: None,
                serving_database_url: Some(request_url),
                worker_database_url: Some(worker_url),
                maintenance_database_url: Some(maintenance_url),
                org_context_signer: Some(test_support::org_context_signer_for_tests()),
                sso_secrets_kek: Some(test_sso_kek()),
                canonical_origin: None,
                front_door_origin_hosts: Vec::new(),
                marketing_root: None,
                executor_svid_ca_cert_path: Some(executor_ca_cert),
                executor_svid_ca_key_path: Some(executor_ca_key),
                executor_trust_domain: Some("executors.agentharbor.test".to_string()),
                executor_gateway_url: Some("https://gateway.agentharbor.test".to_string()),
                byo_executor_enabled: true,
                managed_executor_enabled: false,
                self_enroll_mints_per_minute: None,
                sdk_token_key: ah_rest_server::sdk_auth::SdkTokenKey::from_bytes(&[0x5du8; 32]),
                executor_credential_key: ah_local_db::ExecutorCredentialKey::from_bytes(
                    &[0x6eu8; 32],
                ),
                max_session_lifetime_secs: None,
                executor_svid_lifetime_secs: None,
            },
            hosted_pg_names: Some(names.clone()),
            ..Default::default()
        };
        if acp {
            config.acp = ah_rest_server::config::AcpConfig {
                enabled: true,
                bind_addr: "127.0.0.1:0".parse().unwrap(),
                ..ah_rest_server::config::AcpConfig::default()
            };
        }
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("build HTTP client");
        let mut cell = Self {
            log: std::sync::Mutex::new(log),
            admin,
            names,
            fixture,
            worker,
            gateway,
            gateway_db,
            gateway_id,
            config,
            a,
            b,
            client,
            server: None,
            _executor_ca: executor_ca,
        };
        cell.start().await;
        cell
    }

    /// Create a user, an org it owns, an active team it belongs to, and a live
    /// BYO executor enrolled for the team (SVID issued, gateway lease held,
    /// `os.linux` advertised).
    async fn seed_tenant(
        seed: &AnyPool,
        gateway: &AnyPool,
        gateway_id: &str,
        tag: &str,
    ) -> ByoTenant {
        let email = format!("p1-{tag}-{}@example.test", uniq());
        let user_id = create_user(seed, &email).await;
        let org_id = create_org(seed, &format!("p1-{tag}-{}", uniq()), &user_id).await;
        let team_id = uuid::Uuid::new_v4().to_string();
        create_team(
            seed,
            &org_id,
            &user_id,
            &team_id,
            &format!("P1 {tag}"),
            &format!("p1-{tag}-team-{}", uniq()),
            "active",
        )
        .await;
        let executor_id = format!("p1-{tag}-executor-{}", uniq());
        let serial = format!("c0ffee{}", uniq());
        let now = chrono::Utc::now().timestamp();
        IssuedSvidStore::new(seed)
            .record_issued(&IssuedSvidRow {
                serial_hex: serial.clone(),
                tenant: org_id.clone(),
                team_id: Some(team_id.clone()),
                owner_user_id: None,
                project: None,
                vm_id: executor_id.clone(),
                spiffe_id: format!("spiffe://executors.agentharbor.test/ah/executor/{executor_id}"),
                issued_at: now - 1,
                expires_at: now + 3_600,
                revoked_at: None,
                session: None,
                managed: None,
            })
            .await
            .expect("record the executor's issued SVID");
        let claim = ExecutorGatewayStore::new(gateway)
            .claim_authorized(
                DEFAULT_CELL_ID,
                &executor_id,
                &org_id,
                gateway_id,
                3_600,
                &serial,
            )
            .await
            .expect("the gateway login claims the executor connection");
        assert!(claim.claimed, "a fresh BYO gateway claim must win");
        ah_local_db::ExecutorFeaturesStore::new(gateway)
            .replace_features_for_org(
                &executor_id,
                &org_id,
                // An executor of this build also delivers an assembled prompt
                // (Enabled-Practices EP2), which placing an agent session of a
                // built-in role requires.
                &[
                    placement_feature("os.linux"),
                    placement_feature(ah_executor_control_proto::PROMPT_SNAPSHOT_FEATURE),
                ],
            )
            .await
            .expect("the gateway login writes the executor's inventory");
        let bearer = bearer_for_org(&user_id, &email, &org_id);
        ByoTenant {
            user_id,
            org_id,
            team_id,
            executor_id,
            serial,
            bearer,
        }
    }

    /// Boot the production hosted server on this cell's database and serve it.
    async fn start(&mut self) {
        assert!(self.server.is_none(), "the cell already serves");
        // Boxed: a test that restarts the cell awaits several server boots,
        // and their futures inline would overflow the test thread's stack.
        let server = Box::pin(self.spawn_server(self.config.clone())).await;
        self.server = Some(server);
    }

    /// Boot and serve one replica of the production hosted server with
    /// `config` on this cell's database. [`Self::start`] runs the cell's own;
    /// a test runs another replica of the deployment beside it.
    async fn spawn_server(&self, config: ServerConfig) -> RunningByoServer {
        let dependencies = Box::pin(DefaultServerDependencies::new(config.clone()))
            .await
            .expect("hosted dependencies");
        let (state, background) = dependencies.into_state_with_abort_handles();
        let sdk_tokens = Arc::clone(&state.sdk_tokens);
        let server = Box::pin(Server::with_state(config, state))
            .await
            .expect("production hosted server must accept exact restricted principals");
        let acp_url = server.acp_bind_addr().map(|addr| format!("ws://{addr}/acp/v1/connect"));
        let bound = server.bind().await.expect("bind production hosted server");
        let base = format!("http://{}", bound.local_addr());
        let (shutdown, shutdown_rx) = tokio::sync::oneshot::channel();
        let handle = tokio::spawn(async move {
            bound
                .serve_with_shutdown(async move {
                    let _ = shutdown_rx.await;
                })
                .await
        });
        self.record(format!("serving {base} acp={acp_url:?}"));
        RunningByoServer {
            base,
            acp_url,
            sdk_tokens,
            shutdown: Some(shutdown),
            handle: Some(handle),
            background,
        }
    }

    /// Stop the server the way production does, and its background workers
    /// (the hosted job runners and the local executor loop) with it.
    async fn stop(&mut self) {
        let server = self.server.take().expect("the cell serves");
        Box::pin(Self::stop_server(server)).await;
    }

    /// Stop one replica the way production does.
    async fn stop_server(mut server: RunningByoServer) {
        if let Some(shutdown) = server.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(handle) = server.handle.take() {
            handle
                .await
                .expect("hosted server task joins")
                .expect("production structured shutdown succeeds");
        }
        for background in server.background.drain(..) {
            background.abort();
        }
    }

    fn record(&self, message: impl AsRef<str>) {
        self.log.lock().unwrap_or_else(|poison| poison.into_inner()).record(message);
    }

    fn server(&self) -> &RunningByoServer {
        self.server.as_ref().expect("the cell serves")
    }

    fn sdk_token(&self, tenant: &ByoTenant, task_id: &str) -> String {
        self.server()
            .sdk_tokens
            .mint_manager_token_for_tenant(task_id, Some(&tenant.org_id))
            .expect("mint a task-scoped SDK token")
    }

    /// `POST /api/v1/tasks` for a `manager-harness` task of `tenant`; returns
    /// the task and its manager session.
    async fn create_manager_task(&self, tenant: &ByoTenant, prompt: &str) -> (String, String) {
        let (status, body) = self
            .post(
                "/api/v1/tasks",
                ByoAuth::Member(tenant),
                serde_json::json!({
                    "prompt": prompt,
                    "repo": {"mode": "none"},
                    "runtime": {"type": "local"},
                    "workspace_path": executor_workspace("s2-manager"),
                    "output": {"format": "text", "flavor": "native"},
                    "agents": [{
                        "agent": {"software": "Codex", "version": "latest"},
                        "model": "s2-model",
                        "count": 1,
                        "settings": {}
                    }],
                    "taskExecutor": {"engine": "manager-harness"}
                }),
            )
            .await;
        assert_eq!(
            status,
            StatusCode::CREATED,
            "create the manager-harness task: {body}"
        );
        let task_id = body["task_id"].as_str().expect("task id").to_string();
        let session_id = body["session_ids"][0].as_str().expect("manager session").to_string();
        (task_id, session_id)
    }

    /// Redeem `reference` as the executor gateway does for a connection whose
    /// validated SVID names `executor_id` in `org_id`
    /// (`ah_cli::agent::access_point::redeem_executor_credentials` over the
    /// gateway login), and decode the credentials it releases.
    async fn redeem_as(
        &self,
        org_id: &str,
        executor_id: &str,
        command_id: &str,
        reference: &str,
    ) -> Result<ah_executor_control_proto::CredentialBundle, ah_local_db::CredentialRedemptionError>
    {
        let key = self
            .config
            .platform
            .executor_credential_key
            .clone()
            .expect("the cell is configured with the deployment's executor credential key");
        let result = ah_local_db::ExecutorCredentialGrantStore::new(&self.gateway)
            .redeem(
                &key,
                &ah_local_db::GrantBinding {
                    org_id,
                    executor_id,
                    command_id,
                },
                reference,
            )
            .await
            .map(|plaintext| {
                serde_json::from_slice::<ah_executor_control_proto::CredentialBundle>(&plaintext)
                    .expect("a redeemed bundle decodes")
            });
        self.record(format!(
            "redeem org={org_id} executor={executor_id} command={command_id} -> {}",
            match &result {
                Ok(bundle) => format!("released {} variables", bundle.credential_env.len()),
                Err(error) => format!("refused: {error}"),
            }
        ));
        result
    }

    /// The tenant's executor redeems the claimed command's credential
    /// reference over its own connection.
    async fn redeem(
        &self,
        tenant: &ByoTenant,
        command: &ah_local_db::ClaimedCommand,
        request: &PullRpcRequest,
    ) -> ah_executor_control_proto::CredentialBundle {
        let reference = credential_reference_of(request);
        self.redeem_as(
            &tenant.org_id,
            &tenant.executor_id,
            &command.command_id,
            &reference,
        )
        .await
        .expect("the command's own executor redeems its credential reference")
    }

    async fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        auth: ByoAuth<'_>,
        body: Option<serde_json::Value>,
    ) -> (StatusCode, serde_json::Value) {
        let base = self.server().base.clone();
        self.send_to(&base, method, path, auth, body).await
    }

    /// [`Self::send`] to the replica serving `base`.
    async fn send_to(
        &self,
        base: &str,
        method: reqwest::Method,
        path: &str,
        auth: ByoAuth<'_>,
        body: Option<serde_json::Value>,
    ) -> (StatusCode, serde_json::Value) {
        let url = format!("{base}{path}");
        let mut request =
            self.client.request(method.clone(), url).header("host", "agent-harbor.com");
        request = match auth {
            ByoAuth::Member(tenant) => request
                .header(reqwest::header::AUTHORIZATION, &tenant.bearer)
                .header("X-AH-Tenant", &tenant.org_id)
                .header("X-AH-Team", &tenant.team_id),
            ByoAuth::Sdk(token) => request.header(
                reqwest::header::AUTHORIZATION,
                format!("AhSdkToken {token}"),
            ),
        };
        if method == reqwest::Method::PUT {
            request = request.header("If-Match", "*");
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.expect("send hosted request");
        let status = StatusCode::from_u16(response.status().as_u16()).expect("HTTP status");
        let text = response.text().await.expect("read hosted response");
        self.record(format!("{method} {path} -> {status} {text}"));
        let value = serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text));
        (status, value)
    }

    async fn post(
        &self,
        path: &str,
        auth: ByoAuth<'_>,
        body: serde_json::Value,
    ) -> (StatusCode, serde_json::Value) {
        self.send(reqwest::Method::POST, path, auth, Some(body)).await
    }

    async fn get(&self, path: &str, auth: ByoAuth<'_>) -> (StatusCode, serde_json::Value) {
        self.send(reqwest::Method::GET, path, auth, None).await
    }

    /// `POST /api/v1/tasks` for a native task pinned to the tenant's executor.
    async fn create_task(&self, tenant: &ByoTenant, prompt: &str) -> (String, String) {
        let (status, body) = self
            .post(
                "/api/v1/tasks",
                ByoAuth::Member(tenant),
                serde_json::json!({
                    "prompt": prompt,
                    "repo": {"mode": "none"},
                    "runtime": {"type": "local"},
                    "workspace_path": "/workspace/p1-task",
                    "working_copy_mode": "in_place",
                    "output": {"format": "text", "flavor": "native"},
                    "agents": [{
                        "agent": {"software": "Codex", "version": "latest"},
                        "model": "p1-model",
                        "count": 1,
                        "settings": {}
                    }],
                    "taskExecutor": {"engine": "native"},
                    "labels": {"agentHarbor.executorId": tenant.executor_id}
                }),
            )
            .await;
        assert_eq!(
            status,
            StatusCode::CREATED,
            "create the hosted task: {body}"
        );
        let task_id = body["task_id"].as_str().expect("task id").to_string();
        let session_id = body["session_ids"][0].as_str().expect("root session id").to_string();
        (task_id, session_id)
    }

    /// The tenant's executor claims the next durable command the server
    /// enqueued for it, as its gateway connection does. A step that never
    /// happens is a hang, which nextest's per-test timeout reports.
    async fn claim(&self, tenant: &ByoTenant) -> (ah_local_db::ClaimedCommand, PullRpcRequest) {
        let commands = CommandStore::new(&self.gateway);
        let connection = [OwnedExecutor::in_org(
            tenant.executor_id.clone(),
            tenant.org_id.clone(),
        )];
        let claimed = loop {
            if let Some(command) = commands
                .claim_next_for(&self.gateway_id, &connection, 60)
                .await
                .expect("the gateway login claims a hosted command")
            {
                break command;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        let envelope: serde_json::Value = serde_json::from_str(
            claimed.payload.as_deref().expect("the command carries its pull-RPC envelope"),
        )
        .expect("decode the durable command envelope");
        let request: PullRpcRequest = serde_json::from_value(
            envelope.get("request").cloned().expect("the envelope has a request"),
        )
        .expect("decode the executor-delivered request");
        self.record(format!(
            "claimed command={} executor={} org={} request={request:?}",
            claimed.command_id, claimed.executor_id, claimed.org_id
        ));
        assert_eq!(claimed.executor_id, tenant.executor_id);
        assert_eq!(claimed.org_id, tenant.org_id);
        (claimed, request)
    }

    /// Take the tenant's executor offline: its gateway lease is released, as a
    /// clean disconnect releases it. A hosted workspace route then answers
    /// `503 executor_unavailable` at once, before anything is enqueued
    /// (`hosted_workspace::require_live_executor`), and never falls back to the
    /// server's own disk. This cell's executor is played by the test, which
    /// answers no workspace command, so a route that reached it would only
    /// wait out the command timeout; the executor-backed answers themselves are
    /// `crates/ah-cli/tests/hosted_executor_workspace.rs`'s, over a real gateway.
    async fn take_offline(&self, tenant: &ByoTenant) {
        sqlx::query(
            "UPDATE public.executor_gateways SET owner_node = NULL, lease_deadline = NULL \
             WHERE executor_id = $1 AND CAST(org_id AS TEXT) = $2",
        )
        .bind(&tenant.executor_id)
        .bind(&tenant.org_id)
        .execute(&self.admin)
        .await
        .expect("release the tenant executor's gateway lease");
        self.record(format!("executor {} taken offline", tenant.executor_id));
    }

    /// Whether the tenant's executor has any command waiting for it.
    async fn has_pending_command(&self, tenant: &ByoTenant) -> bool {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM public.commands WHERE executor_id = $1 \
             AND CAST(org_id AS TEXT) = $2",
        )
        .bind(&tenant.executor_id)
        .bind(&tenant.org_id)
        .fetch_one(&self.admin)
        .await
        .expect("count the executor's commands");
        count > 0
    }

    /// The executor finishes the claimed command with `exit_code`.
    async fn complete(&self, command: &ah_local_db::ClaimedCommand, exit_code: i32) {
        let commands = CommandStore::new(&self.gateway);
        assert!(
            commands
                .mark_sent(&command.command_id, &self.gateway_id)
                .await
                .expect("the gateway marks the command sent")
        );
        let result = PullRpcResponse::AgentExited(AgentExitPayload {
            exit_code,
            stdout: format!("p1 executor ran {}", command.command_id),
            stderr: String::new(),
            output_files: Vec::new(),
        });
        commands
            .mark_succeeded(
                &command.command_id,
                Some(&serde_json::to_string(&result).expect("encode the executor result")),
                &self.gateway_id,
            )
            .await
            .expect("the gateway records the executor result");
    }

    async fn session_count(&self) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM public.sessions")
            .fetch_one(&self.admin)
            .await
            .expect("count sessions")
    }

    async fn session_status(&self, session_id: &str) -> String {
        sqlx::query_scalar("SELECT status FROM public.sessions WHERE id = $1")
            .bind(session_id)
            .fetch_one(&self.admin)
            .await
            .expect("read the session's status")
    }

    async fn task_status(&self, task_id: &str) -> String {
        sqlx::query_scalar("SELECT status FROM public.tasks WHERE id = $1")
            .bind(task_id)
            .fetch_one(&self.admin)
            .await
            .expect("read the task's status")
    }

    async fn assignment(&self, session_id: &str) -> Option<ah_local_db::HostedExecutorAssignment> {
        HostedExecutorAssignmentStore::new(&self.worker)
            .get(session_id)
            .await
            .expect("read the assignment as the restricted worker")
    }

    /// Every status the session passed through, read from the durable status
    /// events (a short `provisioning` a poll could miss is recorded there).
    async fn status_history(&self, session_id: &str) -> Vec<String> {
        let payloads: Vec<String> = sqlx::query_scalar(
            "SELECT CAST(payload AS TEXT) FROM public.session_events \
             WHERE session_id = $1 ORDER BY seq",
        )
        .bind(session_id)
        .fetch_all(&self.admin)
        .await
        .expect("read the session's events");
        payloads
            .iter()
            .filter_map(|payload| serde_json::from_str::<serde_json::Value>(payload).ok())
            .filter(|event| event["type"] == "status")
            .filter_map(|event| event["status"].as_str().map(str::to_string))
            .collect()
    }

    /// Watch the session for several local-executor polls (it polls every
    /// second) and return every status it was observed in.
    async fn watch(&self, session_id: &str) -> Vec<String> {
        let until = tokio::time::Instant::now() + Duration::from_secs(4);
        let mut observed: Vec<String> = Vec::new();
        while tokio::time::Instant::now() < until {
            let status = self.session_status(session_id).await;
            if observed.last() != Some(&status) {
                observed.push(status);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let history = self.status_history(session_id).await;
        self.record(format!(
            "session {session_id} observed={observed:?} history={history:?}"
        ));
        observed.extend(history);
        observed
    }

    /// Wait until `read` returns `want`, failing at once on a status that can
    /// only mean the wrong outcome.
    async fn wait_session(&self, session_id: &str, want: &str) {
        loop {
            let status = self.session_status(session_id).await;
            if status == want {
                return;
            }
            assert!(
                !matches!(status.as_str(), "failed" | "cancelled" | "provisioning")
                    || status == want,
                "session {session_id} reached {status} while waiting for {want}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Wait until the session's executor assignment reaches `want`.
    ///
    /// A placed session's job persists the session's terminal status first and
    /// its assignment's outcome second (`hosted_placement::run_job`), so a
    /// session already `completed` can still show a `running` assignment for a
    /// moment. Reading the assignment once right after [`Self::wait_session`]
    /// raced that second write.
    async fn wait_assignment(&self, session_id: &str, want: &str) {
        loop {
            let status = self
                .assignment(session_id)
                .await
                .unwrap_or_else(|| panic!("session {session_id} has no assignment"))
                .status;
            if status == want {
                return;
            }
            assert!(
                matches!(status.as_str(), "assigned" | "running"),
                "assignment of {session_id} reached {status} while waiting for {want}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn finish(mut self) {
        if self.server.is_some() {
            self.stop().await;
        }
        self.worker.close().await;
        self.gateway.close().await;
        teardown(&self.admin, &self.names).await;
        self.admin.close().await;
        self.fixture.release().await;
    }
}

/// Run a hosted scenario whose future is too large for a test thread's stack
/// (several server boots and restarts in one body) on a thread with room for
/// it, with its own multi-threaded runtime, re-raising its panic.
fn run_large_scenario<F, Fut>(scenario: F)
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()>,
{
    let outcome = std::thread::Builder::new()
        .name("large-hosted-scenario".to_string())
        .stack_size(64 * 1024 * 1024)
        .spawn(move || {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("build the scenario runtime")
                .block_on(scenario())
        })
        .expect("spawn the scenario thread")
        .join();
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}

/// The single-use credential reference a delivered `ExecuteAgent` carries,
/// asserting it carries no credential value beside it.
fn credential_reference_of(request: &PullRpcRequest) -> String {
    let PullRpcRequest::ExecuteAgent {
        credential_env,
        credential_files,
        credential_reference,
        ..
    } = request
    else {
        panic!("expected an agent launch: {request:?}");
    };
    assert!(
        credential_env.is_empty() && credential_files.is_empty(),
        "a durable command must carry no credential value: {request:?}"
    );
    credential_reference
        .clone()
        .unwrap_or_else(|| panic!("the command carries no credential reference: {request:?}"))
}

/// The value of credential variable `name` in a redeemed bundle.
fn bundle_env(bundle: &ah_executor_control_proto::CredentialBundle, name: &str) -> String {
    bundle
        .credential_env
        .iter()
        .find(|entry| entry.name == name)
        .map(|entry| entry.value.clone())
        .unwrap_or_else(|| panic!("the redeemed credentials carry no {name}"))
}

/// A workspace path that is absolute on this host. A hosted server never checks
/// a workspace path (it names a path on the executor), but the server before
/// Batch P1 checked `POST /api/v1/sessions` paths against its own filesystem
/// rules, and the regression has to get past that check to reproduce the leak.
fn executor_workspace(name: &str) -> String {
    std::env::temp_dir().join("p1-executor").join(name).display().to_string()
}

/// Assert a session was placed on `tenant`'s executor: a durable assignment
/// names it, under the tenant's org.
fn assert_placed_on(
    assignment: Option<&ah_local_db::HostedExecutorAssignment>,
    tenant: &ByoTenant,
    what: &str,
) {
    let assignment = assignment.unwrap_or_else(|| {
        panic!("the {what} has no hosted executor assignment: it was not placed")
    });
    assert_eq!(
        assignment.executor_id, tenant.executor_id,
        "the {what} landed on the wrong executor"
    );
    assert_eq!(
        assignment.org_id, tenant.org_id,
        "the {what} was placed under the wrong org"
    );
}

/// Assert the hosted server never ran the session itself. The local executor's
/// claim moves a session through `provisioning`, and its launch failure on the
/// hosted host ends it `failed`; a placed session only ever goes
/// `queued -> running -> completed|failed` under its executor's result.
fn assert_never_claimed_locally(observed: &[String], what: &str) {
    assert!(
        !observed.iter().any(|status| status == "provisioning"),
        "the hosted server's local executor claimed the {what}: {observed:?}"
    );
}

/// `POST /api/v1/sessions` (P1, path 1): a task-less session is placed on the
/// org's own executor, runs there, is finalized by the executor's result, and
/// never reaches the other org's executor or the hosted server's local
/// executor.
#[tokio::test(flavor = "multi_thread")]
async fn hosted_byo_post_sessions_runs_on_the_orgs_executor_never_locally() {
    let cell = ByoCell::new("p1-post-sessions", false).await;
    let workspace = executor_workspace("p1-session");
    let (status, body) = cell
        .post(
            "/api/v1/sessions",
            ByoAuth::Member(&cell.a),
            serde_json::json!({
                "prompt": "P1: a task-less hosted session",
                "workspace_path": workspace,
                "agent": {
                    "agent": {"software": "Codex", "version": "latest"},
                    "model": "p1-model",
                    "count": 1,
                    "settings": {}
                }
            }),
        )
        .await;
    assert!(
        status.is_success(),
        "create the hosted session: {status} {body}"
    );
    let session_id = body["session_id"].as_str().expect("session id").to_string();

    let observed = cell.watch(&session_id).await;
    assert_never_claimed_locally(&observed, "POST /api/v1/sessions session");
    assert_placed_on(
        cell.assignment(&session_id).await.as_ref(),
        &cell.a,
        "POST /api/v1/sessions session",
    );

    let (command, request) = cell.claim(&cell.a).await;
    match &request {
        PullRpcRequest::ExecuteAgent {
            session_id: delivered,
            agent,
            prompt,
            cwd,
            ..
        } => {
            assert_eq!(delivered.as_deref(), Some(session_id.as_str()));
            assert_eq!(agent, "codex");
            assert_eq!(prompt.as_deref(), Some("P1: a task-less hosted session"));
            assert_eq!(cwd.as_deref(), Some(workspace.as_str()));
        }
        other => panic!("the session's executor received the wrong request: {other:?}"),
    }
    assert!(
        !cell.has_pending_command(&cell.b).await,
        "another org's executor received this org's session"
    );
    cell.complete(&command, 0).await;
    cell.wait_session(&session_id, "completed").await;
    cell.wait_assignment(&session_id, "succeeded").await;

    // The other org cannot see it at all.
    let path = format!("/api/v1/sessions/{session_id}");
    let (status, _) = cell.get(&path, ByoAuth::Member(&cell.b)).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "another org read this org's session"
    );
    cell.finish().await;
}

/// SDK sub-sessions (P1, path 2): placed on the parent task's executor fleet
/// and run there, and a sub-session's outcome does not finalize the parent
/// task while the task's own session still runs. The task graph (path 3) is
/// task state on the task's executor (Batch E1): with that executor offline it
/// answers `503 executor_unavailable` and starts no node, never reading the
/// server's disk.
#[tokio::test(flavor = "multi_thread")]
async fn hosted_byo_sub_sessions_run_on_the_tasks_fleet_and_the_graph_never_falls_back_to_the_server()
 {
    let cell = ByoCell::new("p1-sub-sessions", false).await;
    let (task_id, root_id) = cell.create_task(&cell.a, "P1: the parent task").await;
    let (root_command, _) = cell.claim(&cell.a).await;
    let token = cell.sdk_token(&cell.a, &task_id);

    // A sub-session: placed on the task's executor, never claimed locally.
    let (status, body) = cell
        .post(
            &format!("/api/v1/tasks/{task_id}/sub-sessions"),
            ByoAuth::Sdk(&token),
            serde_json::json!({"role": "implementation", "prompt": "P1: a sub-session"}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "spawn the sub-session: {body}");
    let sub_id = body["id"].as_str().expect("sub-session id").to_string();
    let observed = cell.watch(&sub_id).await;
    assert_never_claimed_locally(&observed, "SDK sub-session");
    assert_placed_on(
        cell.assignment(&sub_id).await.as_ref(),
        &cell.a,
        "SDK sub-session",
    );
    let (sub_command, sub_request) = cell.claim(&cell.a).await;
    assert!(
        matches!(
            &sub_request,
            PullRpcRequest::ExecuteAgent { session_id: Some(id), cwd: Some(cwd), .. }
                if id == &sub_id && cwd == "/workspace/p1-task"
        ),
        "the sub-session must run in its task's workspace on the task's executor: {sub_request:?}"
    );
    assert!(
        !cell.has_pending_command(&cell.b).await,
        "another org's executor received work"
    );

    // The sub-session finishes; the task's own session is still running, so
    // the task is still running.
    cell.complete(&sub_command, 0).await;
    cell.wait_session(&sub_id, "completed").await;
    // The outcome is written before the task is reconciled; give a wrong
    // finalization every chance to land before reading the task.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        cell.task_status(&task_id).await,
        "running",
        "a sub-session's outcome finalized its parent task while the task's own session ran"
    );

    // A hosted task graph is task state in the task's workspace on its
    // executor (`.ah/graph/graph.json`; Batch E1), and graph-node admission
    // reads and writes it there. With that executor offline the graph answers
    // `503 executor_unavailable`, never the server's own disk, and no node
    // starts. (Served and placed over a real gateway:
    // `hosted_task_graph_nodes_are_placed_and_the_graph_lives_on_the_executor`.)
    cell.take_offline(&cell.a).await;
    let sessions_before = cell.session_count().await;
    let (status, body) = cell
        .send(
            reqwest::Method::PUT,
            &format!("/api/v1/tasks/{task_id}/graph"),
            ByoAuth::Sdk(&token),
            Some(serde_json::json!({
                "nodes": [{"id": "p1-node", "role": "implementation", "prompt": "P1: a graph node"}]
            })),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "a hosted task graph needs its executor: {body}"
    );
    assert_eq!(body["code"], "executor_unavailable", "{body}");
    assert_eq!(
        cell.session_count().await,
        sessions_before,
        "a hosted task graph without its executor started a node session"
    );
    assert_eq!(cell.task_status(&task_id).await, "running");

    // The task's own session finishes: now the task is final.
    cell.complete(&root_command, 0).await;
    cell.wait_session(&root_id, "completed").await;
    loop {
        let status = cell.task_status(&task_id).await;
        if status == "completed" {
            break;
        }
        assert_eq!(
            status, "running",
            "the task ended {status} instead of completed"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    cell.finish().await;
}

/// `409 no_matching_executor` (P1, path 2): a sub-session whose requirements
/// nothing in the task's fleet satisfies, or that has no executor at all, is
/// refused before any session exists. (A hosted task graph's nodes are placed
/// the same way, from the graph on the task's executor; see
/// `hosted_task_graph_nodes_are_placed_and_the_graph_lives_on_the_executor`.)
/// Nothing is left to run anywhere.
#[tokio::test(flavor = "multi_thread")]
async fn hosted_byo_sub_session_without_a_qualifying_executor_is_409() {
    let cell = ByoCell::new("p1-sub-session-409", false).await;
    let (task_id, _root_id) = cell.create_task(&cell.a, "P1: a task whose fleet is Linux").await;
    let token = cell.sdk_token(&cell.a, &task_id);
    let sessions_before = cell.session_count().await;

    let (status, body) = cell
        .post(
            &format!("/api/v1/tasks/{task_id}/sub-sessions"),
            ByoAuth::Sdk(&token),
            serde_json::json!({
                "role": "implementation",
                "prompt": "P1: needs Windows",
                "requires": [{"feature": "os.windows"}]
            }),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"], "no_matching_executor", "{body}");
    assert_eq!(body["unmet"][0]["name"], "os.windows", "{body}");

    // The task's executor goes away (its SVID is revoked): a sub-session with
    // no requirements has nowhere to run and is refused the same way.
    sqlx::query("UPDATE public.issued_svids SET revoked_at = $1 WHERE serial_hex = $2")
        .bind(chrono::Utc::now().timestamp() - 1)
        .bind(&cell.a.serial)
        .execute(&cell.admin)
        .await
        .expect("revoke the executor's SVID");
    let (status, body) = cell
        .post(
            &format!("/api/v1/tasks/{task_id}/sub-sessions"),
            ByoAuth::Sdk(&token),
            serde_json::json!({"role": "implementation", "prompt": "P1: no executor left"}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"], "no_matching_executor", "{body}");

    // The task's own envelope binds its own sessions: a task that requires
    // what no connected executor advertises is refused the same way.
    let (status, body) = cell
        .post(
            "/api/v1/tasks",
            ByoAuth::Member(&cell.b),
            serde_json::json!({
                "prompt": "P1: a Windows task",
                "repo": {"mode": "none"},
                "runtime": {"type": "local"},
                "output": {"format": "text", "flavor": "native"},
                "agents": [{
                    "agent": {"software": "Codex", "version": "latest"},
                    "model": "p1-model",
                    "count": 1,
                    "settings": {}
                }],
                "requires": [{"feature": "os.windows"}],
                "taskExecutor": {"engine": "native"}
            }),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"], "no_matching_executor", "{body}");

    assert_eq!(
        cell.session_count().await,
        sessions_before,
        "a refused placement must not leave a session behind"
    );
    cell.finish().await;
}

/// Read the response to ACP request `id`, skipping notifications.
async fn acp_response(
    socket: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    id: i64,
) -> serde_json::Value {
    use futures::StreamExt;
    use tokio_tungstenite::tungstenite::Message as WsMessage;
    while let Some(frame) = socket.next().await {
        if let WsMessage::Text(text) = frame.expect("ACP frame") {
            let value: serde_json::Value = serde_json::from_str(&text).expect("ACP JSON");
            if value["id"].as_i64() == Some(id) {
                return value;
            }
        }
    }
    panic!("no ACP response {id}");
}

/// ACP `session/new` (P1, path 5): the session's org is the authenticated
/// caller's, never the `tenantId` the client sends, and the session is placed
/// on that org's executor.
#[tokio::test(flavor = "multi_thread")]
async fn hosted_byo_acp_session_new_binds_the_callers_org_and_is_placed() {
    use futures::SinkExt;
    use tokio_tungstenite::tungstenite::{Message as WsMessage, client::IntoClientRequest};

    let cell = ByoCell::new("p1-acp-session-new", true).await;
    let acp_url = cell.server().acp_url.clone().expect("the ACP gateway is bound");
    let mut request = acp_url.into_client_request().expect("ACP URL");
    request.headers_mut().insert(
        "Authorization",
        cell.a.bearer.parse().expect("bearer header"),
    );
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.expect("connect ACP");
    socket
        .send(WsMessage::Text(
            serde_json::json!({"id": 1, "method": "initialize", "params": {"protocolVersion": "1.0"}})
                .to_string(),
        ))
        .await
        .expect("initialize");
    acp_response(&mut socket, 1).await;
    // A forged `tenantId`: the OTHER org's id.
    socket
        .send(WsMessage::Text(
            serde_json::json!({
                "id": 2,
                "method": "session/new",
                "params": {"prompt": "P1: an ACP session", "agent": "sonnet", "tenantId": cell.b.org_id}
            })
            .to_string(),
        ))
        .await
        .expect("session/new");
    let created = acp_response(&mut socket, 2).await;
    cell.record(format!("acp session/new -> {created}"));
    let session_id = created
        .pointer("/result/sessionId")
        .and_then(|value| value.as_str())
        .unwrap_or_else(|| panic!("ACP session/new failed: {created}"))
        .to_string();
    assert_eq!(
        created.pointer("/result/tenantId").and_then(|value| value.as_str()),
        Some(cell.a.org_id.as_str()),
        "ACP session/new took its org from the client"
    );
    let row_org: String =
        sqlx::query_scalar("SELECT CAST(org_id AS TEXT) FROM public.sessions WHERE id = $1")
            .bind(&session_id)
            .fetch_one(&cell.admin)
            .await
            .expect("read the ACP session's org");
    assert_eq!(
        row_org, cell.a.org_id,
        "the ACP session row belongs to the forged org"
    );
    let observed = cell.watch(&session_id).await;
    assert_never_claimed_locally(&observed, "ACP session");
    assert_placed_on(
        cell.assignment(&session_id).await.as_ref(),
        &cell.a,
        "ACP session",
    );
    let (command, _) = cell.claim(&cell.a).await;
    assert!(
        !cell.has_pending_command(&cell.b).await,
        "the forged org's executor received work"
    );
    cell.complete(&command, 0).await;
    cell.wait_session(&session_id, "completed").await;

    // Live membership (Batch P1 review): a member removed from the
    // organization still holds a valid, unexpired token, but no longer acts in
    // the organization over ACP, exactly as over REST.
    sqlx::query(
        "UPDATE public.org_members SET status = 'removed'          WHERE org_id = $1::uuid AND user_id = $2",
    )
    .bind(&cell.a.org_id)
    .bind(&cell.a.user_id)
    .execute(&cell.admin)
    .await
    .expect("remove the user from its organization");
    let sessions_before = cell.session_count().await;
    let mut refusals = Vec::new();
    for (id, method, params) in [
        (
            3,
            "session/new",
            serde_json::json!({"prompt": "P1: after removal", "agent": "sonnet"}),
        ),
        (4, "session/list", serde_json::json!({})),
    ] {
        socket
            .send(WsMessage::Text(
                serde_json::json!({"id": id, "method": method, "params": params}).to_string(),
            ))
            .await
            .expect("send after removal");
        let response = acp_response(&mut socket, id).await;
        cell.record(format!("removed member {method} -> {response}"));
        let refused_as_non_member = response
            .pointer("/error/data")
            .and_then(|data| data.as_str())
            .is_some_and(|data| data.contains("not an active member"));
        if !refused_as_non_member {
            refusals.push(format!("{method} answered a removed member: {response}"));
        }
    }
    let (rest_status, rest_body) = cell
        .post(
            "/api/v1/sessions",
            ByoAuth::Member(&cell.a),
            serde_json::json!({"prompt": "P1: after removal over REST"}),
        )
        .await;
    assert!(
        rest_status == StatusCode::FORBIDDEN || rest_status == StatusCode::UNAUTHORIZED,
        "the REST middleware is the reference for a removed member: {rest_status} {rest_body}"
    );
    assert!(
        refusals.is_empty(),
        "{}",
        refusals.join(
            "
"
        )
    );
    assert_eq!(
        cell.session_count().await,
        sessions_before,
        "a removed member created a session over ACP"
    );
    drop(socket);
    cell.finish().await;
}

/// An ACP WebSocket connection to a [`ByoCell`]'s gateway, authenticated with
/// `bearer` and initialized.
async fn acp_connect(
    cell: &ByoCell,
    bearer: &str,
) -> tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>> {
    use futures::SinkExt;
    use tokio_tungstenite::tungstenite::{Message as WsMessage, client::IntoClientRequest};

    let acp_url = cell.server().acp_url.clone().expect("the ACP gateway is bound");
    let mut request = acp_url.into_client_request().expect("ACP URL");
    request
        .headers_mut()
        .insert("Authorization", bearer.parse().expect("bearer header"));
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.expect("connect ACP");
    socket
        .send(WsMessage::Text(
            serde_json::json!({"id": 1, "method": "initialize", "params": {"protocolVersion": "1.0"}})
                .to_string(),
        ))
        .await
        .expect("initialize");
    acp_response(&mut socket, 1).await;
    socket
}

/// Send ACP request `id` and return its response together with every
/// notification the connection received before it.
async fn acp_exchange(
    socket: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    id: i64,
    method: &str,
    params: serde_json::Value,
) -> (serde_json::Value, Vec<String>) {
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message as WsMessage;

    socket
        .send(WsMessage::Text(
            serde_json::json!({"id": id, "method": method, "params": params}).to_string(),
        ))
        .await
        .expect("send an ACP request");
    let mut notifications = Vec::new();
    while let Some(frame) = socket.next().await {
        if let WsMessage::Text(text) = frame.expect("ACP frame") {
            let value: serde_json::Value = serde_json::from_str(&text).expect("ACP JSON");
            if value["id"].as_i64() == Some(id) {
                return (value, notifications);
            }
            notifications.push(text.to_string());
        }
    }
    panic!("no ACP response to {method} ({id})");
}

/// What an ACP response says, with the request id dropped and `session_id`
/// replaced by a placeholder, so the answers for two different session ids can
/// be compared.
fn acp_answer(response: &serde_json::Value, session_id: &str) -> String {
    serde_json::json!({"result": response.get("result"), "error": response.get("error")})
        .to_string()
        .replace(session_id, "<session>")
}

/// ACP session methods are bound to the caller's organization and principal
/// (Batch S1, item 1;
/// `specs/Hosted-Tenant-Isolation.md` §ACP tenant binding).
///
/// Org B names org A's sessions in every ACP method that takes a session id:
/// each answer must be exactly the answer a session that does not exist gets,
/// and nothing about org A's sessions may change or reach org B's connection.
/// Inside org A, a member who has not selected the owning team gets the same
/// answer for a team's session that the REST session routes give it. A member
/// removed from the organization no longer addresses even its own session.
#[tokio::test(flavor = "multi_thread")]
async fn hosted_byo_acp_session_methods_answer_another_orgs_session_as_not_found() {
    use base64::Engine as _;
    use futures::SinkExt;
    use tokio_tungstenite::tungstenite::Message as WsMessage;

    let cell = ByoCell::new("s1-acp-cross-org", true).await;

    // Org A's two kinds of session: one created over ACP (organization-level,
    // held in this replica's session cache) and its task's session (owned by
    // the team the task was created in).
    let mut a_socket = acp_connect(&cell, &cell.a.bearer).await;
    let (created, _) = acp_exchange(
        &mut a_socket,
        2,
        "session/new",
        serde_json::json!({"prompt": "S1: org A's ACP session", "agent": "sonnet"}),
    )
    .await;
    cell.record(format!("org A session/new -> {created}"));
    let a_acp_session = created
        .pointer("/result/sessionId")
        .and_then(|value| value.as_str())
        .unwrap_or_else(|| panic!("org A's ACP session/new failed: {created}"))
        .to_string();
    let (_task_id, a_task_session) = cell.create_task(&cell.a, "S1: org A's task").await;

    // The owner addresses its own session: the binding admits the caller's
    // own organization.
    let (own, _) = acp_exchange(
        &mut a_socket,
        3,
        "session/load",
        serde_json::json!({"sessionId": a_acp_session}),
    )
    .await;
    cell.record(format!("org A session/load own -> {own}"));
    assert_eq!(
        own.pointer("/result/session/id").and_then(|value| value.as_str()),
        Some(a_acp_session.as_str()),
        "the organization's owner must load its own ACP session: {own}"
    );

    let event_count = |session_id: String| {
        let admin = cell.admin.clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM public.session_events WHERE session_id = $1",
            )
            .bind(session_id)
            .fetch_one(&admin)
            .await
            .expect("count the session's events")
        }
    };
    // The task's session is placed and dispatched in the background (since
    // Batch E2 behind its task-state copy-in step); its own start (`running`,
    // and that status's event) must land before the baseline is taken, or it
    // is mistaken for a change org B made.
    let settled = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if cell.session_status(&a_task_session).await == "running"
                && event_count(a_task_session.clone()).await >= 2
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    assert!(
        settled.is_ok(),
        "org A's task session never started: status {}, {} events",
        cell.session_status(&a_task_session).await,
        event_count(a_task_session.clone()).await
    );
    let mut before = Vec::new();
    for session_id in [&a_acp_session, &a_task_session] {
        before.push((
            cell.session_status(session_id).await,
            event_count(session_id.clone()).await,
        ));
    }

    // Org B names org A's sessions in every method that takes a session id,
    // and an id no session has, and compares the answers.
    let mut b_socket = acp_connect(&cell, &cell.b.bearer).await;
    let missing = uuid::Uuid::new_v4().to_string();
    let terminal_bytes = base64::engine::general_purpose::STANDARD.encode(b"S1: org B types\n");
    let methods = [
        ("session/load", serde_json::json!({})),
        (
            "session/prompt",
            serde_json::json!({"message": "S1: org B prompts org A's session"}),
        ),
        (
            "_ah/terminal/write",
            serde_json::json!({"data": terminal_bytes}),
        ),
        (
            "_ah/terminal/follow",
            serde_json::json!({"executionId": "s1-exec", "command": "echo s1"}),
        ),
        (
            "_ah/terminal/detach",
            serde_json::json!({"executionId": "s1-exec"}),
        ),
        ("session/pause", serde_json::json!({})),
        ("session/resume", serde_json::json!({})),
        ("session/cancel", serde_json::json!({})),
    ];
    let mut differences = Vec::new();
    let mut leaked = Vec::new();
    let mut id = 10;
    for target in [&a_acp_session, &a_task_session] {
        for (method, extra) in &methods {
            let with = |session_id: &str| {
                let mut params = extra.clone();
                params["sessionId"] = serde_json::Value::String(session_id.to_string());
                params
            };
            let (foreign, foreign_notes) =
                acp_exchange(&mut b_socket, id, method, with(target.as_str())).await;
            let (absent, absent_notes) =
                acp_exchange(&mut b_socket, id + 1, method, with(missing.as_str())).await;
            id += 2;
            cell.record(format!(
                "org B {method} org A's {target} -> {foreign} | missing -> {absent}"
            ));
            if acp_answer(&foreign, target) != acp_answer(&absent, &missing) {
                differences.push(format!(
                    "{method}: org A's session answered {foreign}, a missing one {absent}"
                ));
            }
            for note in foreign_notes.iter().chain(&absent_notes) {
                if note.contains(target.as_str()) {
                    leaked.push(format!("{method}: {note}"));
                }
            }
        }
        // `session/cancel` as a notification has no answer; it must not act.
        b_socket
            .send(WsMessage::Text(
                serde_json::json!({"method": "session/cancel", "params": {"sessionId": target}})
                    .to_string(),
            ))
            .await
            .expect("send the cancel notification");
    }
    // Every notification the cancels could have produced arrives before this.
    let (_, trailing) =
        acp_exchange(&mut b_socket, id, "session/list", serde_json::json!({})).await;
    for note in &trailing {
        if note.contains(a_acp_session.as_str()) || note.contains(a_task_session.as_str()) {
            leaked.push(format!("after the cancel notifications: {note}"));
        }
    }

    let mut after = Vec::new();
    for session_id in [&a_acp_session, &a_task_session] {
        after.push((
            cell.session_status(session_id).await,
            event_count(session_id.clone()).await,
        ));
    }
    cell.record(format!("org A sessions before={before:?} after={after:?}"));

    // Inside org A: a member who selected no team is answered for the team's
    // session exactly as the REST session routes answer it, and that answer is
    // "not found".
    let member_email = format!("s1-member-{}@example.test", uniq());
    let member = create_user(&cell.admin, &member_email).await;
    add_org_member(&cell.admin, &cell.a.org_id, &member, "member").await;
    let member_bearer = bearer_for_org(&member, &member_email, &cell.a.org_id);
    let rest = cell
        .client
        .get(format!(
            "{}/api/v1/sessions/{a_task_session}",
            cell.server().base
        ))
        .header("host", "agent-harbor.com")
        .header(reqwest::header::AUTHORIZATION, &member_bearer)
        .header("X-AH-Tenant", &cell.a.org_id)
        .send()
        .await
        .expect("REST reference request");
    let rest_status = rest.status().as_u16();
    cell.record(format!(
        "org A member REST GET team session -> {rest_status} {}",
        rest.text().await.unwrap_or_default()
    ));
    let mut m_socket = acp_connect(&cell, &member_bearer).await;
    let (member_team, _) = acp_exchange(
        &mut m_socket,
        2,
        "session/load",
        serde_json::json!({"sessionId": a_task_session}),
    )
    .await;
    let (member_missing, _) = acp_exchange(
        &mut m_socket,
        3,
        "session/load",
        serde_json::json!({"sessionId": missing}),
    )
    .await;
    cell.record(format!(
        "org A member session/load team session -> {member_team} | missing -> {member_missing}"
    ));
    drop(m_socket);

    // A member removed from the organization still holds an unexpired token,
    // and no longer addresses even its own session over ACP.
    sqlx::query(
        "UPDATE public.org_members SET status = 'removed' WHERE org_id = $1::uuid AND user_id = $2",
    )
    .bind(&cell.a.org_id)
    .bind(&cell.a.user_id)
    .execute(&cell.admin)
    .await
    .expect("remove org A's owner from its organization");
    let (removed, _) = acp_exchange(
        &mut a_socket,
        4,
        "session/load",
        serde_json::json!({"sessionId": a_acp_session}),
    )
    .await;
    cell.record(format!("removed owner session/load own -> {removed}"));
    drop(a_socket);
    drop(b_socket);
    cell.finish().await;

    assert!(
        differences.is_empty(),
        "org B told org A's sessions apart from missing ones:\n{}",
        differences.join("\n")
    );
    assert!(
        leaked.is_empty(),
        "org B's connection received org A's session updates:\n{}",
        leaked.join("\n")
    );
    assert_eq!(
        after, before,
        "org B changed org A's sessions (status, event count)"
    );
    assert_eq!(
        rest_status, 404,
        "the REST reference: a member who selected no team does not address the team's session"
    );
    assert_eq!(
        acp_answer(&member_team, &a_task_session),
        acp_answer(&member_missing, &missing),
        "over ACP the member must get what REST gives it for the team's session: not found"
    );
    assert!(
        removed
            .pointer("/error/data")
            .and_then(|data| data.as_str())
            .is_some_and(|data| data.contains("not an active member")),
        "a removed member loaded its session over ACP: {removed}"
    );
}

/// Restart recovery for a task-less session (P1): a `POST /api/v1/sessions`
/// session whose server stops while its executor still runs it is finished by
/// the next server from the executor's result.
#[tokio::test(flavor = "multi_thread")]
async fn hosted_byo_task_less_session_is_recovered_after_a_restart() {
    let mut cell = ByoCell::new("p1-task-less-recovery", false).await;
    let (status, body) = cell
        .post(
            "/api/v1/sessions",
            ByoAuth::Member(&cell.a),
            serde_json::json!({
                "prompt": "P1: survives a restart",
                "workspace_path": executor_workspace("p1-recovery"),
                "agent": {
                    "agent": {"software": "Codex", "version": "latest"},
                    "model": "p1-model",
                    "count": 1,
                    "settings": {}
                }
            }),
        )
        .await;
    assert!(
        status.is_success(),
        "create the hosted session: {status} {body}"
    );
    let session_id = body["session_id"].as_str().expect("session id").to_string();
    assert_placed_on(
        cell.assignment(&session_id).await.as_ref(),
        &cell.a,
        "task-less session",
    );
    let (command, _) = cell.claim(&cell.a).await;

    cell.stop().await;
    cell.complete(&command, 0).await;
    cell.start().await;
    cell.wait_session(&session_id, "completed").await;
    cell.wait_assignment(&session_id, "succeeded").await;
    cell.finish().await;
}

/// Defence in depth (P1): in a BYO-gated hosted deployment the server's local
/// executor claims nothing at all, even a `queued` session no path placed.
#[tokio::test(flavor = "multi_thread")]
async fn hosted_byo_local_executor_claims_nothing() {
    let cell = ByoCell::new("p1-local-executor-lockout", false).await;
    // An unplaced `queued` session, written the way an unplaced creation path
    // wrote one before Batch P1. The server's executor polls its own cache and
    // the deployment's default organization (`TenantContext::default()`), so
    // the row lives in that organization: that is a row the unfixed executor
    // claimed and launched on the hosted server.
    let session_id = uuid::Uuid::new_v4().to_string();
    let default_org = ah_local_db::DEFAULT_TENANT_ID;
    sqlx::query(
        "INSERT INTO public.orgs (id, name, slug, status, plan) \
         VALUES ($1::uuid, 'P1 default org', $2, 'active', 'team') ON CONFLICT (id) DO NOTHING",
    )
    .bind(default_org)
    .bind(format!("p1-default-{}", uniq()))
    .execute(&cell.admin)
    .await
    .expect("ensure the default organization exists");
    let agent = serde_json::json!({
        "agent": {"software": "Codex", "version": "latest"},
        "model": "p1-model",
        "count": 1,
        "settings": {}
    });
    sqlx::query(
        "INSERT INTO public.sessions \
           (id, org_id, status, started_at, workspace_path, agent_config, runtime_config, \
            parent_session_ids) \
         VALUES ($1, $2::uuid, 'queued', $3, $4, $5, '{}', '[]')",
    )
    .bind(&session_id)
    .bind(default_org)
    .bind(chrono::Utc::now().to_rfc3339())
    .bind(executor_workspace("p1-unplaced"))
    .bind(agent.to_string())
    .execute(&cell.admin)
    .await
    .expect("seed an unplaced queued session");
    sqlx::query(
        "INSERT INTO public.task_launch_params (org_id, session_id, prompt, browser_automation) \
         VALUES ($1::uuid, $2, 'P1: nobody placed me', 1)",
    )
    .bind(default_org)
    .bind(&session_id)
    .execute(&cell.admin)
    .await
    .expect("seed its launch parameters");
    let observed = cell.watch(&session_id).await;
    assert!(
        observed.iter().all(|status| status == "queued"),
        "the hosted server's local executor claimed an unplaced session: {observed:?}"
    );
    cell.finish().await;
}

/// The task executor engines (P1): a hosted `manager-harness` task is placed on
/// the org's executor as the `manager-harness` agent with a working task-scoped
/// SDK credential, never run in the server process; the superseded in-server
/// `agent-harbor` loop driver is refused before anything is created.
#[tokio::test(flavor = "multi_thread")]
async fn hosted_byo_task_engines_run_on_the_orgs_executor_or_are_refused() {
    let cell = ByoCell::new("p1-task-engines", false).await;
    let tasks_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM public.tasks")
        .fetch_one(&cell.admin)
        .await
        .expect("count tasks");
    let (status, body) = cell
        .post(
            "/api/v1/tasks",
            ByoAuth::Member(&cell.a),
            serde_json::json!({
                "prompt": "P1: a loop-driver task",
                "repo": {"mode": "none"},
                "runtime": {"type": "local"},
                "workspace_path": executor_workspace("p1-loop"),
                "output": {"format": "text", "flavor": "native"},
                "agents": [{
                    "agent": {"software": "Codex", "version": "latest"},
                    "model": "p1-model",
                    "count": 1,
                    "settings": {}
                }],
                "taskExecutor": {"engine": "agent-harbor"}
            }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let rendered = body.to_string();
    assert!(
        rendered.contains("ah implement") && rendered.contains("superseded"),
        "the refusal must name the workflow commands that replace the loop driver: {body}"
    );
    let tasks_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM public.tasks")
        .fetch_one(&cell.admin)
        .await
        .expect("count tasks");
    assert_eq!(
        tasks_after, tasks_before,
        "a refused engine must create no task"
    );

    let manager_workspace = executor_workspace("p1-manager");
    let (status, body) = cell
        .post(
            "/api/v1/tasks",
            ByoAuth::Member(&cell.a),
            serde_json::json!({
                "prompt": "P1: a manager-harness task",
                "repo": {"mode": "none"},
                "runtime": {"type": "local"},
                "workspace_path": manager_workspace,
                "output": {"format": "text", "flavor": "native"},
                "agents": [{
                    "agent": {"software": "Codex", "version": "latest"},
                    "model": "p1-model",
                    "count": 1,
                    "settings": {}
                }],
                "taskExecutor": {"engine": "manager-harness"}
            }),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "create the manager-harness task: {body}"
    );
    let task_id = body["task_id"].as_str().expect("task id").to_string();
    let session_id = body["session_ids"][0].as_str().expect("manager session").to_string();
    let observed = cell.watch(&session_id).await;
    assert_never_claimed_locally(&observed, "manager-harness session");
    assert_placed_on(
        cell.assignment(&session_id).await.as_ref(),
        &cell.a,
        "manager-harness session",
    );
    let (command, request) = cell.claim(&cell.a).await;
    let PullRpcRequest::ExecuteAgent {
        agent,
        prompt,
        cwd,
        session_id: delivered,
        ..
    } = &request
    else {
        panic!("the manager harness must be delivered as an agent launch: {request:?}");
    };
    assert_eq!(agent, ah_executor_control_proto::MANAGER_HARNESS_AGENT);
    assert_eq!(delivered.as_deref(), Some(session_id.as_str()));
    assert_eq!(prompt.as_deref(), Some("P1: a manager-harness task"));
    assert_eq!(cwd.as_deref(), Some(manager_workspace.as_str()));
    // The command carries a single-use reference (Batch S2); the executor
    // redeems it for the harness's credentials over its own connection.
    let credentials = cell.redeem(&cell.a, &command, &request).await;
    let env = |name: &str| bundle_env(&credentials, name);
    assert_eq!(env("AH_TASK_ID"), task_id);
    assert_eq!(env("AH_PARENT_SESSION_ID"), session_id);
    assert!(
        env("AH_SDK_BASE_URL").ends_with("/api/v1")
            && !env("AH_SDK_BASE_URL").contains("127.0.0.1"),
        "the executor must reach the hosted API through the front door, not this host's loopback"
    );
    // The delivered credential is a working, task-scoped SDK token, minted for
    // this session's launch: its signed session claim names the placed
    // manager-harness session (`specs/Task-Orchestration-SDK.md`, "The session
    // claim"), so a deep-research ask the harness makes is attributed to it.
    let token = env("AH_SDK_TOKEN");
    let claims = cell
        .server()
        .sdk_tokens
        .validate(&token)
        .expect("the delivered SDK token verifies");
    assert_eq!(claims.task_id, task_id);
    assert_eq!(claims.org_id.as_deref(), Some(cell.a.org_id.as_str()));
    assert_eq!(
        claims.session_id.as_deref(),
        Some(session_id.as_str()),
        "the placed manager harness's SDK token must claim its own session"
    );
    let (status, budget) = cell
        .get(
            &format!("/api/v1/tasks/{task_id}/budget"),
            ByoAuth::Sdk(&token),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "the delivered SDK token must work: {budget}"
    );
    assert!(
        !cell.has_pending_command(&cell.b).await,
        "another org's executor received work"
    );

    cell.complete(&command, 0).await;
    cell.wait_session(&session_id, "completed").await;
    loop {
        let status = cell.task_status(&task_id).await;
        if status == "completed" {
            break;
        }
        assert_eq!(status, "running", "the manager-harness task ended {status}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    cell.finish().await;
}

/// An executor's credentials reach it only through a single-use reference
/// (Batch S2, item 1; `specs/Durable-Execution-State-and-HA.md` §4, "No
/// long-lived secrets in durable payloads"; `specs/Hosted-Tenant-Isolation.md`
/// design rule 14).
///
/// The durable command carries an opaque reference and no credential value or
/// name. The grant it references is bound to the command, its executor and its
/// organization, expires with the command, holds the credentials sealed with a
/// key no database holds, and stores only the reference's hash. A server
/// restart while the command waits for delivery re-mints the reference, and the
/// stopped server's no longer redeems. Another executor, another organization,
/// another command, a tampered reference and a stale one are refused without
/// spending the grant; the executor's own redemption releases the credentials
/// (a working SDK token among them) once, and a replay is refused. No table
/// ever holds the token or the reference in the clear, the finished command
/// keeps neither, and its grant is deleted. A command that finished, or whose
/// TTL ran out, before its executor redeemed redeems nothing.
#[test]
fn hosted_byo_executor_credentials_reach_the_executor_only_through_a_single_use_reference() {
    run_large_scenario(hosted_byo_executor_credentials_reach_the_executor_only_through_a_single_use_reference_scenario);
}

async fn hosted_byo_executor_credentials_reach_the_executor_only_through_a_single_use_reference_scenario()
 {
    let mut cell = ByoCell::new("s2-credential-reference", false).await;
    let (task_id, session_id) =
        cell.create_manager_task(&cell.a, "S2: a manager-harness task").await;
    let command_id = cell
        .assignment(&session_id)
        .await
        .expect("the manager session is placed")
        .command_id;

    let command_payload = |admin: AnyPool, command_id: String| async move {
        sqlx::query_scalar::<_, Option<String>>(
            "SELECT payload FROM public.commands WHERE command_id = $1",
        )
        .bind(command_id)
        .fetch_optional(&admin)
        .await
        .expect("read the durable command")
        .flatten()
    };
    type GrantRow = (
        String,
        String,
        String,
        Option<String>,
        String,
        Option<String>,
    );
    let grant_row = |admin: AnyPool, command_id: String| async move {
        sqlx::query_as::<_, GrantRow>(
            "SELECT org_id, executor_id, secret_sha256, sealed_bundle, expires_at, redeemed_at \
             FROM public.executor_credential_grants WHERE command_id = $1",
        )
        .bind(command_id)
        .fetch_optional(&admin)
        .await
        .expect("read the credential grant")
    };
    let decode_request = |payload: &str| -> PullRpcRequest {
        let envelope: serde_json::Value =
            serde_json::from_str(payload).expect("decode the durable command envelope");
        serde_json::from_value(envelope["request"].clone()).expect("decode the delivered request")
    };

    // The queued command: a reference and nothing else.
    let first_payload = loop {
        if let Some(payload) = command_payload(cell.admin.clone(), command_id.clone()).await {
            break payload;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let first_reference = credential_reference_of(&decode_request(&first_payload));
    for name in [
        "AH_SDK_TOKEN",
        "AH_TASK_ID",
        "AH_SDK_BASE_URL",
        "AH_PARENT_SESSION_ID",
    ] {
        assert!(
            !first_payload.contains(name),
            "the durable command names a credential ({name}): {first_payload}"
        );
    }
    let (grant_org, grant_executor, grant_hash, grant_sealed, grant_expires, grant_redeemed) =
        grant_row(cell.admin.clone(), command_id.clone())
            .await
            .expect("the command's credentials are granted");
    let command_expires: Option<String> =
        sqlx::query_scalar("SELECT expires_at FROM public.commands WHERE command_id = $1")
            .bind(&command_id)
            .fetch_one(&cell.admin)
            .await
            .expect("read the command's expiry");
    assert_eq!(
        grant_org, cell.a.org_id,
        "the grant is bound to the command's org"
    );
    assert_eq!(
        grant_executor, cell.a.executor_id,
        "the grant is bound to its executor"
    );
    assert_eq!(
        Some(grant_expires.as_str()),
        command_expires.as_deref(),
        "the grant expires with its command"
    );
    assert_eq!(grant_redeemed, None);
    assert_eq!(
        grant_hash,
        ah_local_db::reference_sha256(&first_reference),
        "the grant stores the reference's hash"
    );
    let grant_sealed = grant_sealed.expect("the credentials are sealed in the grant");
    assert!(!grant_sealed.contains(&first_reference));
    for name in ["AH_SDK_TOKEN", "AH_TASK_ID"] {
        assert!(
            !grant_sealed.contains(name),
            "the grant holds {name} in the clear"
        );
    }

    // The assignment row a recovering replica re-dispatches from never holds
    // the SDK token (Batch S1): the token is minted at each dispatch.
    let stored_request = |admin: AnyPool, session_id: String| async move {
        sqlx::query_scalar::<_, String>(
            "SELECT request_payload FROM public.hosted_executor_assignments WHERE session_id = $1",
        )
        .bind(session_id)
        .fetch_one(&admin)
        .await
        .expect("read the assignment's stored request")
    };
    let stored_before = stored_request(cell.admin.clone(), session_id.clone()).await;
    assert!(
        !stored_before.contains("AH_SDK_TOKEN"),
        "the assignment's stored request holds the SDK token: {stored_before}"
    );

    // A restart while the command still waits for delivery re-mints it.
    cell.stop().await;
    cell.start().await;
    let until = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        let payload = command_payload(cell.admin.clone(), command_id.clone())
            .await
            .expect("the command survives the restart");
        if payload != first_payload {
            break;
        }
        assert!(
            tokio::time::Instant::now() < until,
            "the recovered dispatch left the stopped server's reference in the queued command"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let (command, request) = cell.claim(&cell.a).await;
    let reference = credential_reference_of(&request);
    assert_ne!(
        reference, first_reference,
        "the recovered dispatch re-minted the reference"
    );

    // Refused, and nothing spent: a stale reference, another executor,
    // another organization, another command, a tampered reference.
    let refusals = [
        (
            "the stopped server's reference",
            cell.a.org_id.clone(),
            cell.a.executor_id.clone(),
            command_id.clone(),
            first_reference.clone(),
        ),
        (
            "another executor",
            cell.a.org_id.clone(),
            cell.b.executor_id.clone(),
            command_id.clone(),
            reference.clone(),
        ),
        (
            "another organization",
            cell.b.org_id.clone(),
            cell.a.executor_id.clone(),
            command_id.clone(),
            reference.clone(),
        ),
        (
            "another command",
            cell.a.org_id.clone(),
            cell.a.executor_id.clone(),
            uuid::Uuid::new_v4().to_string(),
            reference.clone(),
        ),
        (
            "a tampered reference",
            cell.a.org_id.clone(),
            cell.a.executor_id.clone(),
            command_id.clone(),
            format!("{}A", reference),
        ),
    ];
    let mut released = Vec::new();
    for (what, org, executor, command_for, presented) in &refusals {
        if cell.redeem_as(org, executor, command_for, presented).await.is_ok() {
            released.push(*what);
        }
    }
    assert!(
        released.is_empty(),
        "credentials were released to: {released:?}"
    );
    assert!(
        ah_local_db::ExecutorCredentialGrantStore::new(&cell.admin)
            .is_live(&command_id)
            .await
            .expect("read the grant"),
        "a refused redemption spent the grant"
    );

    // The executor's own redemption: the credentials, once.
    let credentials = cell
        .redeem_as(&cell.a.org_id, &cell.a.executor_id, &command_id, &reference)
        .await
        .expect("the command's own executor redeems its reference");
    let token = bundle_env(&credentials, "AH_SDK_TOKEN");
    assert_eq!(bundle_env(&credentials, "AH_TASK_ID"), task_id);
    assert_eq!(bundle_env(&credentials, "AH_PARENT_SESSION_ID"), session_id);
    assert!(bundle_env(&credentials, "AH_SDK_BASE_URL").ends_with("/api/v1"));
    let replay = cell
        .redeem_as(&cell.a.org_id, &cell.a.executor_id, &command_id, &reference)
        .await;
    assert!(
        replay.is_err(),
        "a second redemption released the credentials again"
    );
    let (status, budget) = cell
        .get(
            &format!("/api/v1/tasks/{task_id}/budget"),
            ByoAuth::Sdk(&token),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "the redeemed SDK token must work: {budget}"
    );
    let (_, _, _, burned_sealed, _, burned_at) = grant_row(cell.admin.clone(), command_id.clone())
        .await
        .expect("the redeemed grant is kept as a spent record");
    assert_eq!(
        burned_sealed, None,
        "a redeemed grant still holds its sealed credentials"
    );
    assert!(
        burned_at.is_some(),
        "a redeemed grant records when it was spent"
    );

    // No table holds the token in the clear, and none but the in-flight
    // command (whose reference is the point) holds a reference.
    let scans = [
        (
            "SELECT COALESCE(payload, '') || COALESCE(result, '') FROM public.commands",
            false,
        ),
        (
            "SELECT CAST(t AS TEXT) FROM public.executor_credential_grants t",
            true,
        ),
        (
            "SELECT request_payload FROM public.hosted_executor_assignments",
            true,
        ),
        (
            "SELECT CAST(payload AS TEXT) FROM public.session_events",
            true,
        ),
        ("SELECT CAST(t AS TEXT) FROM public.audit_events t", true),
    ];
    let mut leaked = Vec::new();
    for (scan, references_forbidden) in scans {
        let rows: Vec<Option<String>> = sqlx::query_scalar(scan)
            .fetch_all(&cell.admin)
            .await
            .unwrap_or_else(|error| panic!("scan `{scan}`: {error}"));
        for row in rows.into_iter().flatten() {
            if row.contains(token.as_str()) {
                leaked.push(format!("the SDK token in `{scan}`"));
            }
            for presented in [&reference, &first_reference] {
                if references_forbidden && row.contains(presented.as_str()) {
                    leaked.push(format!("a reference in `{scan}`"));
                }
            }
        }
    }
    assert!(
        leaked.is_empty(),
        "a secret is stored in the clear: {leaked:?}"
    );

    // The run finishes: its grant is deleted, and its command keeps no reference.
    cell.complete(&command, 0).await;
    cell.wait_session(&session_id, "completed").await;
    let until = tokio::time::Instant::now() + Duration::from_secs(60);
    while grant_row(cell.admin.clone(), command_id.clone()).await.is_some() {
        assert!(
            tokio::time::Instant::now() < until,
            "the finished command's credential grant was never deleted"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let finished = command_payload(cell.admin.clone(), command_id.clone())
        .await
        .expect("the finished command is retained");
    assert!(
        !finished.contains(&reference) && !finished.contains(&token),
        "the finished command still holds its reference or token: {finished}"
    );
    let stored_after = stored_request(cell.admin.clone(), session_id.clone()).await;
    assert!(
        !stored_after.contains("AH_SDK_TOKEN"),
        "the assignment's stored request holds the SDK token after recovery: {stored_after}"
    );
    assert!(
        finished.contains("manager-harness"),
        "the finished command keeps what it was"
    );

    // A run that ends before its executor redeems: nothing to redeem.
    let (_, ended_session) = cell.create_manager_task(&cell.a, "S2: ends unredeemed").await;
    let (ended_command, ended_request) = cell.claim(&cell.a).await;
    let ended_reference = credential_reference_of(&ended_request);
    cell.complete(&ended_command, 1).await;
    cell.wait_session(&ended_session, "failed").await;
    assert!(
        cell.redeem_as(
            &cell.a.org_id,
            &cell.a.executor_id,
            &ended_command.command_id,
            &ended_reference
        )
        .await
        .is_err(),
        "a finished command's reference was redeemed"
    );

    // A command whose TTL ran out: its grant expired with it.
    let (_, _expired_session) = cell.create_manager_task(&cell.a, "S2: expires unredeemed").await;
    let (expired_command, expired_request) = cell.claim(&cell.a).await;
    let expired_reference = credential_reference_of(&expired_request);
    let past = (chrono::Utc::now() - chrono::Duration::hours(1))
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string();
    for table in ["commands", "executor_credential_grants"] {
        sqlx::query(&format!(
            "UPDATE public.{table} SET expires_at = $1 WHERE command_id = $2"
        ))
        .bind(&past)
        .bind(&expired_command.command_id)
        .execute(&cell.admin)
        .await
        .expect("let the command's TTL run out");
    }
    assert!(
        cell.redeem_as(
            &cell.a.org_id,
            &cell.a.executor_id,
            &expired_command.command_id,
            &expired_reference
        )
        .await
        .is_err(),
        "an expired command's reference was redeemed"
    );
    cell.finish().await;
}

/// An SDK token verifies on every replica of its deployment and after a
/// restart (Batch S2, item 2;
/// issue `2026-10-14-an-sdk-token-verifies-only-on-the-server-process-that-minted-it`, fixed in `a086fb3a84`).
///
/// A token minted by one replica is accepted by a second replica of the same
/// deployment and by the first one after it restarts, because every replica
/// signs with the deployment's `AH_SDK_TOKEN_HMAC_KEY`. A replica configured
/// with another key refuses it, so the acceptance is the key's doing.
#[test]
fn hosted_byo_sdk_tokens_verify_on_every_replica_and_after_a_restart() {
    run_large_scenario(hosted_byo_sdk_tokens_verify_on_every_replica_and_after_a_restart_scenario);
}

async fn hosted_byo_sdk_tokens_verify_on_every_replica_and_after_a_restart_scenario() {
    let mut cell = ByoCell::new("s2-sdk-token-replicas", false).await;
    let (task_id, _session) = cell.create_task(&cell.a, "S2: a task the SDK reads").await;
    let token = cell.sdk_token(&cell.a, &task_id);
    let budget = format!("/api/v1/tasks/{task_id}/budget");

    let minting = cell.server().base.clone();
    let (on_minting, minting_body) = cell
        .send_to(
            &minting,
            reqwest::Method::GET,
            &budget,
            ByoAuth::Sdk(&token),
            None,
        )
        .await;
    let replica = cell.spawn_server(cell.config.clone()).await;
    let (on_replica, replica_body) = cell
        .send_to(
            &replica.base,
            reqwest::Method::GET,
            &budget,
            ByoAuth::Sdk(&token),
            None,
        )
        .await;
    cell.stop().await;
    cell.start().await;
    let (after_restart, restart_body) = cell.get(&budget, ByoAuth::Sdk(&token)).await;

    let mut foreign_config = cell.config.clone();
    foreign_config.platform.sdk_token_key =
        ah_rest_server::sdk_auth::SdkTokenKey::from_bytes(&[0x11u8; 32]);
    let foreign = cell.spawn_server(foreign_config).await;
    let (on_foreign, foreign_body) = cell
        .send_to(
            &foreign.base,
            reqwest::Method::GET,
            &budget,
            ByoAuth::Sdk(&token),
            None,
        )
        .await;
    ByoCell::stop_server(replica).await;
    ByoCell::stop_server(foreign).await;
    cell.finish().await;

    assert_eq!(
        on_minting,
        StatusCode::OK,
        "the minting replica: {minting_body}"
    );
    assert_eq!(
        on_replica,
        StatusCode::OK,
        "another replica of the deployment: {replica_body}"
    );
    assert_eq!(
        after_restart,
        StatusCode::OK,
        "the minting replica after a restart: {restart_body}"
    );
    assert_eq!(
        on_foreign,
        StatusCode::UNAUTHORIZED,
        "a server with another signing key accepted the token: {foreign_body}"
    );
}

/// ACP `session/list` lists what `GET /api/v1/sessions` lists for the same
/// caller: its organization's sessions of the team it selected and the
/// organization-level ones, never another team's (Batch S2, item 4;
/// issue `2026-10-15-acp-session-list-shows-teams-the-caller-has-not-selected`, fixed in `3c83108956`).
#[tokio::test(flavor = "multi_thread")]
async fn hosted_byo_acp_session_list_is_scoped_to_the_callers_active_team() {
    let cell = ByoCell::new("s2-acp-list-team", true).await;
    // Org A: a session of the caller's team, an organization-level one, and
    // one of a team the caller is not in. Org B: one of its own.
    let own = format!("s2-own-team-{}", uniq());
    seed_team_session_with_id(&cell.admin, &cell.a.org_id, &cell.a.team_id, &own, "s2-own").await;
    let other_email = format!("s2-other-{}@example.test", uniq());
    let other_user = create_user(&cell.admin, &other_email).await;
    add_org_member(&cell.admin, &cell.a.org_id, &other_user, "member").await;
    let other_team = uuid::Uuid::new_v4().to_string();
    create_team(
        &cell.admin,
        &cell.a.org_id,
        &other_user,
        &other_team,
        "S2 other team",
        &format!("s2-other-team-{}", uniq()),
        "active",
    )
    .await;
    let other = format!("s2-other-team-{}", uniq());
    seed_team_session_with_id(&cell.admin, &cell.a.org_id, &other_team, &other, "s2-other").await;
    let org_level = format!("s2-org-level-{}", uniq());
    sqlx::query(
        "INSERT INTO sessions (id, org_id, team_id, status, started_at) \
         VALUES ($1, $2::uuid, NULL, 'completed', NOW())",
    )
    .bind(&org_level)
    .bind(&cell.a.org_id)
    .execute(&cell.admin)
    .await
    .expect("seed an organization-level session");
    let foreign = format!("s2-foreign-{}", uniq());
    seed_team_session_with_id(
        &cell.admin,
        &cell.b.org_id,
        &cell.b.team_id,
        &foreign,
        "s2-b",
    )
    .await;

    // The other team's member works with its team's sessions on this
    // replica, so the replica's session cache holds them too.
    let other_listing = cell
        .client
        .get(format!(
            "{}/api/v1/sessions?perPage=100",
            cell.server().base
        ))
        .header("host", "agent-harbor.com")
        .header(
            reqwest::header::AUTHORIZATION,
            bearer_for_org(&other_user, &other_email, &cell.a.org_id),
        )
        .header("X-AH-Tenant", &cell.a.org_id)
        .header("X-AH-Team", &other_team)
        .send()
        .await
        .expect("the other team's member lists its sessions");
    let other_listing = other_listing.text().await.unwrap_or_default();
    cell.record(format!("other team's member REST listing: {other_listing}"));
    assert!(
        other_listing.contains(&other),
        "vacuity: the other team's member sees its team's session: {other_listing}"
    );

    let mut socket = acp_connect(&cell, &cell.a.bearer).await;
    let (listed, _) = acp_exchange(&mut socket, 2, "session/list", serde_json::json!({})).await;
    let (forged, _) = acp_exchange(
        &mut socket,
        3,
        "session/list",
        serde_json::json!({"tenantId": cell.b.org_id}),
    )
    .await;
    drop(socket);
    let (status, rest) = cell.get("/api/v1/sessions?perPage=100", ByoAuth::Member(&cell.a)).await;
    assert_eq!(status, StatusCode::OK, "the REST reference listing: {rest}");
    let ids = |items: Option<&Vec<serde_json::Value>>| -> std::collections::BTreeSet<String> {
        items
            .into_iter()
            .flatten()
            .filter_map(|item| item["id"].as_str().map(str::to_string))
            .collect()
    };
    let rest_ids = ids(rest["items"].as_array());
    cell.record(format!("rest={rest_ids:?} acp={listed} forged={forged}"));
    let acp_ids = ids(listed.pointer("/result/items").and_then(|items| items.as_array()));
    let forged_ids = ids(forged.pointer("/result/items").and_then(|items| items.as_array()));
    cell.finish().await;

    assert!(
        rest_ids.contains(&own) && rest_ids.contains(&org_level) && !rest_ids.contains(&other),
        "the REST reference changed: {rest_ids:?}"
    );
    assert!(
        acp_ids.contains(&own) && acp_ids.contains(&org_level),
        "ACP session/list lost the caller's own sessions: {acp_ids:?}"
    );
    assert!(
        !acp_ids.contains(&other),
        "ACP session/list showed a session of a team the caller has not selected: {acp_ids:?}"
    );
    assert!(
        !acp_ids.contains(&foreign),
        "ACP session/list crossed organizations"
    );
    assert_eq!(
        acp_ids, rest_ids,
        "ACP and REST list different sessions for one caller"
    );
    assert_eq!(
        forged_ids, acp_ids,
        "a client-named tenant changed the ACP listing"
    );
}

/// The notifications an ACP connection receives within `window`.
async fn acp_notifications_within(
    socket: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    window: Duration,
) -> Vec<String> {
    use futures::StreamExt;
    use tokio_tungstenite::tungstenite::Message as WsMessage;
    let mut notes = Vec::new();
    let until = tokio::time::Instant::now() + window;
    loop {
        let remaining = until.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return notes;
        }
        match tokio::time::timeout(remaining, socket.next()).await {
            Ok(Some(Ok(WsMessage::Text(text)))) => notes.push(text.to_string()),
            Ok(Some(Ok(_))) => {}
            Ok(Some(Err(_)) | None) | Err(_) => return notes,
        }
    }
}

/// An ACP subscription stops when its caller's membership is revoked (Batch
/// S2, item 5;
/// issue `2026-10-15-acp-subscriptions-keep-streaming-after-the-callers-membership-is-revoked`, fixed in `1539a99da4`).
///
/// Org A's owner subscribes to two of its sessions over ACP, and a second
/// member of the session's team subscribes to the second one. The first
/// session finishes while the owner is a member: its events reach the owner.
/// Then the owner is removed from the organization, and the second session
/// finishes: its events reach the member, so they were published, and never
/// the removed owner.
#[tokio::test(flavor = "multi_thread")]
async fn hosted_byo_acp_subscription_stops_when_the_callers_membership_is_revoked() {
    let cell = ByoCell::new("s2-acp-revoked-subscription", true).await;
    let member_email = format!("s2-member-{}@example.test", uniq());
    let member = create_user(&cell.admin, &member_email).await;
    add_org_member(&cell.admin, &cell.a.org_id, &member, "member").await;
    sqlx::query(
        "INSERT INTO team_members (id, team_id, org_id, user_id, role, status) \
         VALUES ($1, $2, $3::uuid, $4, 'member', 'active')",
    )
    .bind(format!("membership-{}", uniq()))
    .bind(&cell.a.team_id)
    .bind(&cell.a.org_id)
    .bind(&member)
    .execute(&cell.admin)
    .await
    .expect("add the member to the session's team");
    let member_bearer = bearer_for_org(&member, &member_email, &cell.a.org_id);

    let mut owner = acp_connect(&cell, &cell.a.bearer).await;
    let mut sessions = Vec::new();
    for (id, prompt) in [(2, "S2: finishes before"), (3, "S2: finishes after")] {
        let (created, _) = acp_exchange(
            &mut owner,
            id,
            "session/new",
            serde_json::json!({"prompt": prompt, "agent": "sonnet"}),
        )
        .await;
        sessions.push(
            created
                .pointer("/result/sessionId")
                .and_then(|value| value.as_str())
                .unwrap_or_else(|| panic!("ACP session/new failed: {created}"))
                .to_string(),
        );
    }
    let (before, after) = (sessions[0].clone(), sessions[1].clone());
    let mut observer = acp_connect(&cell, &member_bearer).await;
    let (loaded, _) = acp_exchange(
        &mut observer,
        2,
        "session/load",
        serde_json::json!({"sessionId": after}),
    )
    .await;
    assert_eq!(
        loaded.pointer("/result/session/id").and_then(|value| value.as_str()),
        Some(after.as_str()),
        "the team member must load the team's session: {loaded}"
    );

    // Both commands, keyed by their session.
    let mut commands = std::collections::HashMap::new();
    for _ in 0..2 {
        let (command, request) = cell.claim(&cell.a).await;
        let PullRpcRequest::ExecuteAgent {
            session_id: Some(id),
            ..
        } = &request
        else {
            panic!("an ACP session runs as an agent launch: {request:?}");
        };
        commands.insert(id.clone(), command);
    }

    // While a member: the first session's events reach the owner.
    let before_command = commands.remove(&before).expect("the first session's command");
    cell.complete(&before_command, 0).await;
    cell.wait_session(&before, "completed").await;
    let before_marker = format!("p1 executor ran {}", before_command.command_id);
    let mut owner_saw_before = false;
    let until = tokio::time::Instant::now() + Duration::from_secs(30);
    while !owner_saw_before && tokio::time::Instant::now() < until {
        owner_saw_before = acp_notifications_within(&mut owner, Duration::from_millis(500))
            .await
            .iter()
            .any(|note| note.contains(&before_marker));
    }

    // Revoked: the owner leaves the organization.
    sqlx::query(
        "UPDATE public.org_members SET status = 'removed' WHERE org_id = $1::uuid AND user_id = $2",
    )
    .bind(&cell.a.org_id)
    .bind(&cell.a.user_id)
    .execute(&cell.admin)
    .await
    .expect("remove the owner from its organization");
    // Longer than the subscription's re-verification interval.
    tokio::time::sleep(Duration::from_millis(1_500)).await;

    let after_command = commands.remove(&after).expect("the second session's command");
    cell.complete(&after_command, 0).await;
    cell.wait_session(&after, "completed").await;
    let after_marker = format!("p1 executor ran {}", after_command.command_id);
    let mut observer_saw_after = false;
    let until = tokio::time::Instant::now() + Duration::from_secs(30);
    while !observer_saw_after && tokio::time::Instant::now() < until {
        observer_saw_after = acp_notifications_within(&mut observer, Duration::from_millis(500))
            .await
            .iter()
            .any(|note| note.contains(&after_marker));
    }
    let owner_after = acp_notifications_within(&mut owner, Duration::from_secs(3)).await;
    cell.record(format!(
        "owner saw before={owner_saw_before} observer saw after={observer_saw_after} \
         owner after revocation={owner_after:?}"
    ));
    drop(owner);
    drop(observer);
    cell.finish().await;

    assert!(
        owner_saw_before,
        "the owner's subscription delivered nothing while it was a member"
    );
    assert!(
        observer_saw_after,
        "the second session's events were never published to a subscriber"
    );
    let leaked: Vec<&String> =
        owner_after.iter().filter(|note| note.contains(after.as_str())).collect();
    assert!(
        leaked.is_empty(),
        "a removed member's subscription kept streaming the session: {leaked:?}"
    );
}

/// The model's snippet in [`hosted_byo_manager_harness_spawns_a_placed_sub_session_through_the_sdk`]:
/// one sub-session, written against the manager prompt's `m` global.
const S2_HARNESS_SNIPPET: &str = "const session = await m.createSession({ \
     prompt: 'S2: a sub-session the manager harness spawned', role: 'implementation' });\n\
     console.log('spawned ' + session.id);\n\
     m.done({ status: 'solved', summary: 'spawned ' + session.id });";

/// Bundle the product's manager harness CLI
/// (`packages/workspace-manager-harness/src/cli.ts`) into one runnable
/// script, as an executor install ships it. A missing toolchain fails the
/// test; it never passes vacuously.
fn bundle_manager_harness(
    nodejs: &ah_core::nodejs_interpreter::NodejsCommand,
    out: &std::path::Path,
) -> std::path::PathBuf {
    let repository = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let esbuild = repository.join("node_modules/esbuild/bin/esbuild");
    assert!(
        esbuild.is_file(),
        "the manager harness is bundled with esbuild from the repository's node_modules \
         ({}); install the JavaScript dependencies (`yarn install`)",
        esbuild.display()
    );
    let script = out.join("manager-harness.mjs");
    let output = std::process::Command::new(&nodejs.path)
        .envs(nodejs.env_vars.iter().map(|(key, value)| (key, value)))
        .arg(&esbuild)
        .arg("packages/workspace-manager-harness/src/cli.ts")
        .args(["--bundle", "--platform=node", "--format=esm"])
        .arg(format!("--outfile={}", script.display()))
        .current_dir(&repository)
        .reliable_output()
        .expect("run esbuild");
    assert!(
        output.status.success() && script.is_file(),
        "bundle the manager harness: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    script
}

/// The manager harness creates its sessions on a hosted server (Batch S2,
/// item 3; issue `2026-10-10-the-manager-harness-cannot-create-sessions-on-a-hosted-server`, fixed in `f1d1b9a05a`).
///
/// A hosted `manager-harness` task is placed on org A's executor. The
/// executor redeems the command's credential reference and runs the product's
/// harness CLI exactly as it launches it
/// (`ah_core::task_executor::manager_harness_invocation`, the redeemed
/// credentials exported to the process), against a scripted model whose one
/// snippet spawns a sub-session. The harness authenticates with its SDK
/// token, spawns through the SDK route, and finishes `solved`; the
/// sub-session belongs to the task, is placed on org A's executor and waits
/// for it there, and org B's executor receives nothing.
#[test]
fn hosted_byo_manager_harness_spawns_a_placed_sub_session_through_the_sdk() {
    run_large_scenario(
        hosted_byo_manager_harness_spawns_a_placed_sub_session_through_the_sdk_scenario,
    );
}

async fn hosted_byo_manager_harness_spawns_a_placed_sub_session_through_the_sdk_scenario() {
    let work = tempfile::tempdir().expect("harness work directory");
    let nodejs = ah_core::nodejs_interpreter::find_nodejs_interpreter(
        &ah_domain_types::NodejsInterpreter::Auto,
    )
    .expect("the manager harness runs on Node.js; none was found");
    let script = bundle_manager_harness(&nodejs, work.path());

    // The scripted model the harness talks to.
    let llm_requests = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let model = {
        let llm_requests = Arc::clone(&llm_requests);
        Router::new().route(
            "/v1/chat/completions",
            axum::routing::post(move || {
                let llm_requests = Arc::clone(&llm_requests);
                async move {
                    llm_requests.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    axum::Json(serde_json::json!({
                        "choices": [{"message": {"role": "assistant", "content": S2_HARNESS_SNIPPET}}]
                    }))
                }
            }),
        )
    };
    let model_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind the scripted model");
    let llm_endpoint = format!(
        "http://{}",
        model_listener.local_addr().expect("model address")
    );
    let model_server = tokio::spawn(async move {
        let _ = axum::serve(model_listener, model).await;
    });

    let mut cell = ByoCell::new("s2-manager-harness-e2e", false).await;
    // The executor reaches the hosted API through the front door, which in
    // this test is the served server itself: its loopback host is an origin
    // ingress host, as the edge's origin host is in production.
    cell.stop().await;
    cell.config.platform.front_door_origin_hosts = vec!["127.0.0.1".to_string()];
    cell.start().await;

    let task_prompt = "S2: spawn one sub-session";
    let (task_id, manager_session) = cell.create_manager_task(&cell.a, task_prompt).await;
    let (manager_command, request) = cell.claim(&cell.a).await;
    let PullRpcRequest::ExecuteAgent { agent, cwd, .. } = &request else {
        panic!("the manager harness must be delivered as an agent launch: {request:?}");
    };
    assert_eq!(agent, ah_executor_control_proto::MANAGER_HARNESS_AGENT);
    let workspace = cwd.clone().expect("the harness runs in the task's workspace");
    let credentials = cell.redeem(&cell.a, &manager_command, &request).await;
    assert_eq!(
        bundle_env(&credentials, "AH_SDK_BASE_URL"),
        ah_rest_server::hosted_placement::executor_api_base_url(&cell.config),
        "the harness is given the front door's API"
    );
    // Where the network routes the front door's API in this test.
    let api_url = format!("{}/api/v1", cell.server().base);
    std::fs::create_dir_all(&workspace).expect("the task's workspace exists on the executor");

    let invocation = ah_core::task_executor::manager_harness_invocation(
        &nodejs,
        &script,
        task_prompt,
        std::path::Path::new(&workspace),
        &api_url,
        Some(&llm_endpoint),
        Some(&bundle_env(&credentials, "AH_PARENT_SESSION_ID")),
    );
    let stdout_log = work.path().join("harness.stdout.log");
    let stderr_log = work.path().join("harness.stderr.log");
    let mut harness = tokio::process::Command::new(&invocation.program);
    harness
        .args(&invocation.args)
        .envs(invocation.env.iter().map(|(key, value)| (key, value)))
        .current_dir(&workspace)
        .stdout(std::fs::File::create(&stdout_log).expect("harness stdout log"))
        .stderr(std::fs::File::create(&stderr_log).expect("harness stderr log"));
    // The executor exports the redeemed credentials to the harness, and the
    // front door's API resolves to this test server.
    for entry in &credentials.credential_env {
        harness.env(&entry.name, &entry.value);
    }
    harness.env("AH_SDK_BASE_URL", &api_url);
    let status = tokio::time::timeout(
        Duration::from_secs(120),
        harness.spawn().expect("spawn the manager harness").wait(),
    )
    .await
    .expect("the manager harness finishes")
    .expect("wait for the manager harness");
    let stdout = std::fs::read_to_string(&stdout_log).unwrap_or_default();
    let stderr = std::fs::read_to_string(&stderr_log).unwrap_or_default();
    cell.record(format!(
        "harness exit={status:?} stdout={stdout} stderr={stderr} model requests={}",
        llm_requests.load(std::sync::atomic::Ordering::SeqCst)
    ));

    let sub_sessions: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM public.sessions WHERE task_id = $1 AND id <> $2 ORDER BY id",
    )
    .bind(&task_id)
    .bind(&manager_session)
    .fetch_all(&cell.admin)
    .await
    .expect("read the task's sessions");
    let placed_on = match sub_sessions.first() {
        Some(sub) => cell.assignment(sub).await,
        None => None,
    };
    let sub_delivery = if sub_sessions.is_empty() {
        None
    } else {
        let (sub_command, sub_request) = cell.claim(&cell.a).await;
        let PullRpcRequest::ExecuteAgent { session_id, .. } = &sub_request else {
            panic!("the sub-session must be delivered as an agent launch: {sub_request:?}");
        };
        let delivered = session_id.clone();
        cell.complete(&sub_command, 0).await;
        delivered
    };
    let other_org_received = cell.has_pending_command(&cell.b).await;
    let org_a = (cell.a.org_id.clone(), cell.a.executor_id.clone());
    cell.complete(&manager_command, 0).await;
    cell.wait_session(&manager_session, "completed").await;
    cell.finish().await;
    model_server.abort();

    assert!(
        status.success(),
        "the manager harness failed: {status:?}\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("Status: solved"),
        "the harness did not finish its task: {stdout}"
    );
    assert_eq!(
        sub_sessions.len(),
        1,
        "the harness must create exactly one sub-session of its task: {sub_sessions:?}"
    );
    let placed_on = placed_on.expect("the sub-session has no hosted executor assignment");
    assert_eq!(
        (placed_on.org_id, placed_on.executor_id),
        org_a,
        "the sub-session must be placed on org A's executor"
    );
    assert_eq!(
        sub_delivery.as_deref(),
        sub_sessions.first().map(String::as_str),
        "org A's executor must be the one that receives the sub-session"
    );
    assert!(!other_org_received, "another org's executor received work");
}

/// Session branches (P1, Batch E1): a hosted branch never materializes its
/// parent's snapshot on the hosted server and never creates a session the
/// server could run. Its snapshot is resolved against the parent's timeline
/// (the registry of the snapshots the parent's executor holds), after the
/// parent is authorized (another org gets `404`): a snapshot that is not there
/// is `404` before anything is forked or placed.
#[tokio::test(flavor = "multi_thread")]
async fn hosted_byo_session_branch_never_runs_or_materializes_on_the_server() {
    let cell = ByoCell::new("p1-session-branch", false).await;
    let (_task_id, root_id) = cell.create_task(&cell.a, "P1: a task to branch").await;
    let sessions_before = cell.session_count().await;
    for path in ["branch", "session-branch"] {
        let uri = format!("/api/v1/sessions/{root_id}/{path}");
        let (status, body) = cell
            .post(
                &uri,
                ByoAuth::Member(&cell.b),
                serde_json::json!({"momentId": "p1-moment", "snapshotId": "p1-snapshot"}),
            )
            .await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "another org branched {path}: {body}"
        );
        let (status, body) = cell
            .post(
                &uri,
                ByoAuth::Member(&cell.a),
                serde_json::json!({"momentId": "p1-moment", "snapshotId": "p1-snapshot"}),
            )
            .await;
        // A hosted branch resolves its snapshot against the parent's timeline
        // (the registry of the snapshots its executor holds) and forks it on
        // that executor; this parent has none, so nothing is materialized or
        // placed anywhere (Batch E1). A branch that forks and runs on the
        // parent's executor over a real gateway:
        // `hosted_snapshots_seek_and_branches_run_on_the_parents_executor`.
        assert_eq!(status, StatusCode::NOT_FOUND, "hosted {path}: {body}");
        assert!(body.to_string().contains("snapshot"), "{body}");
    }
    assert_eq!(
        cell.session_count().await,
        sessions_before,
        "a hosted branch must not leave a session behind"
    );
    cell.finish().await;
}

/// Atomic placement (P1): the session row, its launch parameters and its
/// executor assignment are one transaction. When the assignment cannot be
/// written, no session is left behind — not even an unplaced `queued` one.
#[tokio::test(flavor = "multi_thread")]
async fn hosted_byo_failed_assignment_leaves_no_session() {
    let cell = ByoCell::new("p1-atomic-placement", false).await;
    // Every assignment insert fails, as a lost connection or a constraint
    // would fail it, after the session row was written in the same request.
    sqlx::raw_sql(
        "CREATE FUNCTION public.p1_refuse_assignment() RETURNS trigger LANGUAGE plpgsql AS \
         $p1$ BEGIN RAISE EXCEPTION 'p1: assignment refused'; END $p1$; \
         CREATE TRIGGER p1_refuse_assignment BEFORE INSERT ON public.hosted_executor_assignments \
         FOR EACH ROW EXECUTE FUNCTION public.p1_refuse_assignment()",
    )
    .execute(&cell.admin)
    .await
    .expect("install the assignment failure");
    let sessions_before = cell.session_count().await;
    let launch_params_before: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM public.task_launch_params")
            .fetch_one(&cell.admin)
            .await
            .expect("count launch parameters");
    let (status, body) = cell
        .post(
            "/api/v1/sessions",
            ByoAuth::Member(&cell.a),
            serde_json::json!({
                "prompt": "P1: the assignment will fail",
                "workspace_path": executor_workspace("p1-atomic"),
                "agent": {
                    "agent": {"software": "Codex", "version": "latest"},
                    "model": "p1-model",
                    "count": 1,
                    "settings": {}
                }
            }),
        )
        .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert_eq!(
        cell.session_count().await,
        sessions_before,
        "a failed assignment left a session row behind"
    );
    let launch_params_after: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM public.task_launch_params")
            .fetch_one(&cell.admin)
            .await
            .expect("count launch parameters");
    assert_eq!(
        launch_params_after, launch_params_before,
        "a failed assignment left launch parameters behind"
    );
    cell.finish().await;
}

/// A hosted server never reads or writes its own filesystem for a tenant (P1,
/// Batch E1): a hosted session's workspace path names a directory on its
/// executor, so the snapshot, moment, checkpoint and seek routes and
/// `POST /api/v1/snapshots` are served by that executor, after authorizing the
/// caller, and with the executor offline answer `503 executor_unavailable`
/// (a seek, which resolves against the session's timeline first, `404`), never
/// falling back to the server's disk. Before P1, a member of any organization
/// could name a server directory as a task's workspace and read it back
/// through the snapshot's manifest and blobs, and write next to it through a
/// seek.
#[tokio::test(flavor = "multi_thread")]
async fn hosted_byo_session_snapshots_never_touch_the_servers_filesystem() {
    let cell = ByoCell::new("p1-server-filesystem", false).await;
    let server_dir = tempfile::tempdir().expect("a directory on the hosted server");
    std::fs::write(
        server_dir.path().join("server-secret.txt"),
        "p1-server-only-secret",
    )
    .expect("write a server-only file");
    let server_path = server_dir.path().display().to_string();
    let (status, body) = cell
        .post(
            "/api/v1/tasks",
            ByoAuth::Member(&cell.a),
            serde_json::json!({
                "prompt": "P1: a task whose workspace names a server directory",
                "repo": {"mode": "none"},
                "runtime": {"type": "local"},
                "workspace_path": server_path,
                "output": {"format": "text", "flavor": "native"},
                "agents": [{
                    "agent": {"software": "Codex", "version": "latest"},
                    "model": "p1-model",
                    "count": 1,
                    "settings": {}
                }],
                "taskExecutor": {"engine": "native"}
            }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let session_id = body["session_ids"][0].as_str().expect("session id").to_string();
    let routes = [
        (
            format!("/api/v1/sessions/{session_id}/fs-snapshots"),
            serde_json::json!({"label": "p1"}),
        ),
        (
            format!("/api/v1/sessions/{session_id}/moments"),
            serde_json::json!({"label": "p1"}),
        ),
        (
            format!("/api/v1/sessions/{session_id}/checkpoint"),
            serde_json::json!({"message": "p1"}),
        ),
        (
            format!("/api/v1/sessions/{session_id}/seek"),
            serde_json::json!({"ts": 0}),
        ),
        (
            "/api/v1/snapshots".to_string(),
            serde_json::json!({"sessionId": session_id}),
        ),
    ];
    // Naming the session's path directly does not let it be snapshotted either:
    // a hosted session's workspace is not a server workspace the tenant owns.
    let (status, body) = cell
        .post(
            "/api/v1/snapshots",
            ByoAuth::Member(&cell.a),
            serde_json::json!({"workspacePath": server_path, "name": "p1"}),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "a hosted session's path became a server workspace a tenant can snapshot: {body}"
    );
    // A hosted session's snapshots are taken on its executor (Batch E1); with
    // the executor offline the routes answer 503 and never fall back to the
    // server's own disk. A seek resolves against the session's timeline first,
    // which holds no snapshot. (Taken, read, seeked and branched over a real
    // gateway: `hosted_snapshots_seek_and_branches_run_on_the_parents_executor`.)
    cell.take_offline(&cell.a).await;
    for (uri, request) in &routes {
        let (status, body) = cell.post(uri, ByoAuth::Member(&cell.a), request.clone()).await;
        let expected = if uri.ends_with("/seek") {
            StatusCode::NOT_FOUND
        } else {
            StatusCode::SERVICE_UNAVAILABLE
        };
        assert_eq!(
            status, expected,
            "{uri} must not touch the hosted server's filesystem: {body}"
        );
        if uri.starts_with("/api/v1/sessions/") {
            let (status, body) = cell.post(uri, ByoAuth::Member(&cell.b), request.clone()).await;
            assert_eq!(
                status,
                StatusCode::NOT_FOUND,
                "another org reached {uri}: {body}"
            );
        }
    }
    let (status, timeline) = cell
        .get(
            &format!("/api/v1/sessions/{session_id}/timeline"),
            ByoAuth::Member(&cell.a),
        )
        .await;
    assert!(
        !timeline.to_string().contains("server-secret.txt"),
        "a server file reached the tenant's timeline ({status}): {timeline}"
    );
    assert!(
        !server_dir.path().parent().expect("parent").join(".ah-session-seek").exists(),
        "a seek wrote next to the server directory"
    );
    cell.finish().await;
}

/// A git checkout on the hosted server holding a committed file, a modified
/// file and an untracked file that only the server may read.
fn server_git_checkout() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("a directory on the hosted server");
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args([
                "-c",
                "user.name=P1 Review",
                "-c",
                "user.email=p1@example.test",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .reliable_output()
            .expect("run git on the server checkout");
        assert!(output.status.success(), "git {args:?}: {output:?}");
    };
    git(&["init", "-q"]);
    std::fs::write(dir.path().join("tracked.txt"), "committed\n").expect("write tracked");
    git(&["add", "tracked.txt"]);
    git(&["commit", "-q", "-m", "server checkout"]);
    std::fs::write(
        dir.path().join("tracked.txt"),
        "committed\np1-server-only-diff-secret\n",
    )
    .expect("modify tracked");
    std::fs::write(
        dir.path().join("server-secret.txt"),
        "p1-server-only-untracked-secret\n",
    )
    .expect("write untracked");
    std::fs::write(
        dir.path().join("server.milestones.org"),
        "* p1-server-only-milestone-secret
",
    )
    .expect("write a server milestone file");
    dir
}

/// The index of `dir`'s checkout, which a server-side diff must not touch.
fn git_index_bytes(dir: &std::path::Path) -> Vec<u8> {
    std::fs::read(dir.join(".git").join("index")).expect("read the checkout's index")
}

/// Every ref of `dir`'s checkout, which a server-side session Git inspection
/// (`session_git`, which pins its endpoints with `git update-ref`) must not
/// touch.
fn git_refs(dir: &std::path::Path) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["for-each-ref", "--format=%(refname) %(objectname)"])
        .reliable_output()
        .expect("list the checkout's refs");
    assert!(output.status.success(), "git for-each-ref: {output:?}");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Review of Batch P1: the task- and session-workspace routes outside the
/// snapshot family never read or write the hosted server's own filesystem at a
/// tenant-chosen path. Each route below did, at a hosted task's or session's
/// unvalidated workspace path: the task diff ran `git diff` (and `git add -N`)
/// in it and returned the diff, the milestones route walked it and returned
/// its milestone files, resolve-path walked it, the git-worktree
/// fallback of the session file/diff routes read it, the list filters and the
/// semantic-search ownership rule probed it, a sub-session's named worktree ran
/// git in it, and the editor stash and feedback content wrote under it.
#[tokio::test(flavor = "multi_thread")]
async fn hosted_byo_workspace_routes_never_touch_the_servers_filesystem() {
    let cell = ByoCell::new("p1-review-server-filesystem", false).await;
    let checkout = server_git_checkout();
    let server_path = checkout.path().display().to_string();
    let encoded_path = urlencoding::encode(&server_path).into_owned();
    let index_before = git_index_bytes(checkout.path());
    let refs_before = git_refs(checkout.path());
    let leaked = |body: &serde_json::Value| {
        let text = body.to_string();
        text.contains("p1-server-only") || text.contains("server-secret.txt")
    };

    // A hosted task and a task-less session whose workspace names the checkout.
    let (status, body) = cell
        .post(
            "/api/v1/tasks",
            ByoAuth::Member(&cell.a),
            serde_json::json!({
                "prompt": "P1 review: a task whose workspace names a server checkout",
                "repo": {"mode": "none"},
                "runtime": {"type": "local"},
                "workspace_path": server_path,
                "output": {"format": "text", "flavor": "native"},
                "agents": [{
                    "agent": {"software": "Codex", "version": "latest"},
                    "model": "p1-model",
                    "count": 1,
                    "settings": {}
                }],
                "taskExecutor": {"engine": "native"}
            }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let task_id = body["task_id"].as_str().expect("task id").to_string();
    let session_id = body["session_ids"][0].as_str().expect("session id").to_string();

    // A session row no path placed (no assignment, so no executor route):
    // the file and diff routes then reach their git-worktree fallback.
    let unrouted = uuid::Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO public.sessions \
           (id, org_id, status, started_at, workspace_path, agent_config, runtime_config, \
            parent_session_ids) \
         VALUES ($1, $2::uuid, 'completed', $3, $4, $5, '{}', '[]')",
    )
    .bind(&unrouted)
    .bind(&cell.a.org_id)
    .bind(chrono::Utc::now().to_rfc3339())
    .bind(&server_path)
    .bind(
        serde_json::json!({
            "agent": {"software": "Codex", "version": "latest"},
            "model": "p1-model",
            "count": 1,
            "settings": {}
        })
        .to_string(),
    )
    .execute(&cell.admin)
    .await
    .expect("seed an unrouted session of org a");

    // Batch E1: the routes that read or write a task's or session's workspace
    // are served by its executor. Every task this test needs is created first,
    // then org A's executor goes offline: each such route answers
    // `503 executor_unavailable` and never falls back to the server's disk.
    // (Their executor-backed answers, over a real gateway:
    // `crates/ah-cli/tests/hosted_executor_workspace.rs`.) The routes that
    // still have no executor to ask (an unplaced session's git fallback, the
    // `workspacePath` filters) keep answering `501`.
    let shared_root = tempfile::tempdir().expect("a server directory");
    let shared_path = shared_root.path().join("p1-shared-task-state");
    let shared = shared_path.display().to_string();
    let mut shared_tasks = Vec::new();
    for tenant in [&cell.a, &cell.b] {
        let (status, body) = cell
            .post(
                "/api/v1/tasks",
                ByoAuth::Member(tenant),
                serde_json::json!({
                    "prompt": "P1 review: hosted task state at a shared path",
                    "repo": {"mode": "none"},
                    "runtime": {"type": "local"},
                    "workspace_path": shared,
                    "output": {"format": "text", "flavor": "native"},
                    "agents": [{
                        "agent": {"software": "Codex", "version": "latest"},
                        "model": "p1-model",
                        "count": 1,
                        "settings": {}
                    }],
                    "taskExecutor": {"engine": "native"}
                }),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        shared_tasks.push(body["task_id"].as_str().expect("task id").to_string());
    }
    // The loop-state projections of the task routes are absent, never read
    // from whatever this server holds at the task's path.
    let planted = tempfile::tempdir().expect("a server directory with loop state");
    let loop_dir = planted.path().join(".ah").join("loop-state");
    std::fs::create_dir_all(&loop_dir).expect("create planted loop state");
    std::fs::write(
        loop_dir.join("loop-state.json"),
        r#"{"phase":"p1-server-only-phase","sessionIds":["p1-server-only-session"]}"#,
    )
    .expect("plant loop state");
    std::fs::write(
        loop_dir.join("feature-catalog.json"),
        r#"[{"id":"p1","name":"p1-server-only-feature","description":"","status":"proposed","priority":"p1","complexity":"low"}]"#,
    )
    .expect("plant a feature catalog");
    let (status, body) = cell
        .post(
            "/api/v1/tasks",
            ByoAuth::Member(&cell.a),
            serde_json::json!({
                "prompt": "P1 review: a task over a server directory with loop state",
                "repo": {"mode": "none"},
                "runtime": {"type": "local"},
                "workspace_path": planted.path().display().to_string(),
                "output": {"format": "text", "flavor": "native"},
                "agents": [{
                    "agent": {"software": "Codex", "version": "latest"},
                    "model": "p1-model",
                    "count": 1,
                    "settings": {}
                }],
                "taskExecutor": {"engine": "native"}
            }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let planted_task = body["task_id"].as_str().expect("task id").to_string();
    cell.take_offline(&cell.a).await;
    cell.take_offline(&cell.b).await;
    let offline = [
        (
            reqwest::Method::GET,
            format!("/api/v1/tasks/{task_id}/diff"),
            None,
        ),
        (
            reqwest::Method::GET,
            format!("/api/v1/tasks/{task_id}/milestones"),
            None,
        ),
        (
            reqwest::Method::POST,
            format!("/api/v1/sessions/{session_id}/resolve-path"),
            Some(serde_json::json!({"token": "server-secret.txt"})),
        ),
        (
            reqwest::Method::POST,
            format!("/api/v1/sessions/{session_id}/stash?path=notes.txt&editor_pid=4242"),
            Some(serde_json::json!("p1 stash")),
        ),
    ];
    let mut violations = Vec::new();
    for (method, uri, request) in &offline {
        let (status, body) = cell
            .send(
                method.clone(),
                uri,
                ByoAuth::Member(&cell.a),
                request.clone(),
            )
            .await;
        if status != StatusCode::SERVICE_UNAVAILABLE
            || body["code"] != "executor_unavailable"
            || leaked(&body)
        {
            violations.push(format!("{method} {uri} -> {status} {body}"));
        }
    }
    let refused = [
        (
            reqwest::Method::GET,
            format!("/api/v1/sessions/{unrouted}/diff"),
            None,
        ),
        (
            reqwest::Method::GET,
            format!("/api/v1/sessions/{unrouted}/files"),
            None,
        ),
        (
            reqwest::Method::GET,
            format!("/api/v1/sessions/{unrouted}/files/content/server-secret.txt"),
            None,
        ),
        (
            reqwest::Method::GET,
            format!("/api/v1/snapshots?workspacePath={encoded_path}"),
            None,
        ),
        (
            reqwest::Method::GET,
            format!("/api/v1/branches?workspacePath={encoded_path}"),
            None,
        ),
    ];
    // Every route is exercised before anything is asserted, so a failure names
    // every route that still reaches the server's filesystem, not the first.
    for (method, uri, request) in &refused {
        let (status, body) = cell
            .send(
                method.clone(),
                uri,
                ByoAuth::Member(&cell.a),
                request.clone(),
            )
            .await;
        if status != StatusCode::NOT_IMPLEMENTED || leaked(&body) {
            violations.push(format!("{method} {uri} -> {status} {body}"));
        }
    }

    // A session's workspace path is not an index the tenant may open.
    let (status, body) = cell
        .get(
            &format!("/api/v1/semantic-search/status?workspace_path={encoded_path}"),
            ByoAuth::Member(&cell.a),
        )
        .await;
    if status != StatusCode::NOT_FOUND {
        violations.push(format!("semantic-search status -> {status} {body}"));
    }

    // A sub-session's named worktree is checked with git on the task's
    // executor, never on the server: offline, 503.
    let token = cell.sdk_token(&cell.a, &task_id);
    let (status, body) = cell
        .post(
            &format!("/api/v1/tasks/{task_id}/sub-sessions"),
            ByoAuth::Sdk(&token),
            serde_json::json!({
                "role": "implementation",
                "prompt": "P1 review: a named worktree",
                "workspace": {"path": server_path}
            }),
        )
        .await;
    if status != StatusCode::SERVICE_UNAVAILABLE || body["code"] != "executor_unavailable" {
        violations.push(format!("sub-session workspace path -> {status} {body}"));
    }

    // Feedback content is never written under the task's workspace path.
    let feedback_id: i64 = sqlx::query_scalar(
        "INSERT INTO feedback_requests (task_id, feedback_type, question, status, org_id) \
         VALUES ($1, 'question', 'P1 review?', 'pending', $2::uuid) RETURNING id::bigint",
    )
    .bind(&task_id)
    .bind(&cell.a.org_id)
    .fetch_one(&cell.admin)
    .await
    .expect("seed a feedback request of the hosted task");
    let (status, body) = cell
        .send(
            reqwest::Method::PUT,
            &format!("/api/v1/tasks/{task_id}/feedback/{feedback_id}/content/note.txt"),
            ByoAuth::Member(&cell.a),
            Some(serde_json::json!("p1 feedback")),
        )
        .await;
    cell.record(format!("feedback content PUT -> {status} {body}"));

    // Hosted task state: org A writes through a hosted task whose workspace
    // names a server path, org B reads through its own task naming the SAME
    // path. Each is its task's executor's (offline here: 503); the server path
    // is never created.
    let token_a = cell.sdk_token(&cell.a, &shared_tasks[0]);
    let token_b = cell.sdk_token(&cell.b, &shared_tasks[1]);
    let (task_a, task_b) = (&shared_tasks[0], &shared_tasks[1]);
    let writes = [
        (
            reqwest::Method::PUT,
            format!("/api/v1/tasks/{task_a}/memory/notes.md"),
            serde_json::json!({"content": "p1-org-a-private-memory"}),
        ),
        (
            reqwest::Method::PUT,
            format!("/api/v1/tasks/{task_a}/loop-state"),
            serde_json::json!({"note": "p1-org-a-private-loop-state"}),
        ),
        (
            reqwest::Method::PUT,
            format!("/api/v1/tasks/{task_a}/graph"),
            serde_json::json!({"nodes": [{"id": "p1-node", "role": "implementation", "prompt": "p1"}]}),
        ),
        (
            reqwest::Method::POST,
            format!("/api/v1/tasks/{task_a}/milestones/append"),
            serde_json::json!({"type": "manager_note", "milestoneId": "M1", "payload": {"text": "p1-org-a-private-milestone"}}),
        ),
    ];
    for (method, uri, body) in &writes {
        let (status, response) = cell
            .send(
                method.clone(),
                uri,
                ByoAuth::Sdk(&token_a),
                Some(body.clone()),
            )
            .await;
        if status != StatusCode::SERVICE_UNAVAILABLE || response["code"] != "executor_unavailable" {
            violations.push(format!("org a {method} {uri} -> {status} {response}"));
        }
    }
    let reads = [
        format!("/api/v1/tasks/{task_b}/memory/notes.md"),
        format!("/api/v1/tasks/{task_b}/loop-state"),
        format!("/api/v1/tasks/{task_b}/graph"),
    ];
    for uri in &reads {
        let (status, response) = cell.get(uri, ByoAuth::Sdk(&token_b)).await;
        if status != StatusCode::SERVICE_UNAVAILABLE || response.to_string().contains("p1-org-a") {
            violations.push(format!("org b GET {uri} -> {status} {response}"));
        }
    }
    for (tenant, task) in [(&cell.a, task_a), (&cell.b, task_b)] {
        let (status, response) = cell
            .get(
                &format!("/api/v1/tasks/{task}/context-files"),
                ByoAuth::Member(tenant),
            )
            .await;
        if status != StatusCode::SERVICE_UNAVAILABLE {
            violations.push(format!("context files of {task} -> {status} {response}"));
        }
    }
    // A thinking assistant that persists its reports into the task's files.
    let (status, spawned) = cell
        .post(
            "/api/v1/manager/thinking-assistants",
            ByoAuth::Member(&cell.a),
            serde_json::json!({
                "callId": "p1-review-call",
                "taskId": task_a,
                "objective": "P1 review: persist a report",
                "contextFileName": "p1-thinking",
                "memoryFilename": "p1-thinking.md",
                "readOnly": false
            }),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "spawn a thinking assistant: {spawned}"
    );
    let assistant = spawned["assistantId"].as_str().expect("assistant id");
    let (status, response) = cell
        .post(
            &format!("/api/v1/manager/thinking-assistants/{assistant}/reports"),
            ByoAuth::Member(&cell.a),
            serde_json::json!({
                "status": "running",
                "summary": "p1-org-a-private-report",
                "rankedFindings": [],
                "blockers": [],
                "nextActions": []
            }),
        )
        .await;
    if status != StatusCode::SERVICE_UNAVAILABLE {
        violations.push(format!("thinking report -> {status} {response}"));
    }
    if shared_path.exists() {
        violations.push(format!(
            "hosted task state created the tenant-chosen server path {shared}"
        ));
    }

    // A registered context file is checked lexically against the task's
    // workspace path at task creation (never resolved on the server): a
    // relative path is refused before any record exists.
    let (status, response) = cell
        .post(
            "/api/v1/tasks",
            ByoAuth::Member(&cell.a),
            serde_json::json!({
                "prompt": "P1 review: registered context files",
                "repo": {"mode": "none"},
                "runtime": {"type": "local"},
                "workspace_path": shared,
                "output": {"format": "text", "flavor": "native"},
                "agents": [{
                    "agent": {"software": "Codex", "version": "latest"},
                    "model": "p1-model",
                    "count": 1,
                    "settings": {}
                }],
                "taskExecutor": {"engine": "native"},
                "taskContextFiles": [{"name": "notes", "path": ".ah/notes.md"}]
            }),
        )
        .await;
    if status != StatusCode::BAD_REQUEST {
        violations.push(format!(
            "taskContextFiles at creation -> {status} {response}"
        ));
    }

    for uri in [
        "/api/v1/tasks".to_string(),
        format!("/api/v1/tasks/{planted_task}"),
        format!("/api/v1/tasks/{planted_task}/sessions"),
        format!("/api/v1/tasks/{planted_task}/features"),
    ] {
        let (status, response) = cell.get(&uri, ByoAuth::Member(&cell.a)).await;
        if status != StatusCode::OK || response.to_string().contains("p1-server-only") {
            violations.push(format!("projection GET {uri} -> {status} {response}"));
        }
    }

    if checkout.path().join(".ah").exists() {
        violations.push("a hosted route wrote under the tenant-chosen server path".to_string());
    }
    if git_index_bytes(checkout.path()) != index_before {
        violations.push("a hosted route rewrote the server checkout's git index".to_string());
    }
    // The task's placed session is dispatched and marked `running`, the status
    // update where the session store records a session's Git inspection. In a
    // hosted deployment that never runs Git in the tenant-chosen server path.
    cell.wait_session(&session_id, "running").await;
    if git_refs(checkout.path()) != refs_before {
        violations.push(format!(
            "a hosted session's Git inspection wrote refs into the server checkout: {}",
            git_refs(checkout.path())
        ));
    }
    if checkout.path().join(".ah").exists() {
        violations
            .push("a hosted session's Git inspection wrote under the server path".to_string());
    }
    cell.finish().await;
    assert!(
        violations.is_empty(),
        "hosted routes touched the server's own filesystem:\n{}",
        violations.join("\n")
    );
}

/// Owner scoping (P1, Fleet Connect M1 §2.4.5): a hosted placement never lands
/// on another person's self-enrolled executor, even one the organization has
/// connected and that advertises everything the work needs.
#[tokio::test(flavor = "multi_thread")]
async fn hosted_byo_placement_never_borrows_another_users_executor() {
    let cell = ByoCell::new("p1-owner-scope", false).await;
    let (task_id, _root) =
        cell.create_task(&cell.a, "P1: a task before the laptop is someone's").await;
    let token = cell.sdk_token(&cell.a, &task_id);
    // The org's only executor becomes somebody else's personal machine.
    let other = create_user(&cell.admin, &format!("p1-owner-{}@example.test", uniq())).await;
    sqlx::query("UPDATE public.issued_svids SET owner_user_id = $1 WHERE serial_hex = $2")
        .bind(&other)
        .bind(&cell.a.serial)
        .execute(&cell.admin)
        .await
        .expect("make the executor owner-scoped to another user");
    let sessions_before = cell.session_count().await;
    let (status, body) = cell
        .post(
            "/api/v1/sessions",
            ByoAuth::Member(&cell.a),
            serde_json::json!({
                "prompt": "P1: must not borrow a laptop",
                "agent": {
                    "agent": {"software": "Codex", "version": "latest"},
                    "model": "p1-model",
                    "count": 1,
                    "settings": {}
                }
            }),
        )
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    let (status, body) = cell
        .post(
            &format!("/api/v1/tasks/{task_id}/sub-sessions"),
            ByoAuth::Sdk(&token),
            serde_json::json!({"role": "implementation", "prompt": "P1: nor here"}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        cell.session_count().await,
        sessions_before,
        "a placement borrowed another user's executor"
    );
    cell.finish().await;
}

/// One stored operation as the fixture superuser sees it: status, error code,
/// result, and the kinds of its event log. Read from the row, never through
/// the API, whose reads would advance the operation themselves.
async fn stored_operation(admin: &AnyPool, operation_id: &str) -> serde_json::Value {
    let document: String =
        sqlx::query_scalar("SELECT document FROM task_operations WHERE operation_id = $1")
            .bind(operation_id)
            .fetch_one(admin)
            .await
            .unwrap_or_else(|error| panic!("read stored operation {operation_id}: {error}"));
    let stored: serde_json::Value =
        serde_json::from_str(&document).expect("the stored document is JSON");
    let events: Vec<serde_json::Value> = stored["events"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|event| event["kind"].clone())
        .collect();
    let receipts: Vec<serde_json::Value> = stored["record"]["receipts"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|receipt| receipt["kind"].clone())
        .collect();
    serde_json::json!({
        "status": stored["record"]["status"],
        "error": stored["record"]["error"]["error"],
        "result": stored["record"]["result"],
        "sessionId": stored["record"]["sessionId"],
        "receipts": receipts,
        "events": events,
    })
}

/// Re-read a stored operation until `done` holds for it, or give up after
/// `timeout` and return what it last was. Read from the row, as
/// [`stored_operation`] does, so nothing here advances the operation.
async fn stored_until(
    admin: &AnyPool,
    operation_id: &str,
    timeout: Duration,
    done: impl Fn(&serde_json::Value) -> bool,
) -> serde_json::Value {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let stored = stored_operation(admin, operation_id).await;
        if done(&stored) || tokio::time::Instant::now() > deadline {
            return stored;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// The ids of the sessions whose launch labels name `operation_id` — the
/// sessions dispatched for it, whoever dispatched them.
async fn sessions_labelled_for(admin: &AnyPool, operation_id: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT l.session_id FROM task_launch_params l \
         WHERE l.labels LIKE '%' || $1 || '%' ORDER BY l.session_id",
    )
    .bind(operation_id)
    .fetch_all(admin)
    .await
    .unwrap_or_else(|error| panic!("read the sessions labelled for {operation_id}: {error}"))
}

/// A probe into the dispatch's in-doubt windows
/// (`ah_rest_server::task_operations::OperationDispatchProbe`): each armed
/// (operation, point) is abandoned once, as by a server that stopped there —
/// the dispatch writes nothing more and its request fails. No sleep can stop
/// a process between two awaits of one request.
#[derive(Debug, Default)]
struct HostedAbandonGate {
    armed: std::sync::Mutex<std::collections::HashSet<(String, DispatchPoint)>>,
    reached: std::sync::Mutex<Vec<(String, DispatchPoint)>>,
}

impl HostedAbandonGate {
    fn arm(&self, operation_id: &str, point: DispatchPoint) {
        self.armed.lock().expect("gate lock").insert((operation_id.to_string(), point));
    }

    fn was_reached(&self, operation_id: &str, point: DispatchPoint) -> bool {
        self.reached
            .lock()
            .expect("gate lock")
            .iter()
            .any(|(id, at)| id == operation_id && *at == point)
    }
}

#[async_trait::async_trait]
impl OperationDispatchProbe for HostedAbandonGate {
    async fn reached(
        &self,
        point: DispatchPoint,
        operation_id: &str,
        _attempt: u32,
    ) -> DispatchProbeAction {
        let armed =
            self.armed.lock().expect("gate lock").remove(&(operation_id.to_string(), point));
        if armed {
            self.reached.lock().expect("gate lock").push((operation_id.to_string(), point));
            DispatchProbeAction::Abandon
        } else {
            DispatchProbeAction::Continue
        }
    }
}

/// Re-read a stored operation until it has settled, or give up after
/// `timeout` and return what it last was.
async fn stored_until_settled(
    admin: &AnyPool,
    operation_id: &str,
    timeout: Duration,
) -> serde_json::Value {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let stored = stored_operation(admin, operation_id).await;
        let settled = matches!(
            stored["status"].as_str(),
            Some("succeeded" | "failed" | "cancelled" | "blocked" | "deferred")
        );
        if settled || tokio::time::Instant::now() > deadline {
            return stored;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Graph-Workflows GW2 on the REAL hosted plane: the served production
/// `ah_rest_server::Server` over the converged forced-RLS catalog, its
/// request login signing each request's organization and its background
/// login (`ah_session_delivery_worker`) running the operation progress
/// driver, which cannot sign and acts only through the policies scoped to it.
///
/// Integrations are refused on a multi-tenant deployment: the
/// `[operations.integration-actions]` registry is the operator's, with the
/// operator's credentials, and organization-scoped credentials are not
/// released by the credential system yet (`specs/Graph-Workflows.md`, the
/// `integration` bullet of "Shared operation API"). So:
///
/// * a hosted boot whose configuration registers integration actions is
///   refused;
/// * `GET /sdk` lists only `session` and `wait` (no `script`/`workflow`: a
///   hosted server runs no session itself, and the organization's executor
///   does not advertise `operations.program`), and an `integration` request and a
///   well-formed `script` request are each refused as
///   `unsupported_operation_kind` before anything is recorded (no operation
///   row, no execution session).
///
/// The deployment places sessions on the organization's own executors
/// (`platform.byo_executor_enabled`, Hosted-Tenant-Isolation.md "Hosted
/// session placement"): organization A has one connected executor, so its
/// `session` operations' sub-sessions are placed there.
///
/// With nobody reading any operation afterwards, the driver — scanning as the
/// background login and acting on each operation with request authority
/// signed for its own organization, in two organizations — fires a deadline
/// wait, serves two buffered events to two event waits in registration order,
/// times out an event wait, and times out a human-response wait by
/// withdrawing its question (which carried the wait's expiry) under the
/// forced tenant floor, after which a late answer is refused. It also starts
/// the work a stopped request left in doubt, which on hosted needs that
/// organization's request authority:
///
/// * a session dispatch abandoned after its claim (the probe stops it there,
///   as a server that stopped) is dispatched again once the claim's lease
///   lapses — exactly one session;
/// * a session dispatch abandoned after its session was created is completed
///   by finding that session by its labels and binding it — no second one;
/// * a human-response wait whose question was never raised (abandoned after
///   its claim) has it raised once the lease lapses, and its answer, given
///   through the feedback API, settles the wait.
#[tokio::test(flavor = "multi_thread")]
async fn hosted_operation_progress_driver_acts_under_rls_and_refuses_integrations() {
    let mut log = TestLog::new("gw2-progress-driver-hosted");
    let admin_url = postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("hostedgw2_{}", uniq());
    let url = create_test_database(&admin_url, &dbname).await;
    let admin = admin_pool(&url).await;
    let names = shared_public_names();
    let mut fixture = HostedFixture::with_database(&test_log_dir(), &admin_url, &dbname, &names);
    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_key: test_support::org_context_key_for_tests(),
        hosted_migrator: test_support::hosted_migrator_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("prepare the product catalog and platform roles");
    let request_url = test_support::prepare_request_login(&admin, &url, &names).await;
    let maintenance_url = test_support::prepare_maintenance_login(&admin, &url, &names).await;
    let worker_url = prepare_product_worker_login(&admin, &url, &names).await;
    // The executor gateway's own login: the only holder of the connection
    // leases and the inventory placement reads.
    let gateway = admin_pool(&prepare_executor_gateway_login(&admin, &url, &names).await).await;

    let seed = schema_pool(&url, &names).await;
    let suffix = uniq();
    let email_a = format!("gw2-alice-{suffix}@hb.test");
    let email_b = format!("gw2-bob-{suffix}@hb.test");
    let alice = create_user(&seed, &email_a).await;
    let bob = create_user(&seed, &email_b).await;
    let org_a = create_org(&seed, &format!("hb-gw2-a-{suffix}"), &alice).await;
    let org_b = create_org(&seed, &format!("hb-gw2-b-{suffix}"), &bob).await;
    let task_a = seed_attributed_task(&seed, &org_a, &alice, "gw2-a").await;
    // Organization A's executor, connected through the gateway, where its
    // session operations' sub-sessions are placed. Nothing runs them: the
    // operations need only their placement, and recovery finds a placed
    // session by its labels.
    let executor_a = format!("gw2-exec-a-{suffix}");
    let serial_a = seed_executor_identity(&seed, &org_a, &executor_a, None).await;
    let gateway_node = format!("gw2-gateway-{suffix}");
    ServerNodeStore::new(&gateway)
        .register(
            &gateway_node,
            "gw2-gateway",
            &format!("internal-{gateway_node}"),
        )
        .await
        .expect("the gateway login registers its node");
    let claim = ExecutorGatewayStore::new(&gateway)
        .claim_authorized(
            DEFAULT_CELL_ID,
            &executor_a,
            &org_a,
            &gateway_node,
            3_600,
            &serial_a,
        )
        .await
        .expect("the gateway login claims the executor connection");
    assert!(claim.claimed, "a fresh gateway claim must win");
    // An executor of this build also delivers an assembled prompt
    // (Enabled-Practices EP2), which the session operations' sub-sessions of a
    // built-in role require.
    write_executor_inventory(
        &gateway,
        &executor_a,
        &org_a,
        &[
            "os.linux",
            ah_executor_control_proto::PROMPT_SNAPSHOT_FEATURE,
        ],
    )
    .await;
    let task_b = seed_attributed_task(&seed, &org_b, &bob, "gw2-b").await;
    // A question returns on the channel its task arrived on.
    for task in [&task_a, &task_b] {
        sqlx::query("UPDATE tasks SET origin = CAST($2 AS JSONB) WHERE id = $1")
            .bind(task)
            .bind(r#"{"channel":"webui"}"#)
            .execute(&seed)
            .await
            .expect("record the task's origin");
    }

    let gate = Arc::new(HostedAbandonGate::default());
    let (_executor_ca_dir, executor_ca_cert, executor_ca_key) = test_executor_ca();
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: request_url.clone(),
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        jwt_issuers: Some(vec!["https://platform.agentharbor.test".to_string()]),
        jwt_audiences: Some(vec!["agent-harbor-rest".to_string()]),
        platform: PlatformConfig {
            enabled: true,
            local_identity_fixtures_enabled: false,
            billing_service_url: None,
            serving_database_url: Some(request_url.clone()),
            worker_database_url: Some(worker_url),
            maintenance_database_url: Some(maintenance_url),
            org_context_signer: Some(test_support::org_context_signer_for_tests()),
            sdk_token_key: ah_rest_server::sdk_auth::SdkTokenKey::from_bytes(&[0x5du8; 32]),
            executor_credential_key: ah_local_db::ExecutorCredentialKey::from_bytes(&[0x6eu8; 32]),
            sso_secrets_kek: Some(test_sso_kek()),
            canonical_origin: None,
            front_door_origin_hosts: Vec::new(),
            marketing_root: None,
            executor_svid_ca_cert_path: Some(executor_ca_cert),
            executor_svid_ca_key_path: Some(executor_ca_key),
            executor_trust_domain: Some("executors.agentharbor.test".to_string()),
            executor_gateway_url: Some("https://gateway.agentharbor.test".to_string()),
            byo_executor_enabled: true,
            managed_executor_enabled: false,
            self_enroll_mints_per_minute: None,
            max_session_lifetime_secs: None,
            executor_svid_lifetime_secs: None,
        },
        hosted_pg_names: Some(names.clone()),
        operation_progress_interval: Duration::from_millis(300),
        // Short, so the abandoned claims below lapse within the test.
        operation_dispatch_lease: Duration::from_secs(2),
        operation_dispatch_probe: Some(Arc::clone(&gate) as Arc<dyn OperationDispatchProbe>),
        // The agent a `session` operation's sub-session runs when nothing
        // names one (operations never name an agent).
        execution: ah_rest_server::config::ExecutionConfig {
            default_agent: Some("claude".to_string()),
            ..Default::default()
        },
        ..Default::default()
    };

    // A registry of integration actions refuses the hosted boot.
    let registry_dir = tempfile::tempdir().expect("registry tempdir");
    let registry_path = registry_dir.path().join("operations.toml");
    std::fs::write(
        &registry_path,
        "[operations.integration-actions.notify]\nurl = \"https://hooks.example.test/notify\"\n",
    )
    .expect("write the integration registry");
    let mut with_registry = config.clone();
    with_registry.operations = ServerConfig::default()
        .load_toml_file(&registry_path.to_string_lossy())
        .expect("load the integration registry")
        .operations;
    let refused = Server::new(with_registry).await.err().map(|error| error.to_string());
    log.record(format!("boot with integration actions: {refused:?}"));

    let server = Server::new(config)
        .await
        .expect("production hosted server must accept the restricted principals");
    let bound = server.bind().await.expect("bind the production hosted server");
    let base = format!("http://{}", bound.local_addr());
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    let server_handle = tokio::spawn(async move {
        bound
            .serve_with_shutdown(async move {
                let _ = shutdown_rx.await;
            })
            .await
    });
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("build HTTP client");
    let bearer_a = bearer_for_org(&alice, &email_a, &org_a);
    let bearer_b = bearer_for_org(&bob, &email_b, &org_b);
    let mint = |bearer: String, org: String, task: String| {
        let client = client.clone();
        let base = base.clone();
        async move {
            let minted: serde_json::Value = client
                .post(format!("{base}/api/v1/tasks/{task}/sdk-token"))
                .header("host", "agent-harbor.com")
                .header(reqwest::header::AUTHORIZATION, &bearer)
                .header("X-AH-Tenant", &org)
                .send()
                .await
                .expect("mint the task's SDK token")
                .json()
                .await
                .expect("decode the minted SDK token");
            minted["token"]
                .as_str()
                .unwrap_or_else(|| panic!("no SDK token minted: {minted}"))
                .to_string()
        }
    };
    let sdk_a = mint(bearer_a.clone(), org_a.clone(), task_a.clone()).await;
    let sdk_b = mint(bearer_b.clone(), org_b.clone(), task_b.clone()).await;
    let sdk =
        |token: &str, method: reqwest::Method, path: String, body: Option<serde_json::Value>| {
            let client = client.clone();
            let base = base.clone();
            let token = token.to_string();
            async move {
                let mut request = client
                    .request(method, format!("{base}/api/v1{path}"))
                    .header("host", "agent-harbor.com")
                    .header(
                        reqwest::header::AUTHORIZATION,
                        format!("AhSdkToken {token}"),
                    );
                if let Some(body) = body {
                    request = request.json(&body);
                }
                let response = request.send().await.expect("send the SDK request");
                let status = response.status().as_u16();
                let text = response.text().await.expect("read the SDK response");
                (
                    status,
                    serde_json::from_str::<serde_json::Value>(&text)
                        .unwrap_or(serde_json::Value::String(text)),
                )
            }
        };

    // Discovery and the integration refusal.
    let (_, discovered) = sdk(&sdk_a, reqwest::Method::GET, "/sdk".to_string(), None).await;
    let kinds = discovered["contracts"]["operations"]["kinds"].clone();
    let (integration_status, integration_refusal) = sdk(
        &sdk_a,
        reqwest::Method::POST,
        format!("/tasks/{task_a}/operations"),
        Some(serde_json::json!({
            "contractVersion": 1, "kind": "integration", "key": "hosted/notify",
            "action": "notify", "input": {}
        })),
    )
    .await;
    let integration_recorded: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM task_operations WHERE operation_key = 'hosted/notify'",
    )
    .fetch_one(&admin)
    .await
    .expect("count recorded integrations");

    // A well-formed `script` operation is refused the same way: a hosted
    // server runs no session itself, and this organization's only executor
    // does not advertise `operations.program`, so the kind is not offered
    // (`hosted_operations_run_scripts_and_workflows_on_the_orgs_executor`
    // runs it once a capable executor is connected).
    let task_a_sessions = || async {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM sessions WHERE task_id = $1")
            .bind(&task_a)
            .fetch_one(&admin)
            .await
            .expect("count the task's sessions")
    };
    let sessions_before_script = task_a_sessions().await;
    let script_content = "print('hosted')\n";
    let (script_status, script_refusal) = sdk(
        &sdk_a,
        reqwest::Method::POST,
        format!("/tasks/{task_a}/operations"),
        Some(serde_json::json!({
            "contractVersion": 1, "kind": "script", "key": "hosted/script",
            "asset": {
                "path": "scripts/hosted.py",
                "digest": ah_rest_api_contract::workflow::bytes_digest(script_content.as_bytes()),
                "interpreter": "python",
                "content": script_content,
            },
            "input": {}
        })),
    )
    .await;
    let script_recorded: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM task_operations WHERE operation_key = 'hosted/script'",
    )
    .fetch_one(&admin)
    .await
    .expect("count recorded scripts");
    let script_sessions = task_a_sessions().await - sessions_before_script;

    // The operations the driver must bring forward, created through the
    // request login of each organization.
    let start = |token: String, task: String, body: serde_json::Value| {
        let sdk = &sdk;
        async move {
            let (status, created) = sdk(
                &token,
                reqwest::Method::POST,
                format!("/tasks/{task}/operations"),
                Some(body.clone()),
            )
            .await;
            assert_eq!(status, 201, "startOperation {body} -> {created}");
            created["operation"]["id"].as_str().expect("operation id").to_string()
        }
    };
    let wait = |key: &str, until: serde_json::Value, timeout: Option<u64>| {
        let mut body = serde_json::json!({
            "contractVersion": 1, "kind": "wait", "key": key, "until": until
        });
        if let Some(timeout) = timeout {
            body["timeoutSeconds"] = serde_json::json!(timeout);
        }
        body
    };
    let at = (chrono::Utc::now() + chrono::Duration::seconds(2)).to_rfc3339();
    let deadline = start(
        sdk_a.clone(),
        task_a.clone(),
        wait(
            "hosted/deadline",
            serde_json::json!({"on": "deadline", "at": at}),
            None,
        ),
    )
    .await;
    let first = start(
        sdk_a.clone(),
        task_a.clone(),
        wait(
            "hosted/first",
            serde_json::json!({"on": "event", "event": "approval"}),
            None,
        ),
    )
    .await;
    let second = start(
        sdk_a.clone(),
        task_a.clone(),
        wait(
            "hosted/second",
            serde_json::json!({"on": "event", "event": "approval"}),
            None,
        ),
    )
    .await;
    let human = start(
        sdk_a.clone(),
        task_a.clone(),
        wait(
            "hosted/human",
            serde_json::json!({"on": "humanResponse", "question": "Promote the build?"}),
            Some(3),
        ),
    )
    .await;
    let unanswered = start(
        sdk_b.clone(),
        task_b.clone(),
        wait(
            "hosted/unanswered",
            serde_json::json!({"on": "event", "event": "approval"}),
            Some(2),
        ),
    )
    .await;
    for (event_id, n) in [("hosted-e1", 1), ("hosted-e2", 2)] {
        let (status, delivered) = sdk(
            &sdk_a,
            reqwest::Method::POST,
            format!("/tasks/{task_a}/wait-events"),
            Some(serde_json::json!({
                "contractVersion": 1, "event": "approval", "eventId": event_id,
                "payload": {"n": n}
            })),
        )
        .await;
        assert_eq!(status, 201, "deliver {event_id}: {delivered}");
    }
    let human_feedback: i64 = sqlx::query_scalar(
        "SELECT CAST(id AS BIGINT) FROM feedback_requests \
         WHERE task_id = $1 AND context ->> 'sdk.operation' = $2",
    )
    .bind(&task_a)
    .bind(&human)
    .fetch_one(&admin)
    .await
    .expect("the human-response wait raised its question");
    let human_expiry: Option<String> =
        sqlx::query_scalar("SELECT CAST(expires_at AS TEXT) FROM feedback_requests WHERE id = $1")
            .bind(human_feedback)
            .fetch_one(&admin)
            .await
            .expect("read the question's expiry");

    // Dispatches a stopped server left in doubt, which only request
    // authority can complete: each request is abandoned by the probe and
    // fails, leaving the row exactly as a server that stopped there leaves it.
    let scope = OperationScope::default();
    let session_claimed = operation_id(&task_a, &scope, "hosted/session-claimed");
    let session_created = operation_id(&task_a, &scope, "hosted/session-created");
    let ask_claimed = operation_id(&task_a, &scope, "hosted/ask-claimed");
    gate.arm(&session_claimed, DispatchPoint::Claimed);
    gate.arm(&session_created, DispatchPoint::SessionCreated);
    gate.arm(&ask_claimed, DispatchPoint::Claimed);
    let mut abandoned = Vec::new();
    for body in [
        serde_json::json!({
            "contractVersion": 1, "kind": "session", "key": "hosted/session-claimed",
            "role": "reviewer", "prompt": "Review the hosted change."
        }),
        serde_json::json!({
            "contractVersion": 1, "kind": "session", "key": "hosted/session-created",
            "role": "reviewer",
            "prompt": "Review the other hosted change."
        }),
        wait(
            "hosted/ask-claimed",
            serde_json::json!({"on": "humanResponse", "question": "Release the hosted build?"}),
            None,
        ),
    ] {
        let (status, refused) = sdk(
            &sdk_a,
            reqwest::Method::POST,
            format!("/tasks/{task_a}/operations"),
            Some(body),
        )
        .await;
        abandoned.push((status, refused));
    }
    let reached = [
        gate.was_reached(&session_claimed, DispatchPoint::Claimed),
        gate.was_reached(&session_created, DispatchPoint::SessionCreated),
        gate.was_reached(&ask_claimed, DispatchPoint::Claimed),
    ];

    // Nobody reads any operation from here on.
    let deadline_after = stored_until_settled(&admin, &deadline, Duration::from_secs(30)).await;
    let first_after = stored_until_settled(&admin, &first, Duration::from_secs(30)).await;
    let second_after = stored_until_settled(&admin, &second, Duration::from_secs(30)).await;
    let unanswered_after = stored_until_settled(&admin, &unanswered, Duration::from_secs(30)).await;
    let human_after = stored_until_settled(&admin, &human, Duration::from_secs(30)).await;
    // A dispatch is complete once the operation records its session (or its
    // question). What the session does next is the hosted plane's: with no
    // executor for it, it may end at once, and the operation follows it.
    let dispatched = |stored: &serde_json::Value| {
        stored["receipts"].as_array().is_some_and(|receipts| !receipts.is_empty())
    };
    let session_claimed_after = stored_until(
        &admin,
        &session_claimed,
        Duration::from_secs(30),
        dispatched,
    )
    .await;
    let session_created_after = stored_until(
        &admin,
        &session_created,
        Duration::from_secs(30),
        dispatched,
    )
    .await;
    let ask_raised = stored_until(&admin, &ask_claimed, Duration::from_secs(30), dispatched).await;
    let session_claimed_sessions = sessions_labelled_for(&admin, &session_claimed).await;
    let session_created_sessions = sessions_labelled_for(&admin, &session_created).await;
    // Where each operation's session was placed: the organization's executor.
    let mut placements = Vec::new();
    for session in session_claimed_sessions.iter().chain(&session_created_sessions) {
        let placed: Vec<String> = sqlx::query_scalar(
            "SELECT executor_id FROM hosted_executor_assignments WHERE session_id = $1",
        )
        .bind(session)
        .fetch_all(&admin)
        .await
        .expect("read the session's placement");
        placements.push(placed);
    }
    let ask_questions: Vec<i64> = sqlx::query_scalar(
        "SELECT CAST(id AS BIGINT) FROM feedback_requests \
         WHERE task_id = $1 AND context ->> 'sdk.operation' = $2 ORDER BY id",
    )
    .bind(&task_a)
    .bind(&ask_claimed)
    .fetch_all(&admin)
    .await
    .expect("read the questions raised for the abandoned ask");
    let ask_answer = match ask_questions.first() {
        Some(question) => {
            let answered = client
                .post(format!(
                    "{base}/api/v1/tasks/{task_a}/feedback/{question}/respond"
                ))
                .header("host", "agent-harbor.com")
                .header(reqwest::header::AUTHORIZATION, &bearer_a)
                .header("X-AH-Tenant", &org_a)
                .json(&serde_json::json!({"response": {"text": "release it"}}))
                .send()
                .await
                .expect("answer the raised question");
            let status = answered.status().as_u16();
            (status, answered.text().await.unwrap_or_default())
        }
        None => (0, "no question was raised".to_string()),
    };
    let ask_after = stored_until_settled(&admin, &ask_claimed, Duration::from_secs(30)).await;
    let consumers: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT event_id, consumed_by_operation FROM task_wait_events \
         WHERE task_id = $1 ORDER BY event_id",
    )
    .bind(&task_a)
    .fetch_all(&admin)
    .await
    .expect("read the consumers");
    let human_question: String =
        sqlx::query_scalar("SELECT status FROM feedback_requests WHERE id = $1")
            .bind(human_feedback)
            .fetch_one(&admin)
            .await
            .expect("read the question's status");
    let late = client
        .post(format!(
            "{base}/api/v1/tasks/{task_a}/feedback/{human_feedback}/respond"
        ))
        .header("host", "agent-harbor.com")
        .header(reqwest::header::AUTHORIZATION, &bearer_a)
        .header("X-AH-Tenant", &org_a)
        .json(&serde_json::json!({"response": {"text": "promote"}}))
        .send()
        .await
        .expect("send the late answer");
    let late_status = late.status().as_u16();
    let late_body = late.text().await.unwrap_or_default();
    log.record(format!(
        "kinds={kinds} integration={integration_status} {integration_refusal} \
         recorded={integration_recorded}\nscript={script_status} {script_refusal} \
         recorded={script_recorded} sessions={script_sessions}\ndeadline={deadline_after}\nfirst={first_after}\n\
         second={second_after}\nunanswered={unanswered_after}\nhuman={human_after}\n\
         consumers={consumers:?}\nquestion={human_question} expiry={human_expiry:?}\n\
         late={late_status} {late_body}\nabandoned={abandoned:?} reached={reached:?}\n\
         session_claimed={session_claimed_after} sessions={session_claimed_sessions:?}\n\
         session_created={session_created_after} sessions={session_created_sessions:?}\n\
         ask_raised={ask_raised} questions={ask_questions:?} answer={ask_answer:?}\n\
         ask={ask_after}\nplacements={placements:?}"
    ));

    shutdown_tx.send(()).expect("signal the production server shutdown");
    server_handle
        .await
        .expect("hosted server task joins")
        .expect("production structured shutdown succeeds");
    drop(seed);
    gateway.close().await;
    teardown(&admin, &names).await;
    admin.close().await;
    fixture.release().await;

    let refused = refused.expect("a hosted boot with integration actions must be refused");
    assert!(
        refused.contains("do not perform integration operations") && refused.contains("notify"),
        "{refused}"
    );
    assert_eq!(
        kinds,
        serde_json::json!(["session", "wait"]),
        "{discovered}"
    );
    assert_eq!(integration_status, 400, "{integration_refusal}");
    assert_eq!(
        integration_refusal["error"], "unsupported_operation_kind",
        "{integration_refusal}"
    );
    assert_eq!(integration_recorded, 0, "a refused kind records nothing");
    assert_eq!(script_status, 400, "{script_refusal}");
    assert_eq!(
        script_refusal["error"], "unsupported_operation_kind",
        "{script_refusal}"
    );
    assert_eq!(
        script_recorded, 0,
        "a refused script operation records nothing"
    );
    assert_eq!(
        script_sessions, 0,
        "a refused script operation starts no execution session"
    );
    assert_eq!(deadline_after["status"], "succeeded", "{deadline_after}");
    assert_eq!(first_after["status"], "succeeded", "{first_after}");
    assert_eq!(first_after["result"], serde_json::json!({"n": 1}));
    assert_eq!(second_after["status"], "succeeded", "{second_after}");
    assert_eq!(second_after["result"], serde_json::json!({"n": 2}));
    assert_eq!(
        consumers,
        vec![
            ("hosted-e1".to_string(), Some(first.clone())),
            ("hosted-e2".to_string(), Some(second.clone())),
        ],
        "each event goes to the wait registered first"
    );
    assert_eq!(unanswered_after["status"], "failed", "{unanswered_after}");
    assert_eq!(
        unanswered_after["error"], "wait_timed_out",
        "{unanswered_after}"
    );
    assert!(
        human_expiry.is_some(),
        "the question carries the wait's expiry"
    );
    assert_eq!(human_after["status"], "failed", "{human_after}");
    assert_eq!(human_after["error"], "wait_timed_out", "{human_after}");
    assert!(
        human_after["events"]
            .as_array()
            .is_some_and(|events| events.contains(&serde_json::json!("feedback_withdrawn"))),
        "{human_after}"
    );
    assert_eq!(
        human_question, "withdrawn",
        "the timed-out question is withdrawn"
    );
    assert_eq!(late_status, 409, "a late answer is refused: {late_body}");

    // The dispatches left in doubt were completed by the driver alone.
    for (status, refused) in &abandoned {
        assert_eq!(*status, 500, "the abandoned request fails: {refused}");
    }
    assert_eq!(reached, [true; 3], "every armed point was reached");
    assert_ne!(
        session_claimed_after["status"], "pending",
        "{session_claimed_after}"
    );
    assert_eq!(
        session_claimed_after["receipts"],
        serde_json::json!(["session_dispatched"]),
        "a lapsed claim that created nothing is dispatched again: {session_claimed_after}"
    );
    assert_eq!(
        session_claimed_sessions.len(),
        1,
        "exactly one session for the re-dispatched attempt: {session_claimed_sessions:?}"
    );
    assert_eq!(
        session_claimed_after["sessionId"],
        serde_json::json!(session_claimed_sessions[0])
    );
    assert_ne!(
        session_created_after["status"], "pending",
        "{session_created_after}"
    );
    assert_eq!(
        session_created_after["receipts"],
        serde_json::json!(["session_recovered"]),
        "the in-doubt session is found by its labels, not launched again: \
         {session_created_after}"
    );
    assert_eq!(
        session_created_sessions.len(),
        1,
        "no second session for the recovered attempt: {session_created_sessions:?}"
    );
    assert_eq!(
        session_created_after["sessionId"],
        serde_json::json!(session_created_sessions[0])
    );
    assert_eq!(
        placements,
        vec![vec![executor_a.clone()], vec![executor_a.clone()]],
        "each session operation's sub-session is placed on the organization's executor"
    );
    assert_eq!(ask_raised["status"], "running", "{ask_raised}");
    assert_eq!(
        ask_questions.len(),
        1,
        "the unraised question is raised exactly once"
    );
    assert_eq!(
        ask_answer.0, 200,
        "the raised question is answerable: {ask_answer:?}"
    );
    assert_eq!(ask_after["status"], "succeeded", "{ask_after}");
    assert_eq!(
        ask_after["result"],
        serde_json::json!({"text": "release it"})
    );
}

// ============================================================================
// Graph-Workflows hosted executions: `script` and `workflow` operations run on
// the organization's own executor (`ExecuteOperation`), through a REAL
// executor gateway and REAL executors.
// ============================================================================

/// The executor PKI of a [`OperationGateway`]: a CA, the gateway's server
/// certificate and one SVID per executor, chained to it.
struct ExecutorPki {
    ca_cert: rcgen::Certificate,
    ca_key: KeyPair,
}

/// An SVID (or the gateway's certificate): DER certificate and key, and the
/// serial the gateway resolves in `issued_svids` (lowercase hex).
struct ExecutorLeaf {
    cert_der: Vec<u8>,
    key_der: Vec<u8>,
    serial_hex: String,
}

impl ExecutorPki {
    fn new() -> Self {
        let mut params = CertificateParams::new(Vec::<String>::new()).expect("CA params");
        params.distinguished_name = DistinguishedName::new();
        params.distinguished_name.push(DnType::CommonName, "GW hosted executions CA");
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.key_usages = vec![
            rcgen::KeyUsagePurpose::KeyCertSign,
            rcgen::KeyUsagePurpose::CrlSign,
            rcgen::KeyUsagePurpose::DigitalSignature,
        ];
        let ca_key = KeyPair::generate().expect("CA key");
        let ca_cert = params.self_signed(&ca_key).expect("self-sign the CA");
        Self { ca_cert, ca_key }
    }

    /// A leaf chained to the CA: an executor SVID (`client`, with its SPIFFE
    /// URI SAN) or the gateway's server certificate.
    fn leaf(&self, spiffe_id: &str, dns_names: &[&str], client: bool) -> ExecutorLeaf {
        let mut params = CertificateParams::new(
            dns_names.iter().map(|name| name.to_string()).collect::<Vec<_>>(),
        )
        .expect("leaf params");
        params.is_ca = IsCa::ExplicitNoCa;
        params.key_usages = vec![
            rcgen::KeyUsagePurpose::DigitalSignature,
            rcgen::KeyUsagePurpose::KeyEncipherment,
        ];
        params.extended_key_usages = vec![if client {
            rcgen::ExtendedKeyUsagePurpose::ClientAuth
        } else {
            rcgen::ExtendedKeyUsagePurpose::ServerAuth
        }];
        params.subject_alt_names.push(rcgen::SanType::URI(
            spiffe_id.to_string().try_into().expect("SPIFFE URI SAN"),
        ));
        // A positive DER integer without a leading zero byte, so the serial
        // the gateway reads back is exactly these bytes.
        let mut serial = uuid::Uuid::new_v4().as_bytes().to_vec();
        serial[0] = 0x10 | (serial[0] & 0x0f);
        params.serial_number = Some(rcgen::SerialNumber::from_slice(&serial));
        let key = KeyPair::generate().expect("leaf key");
        let cert = params.signed_by(&key, &self.ca_cert, &self.ca_key).expect("sign the leaf");
        ExecutorLeaf {
            cert_der: cert.der().to_vec(),
            key_der: key.serialize_der(),
            serial_hex: serial.iter().map(|byte| format!("{byte:02x}")).collect(),
        }
    }

    fn roots(&self) -> rustls::RootCertStore {
        let mut roots = rustls::RootCertStore::empty();
        roots.add(self.ca_cert.der().clone()).expect("trust the executor CA");
        roots
    }
}

/// The production executor gateway of a [`ByoCell`]: the real connection
/// handler (`handle_executor_connection`) behind an mTLS QUIC endpoint, on the
/// cell's restricted executor-gateway login, and the real durable command
/// worker (`spawn_command_dispatch_worker_with_claim_ttl`) that delivers the
/// server's commands over those connections — as `ah server executor-gateway`
/// runs them.
struct OperationGateway {
    addr: std::net::SocketAddr,
    /// The gateway's presence registry: which executors it terminates, so a
    /// test knows when an executor's connection is placeable.
    presence: Arc<ah_rest_server::executor_presence::ExecutorPresenceRegistry>,
    accept: tokio::task::JoinHandle<()>,
    dispatch: tokio::task::JoinHandle<()>,
}

impl OperationGateway {
    /// A gateway claiming each command for the production TTL
    /// (`command_dispatch_worker::CLAIM_TTL_SECS`).
    async fn start(cell: &ByoCell, pki: &ExecutorPki) -> Self {
        Self::start_with_claim_ttl(
            cell,
            pki,
            ah_cli::agent::command_dispatch_worker::CLAIM_TTL_SECS,
        )
        .await
    }

    /// A gateway claiming each command for `claim_ttl_secs`, keeping a long
    /// call's claim alive every third of it.
    async fn start_with_claim_ttl(cell: &ByoCell, pki: &ExecutorPki, claim_ttl_secs: i64) -> Self {
        ah_connectivity::install_default_crypto_provider();
        let server_leaf = pki.leaf(
            "spiffe://executors.agentharborfs.test/ah/access-point",
            &["localhost"],
            false,
        );
        let verifier = rustls::server::WebPkiClientVerifier::builder(Arc::new(pki.roots()))
            .build()
            .expect("client verifier");
        let mut crypto = rustls::ServerConfig::builder()
            .with_client_cert_verifier(verifier)
            .with_single_cert(
                vec![rustls::pki_types::CertificateDer::from(
                    server_leaf.cert_der,
                )],
                rustls::pki_types::PrivateKeyDer::try_from(server_leaf.key_der)
                    .expect("server key"),
            )
            .expect("gateway TLS config");
        crypto.alpn_protocols = vec![b"hq-29".to_vec()];
        let server_config = quinn::ServerConfig::with_crypto(Arc::new(
            quinn::crypto::rustls::QuicServerConfig::try_from(crypto).expect("QUIC config"),
        ));
        let endpoint = quinn::Endpoint::server(server_config, "127.0.0.1:0".parse().unwrap())
            .expect("bind the gateway endpoint");
        let addr = endpoint.local_addr().expect("gateway address");
        let node_id = ah_cli::agent::access_point::gateway_node_id();
        ServerNodeStore::new(cell.gateway_db.pool())
            .register(&node_id, "gw-hosted-executions", &addr.to_string())
            .await
            .expect("register the gateway node");
        let presence = Arc::new(
            ah_rest_server::executor_presence::ExecutorPresenceRegistry::new(
                ah_rest_server::executor_presence::PresenceConfig::production(),
            ),
        );
        let context = ah_cli::agent::access_point::ExecutorConnectionContext {
            registry: ah_cli::agent::access_point::ExecutorRegistry::new(),
            presence: Some(presence.clone()),
            expected_tenant_id: "unused-on-postgres".to_string(),
            database: Some(cell.gateway_db.clone()),
            executor_router: None,
            host_registry: None,
            credential_key: cell.config.platform.executor_credential_key.clone(),
            recording_upload_tokens: None,
        };
        let accept = tokio::spawn(async move {
            while let Some(incoming) = endpoint.accept().await {
                let Ok(connection) = incoming.await else {
                    continue;
                };
                let context = context.clone();
                tokio::spawn(async move {
                    let _ = ah_cli::agent::access_point::handle_executor_connection(
                        connection, context,
                    )
                    .await;
                });
            }
        });
        let dispatch =
            ah_cli::agent::command_dispatch_worker::spawn_command_dispatch_worker_with_claim_ttl(
                cell.gateway_db.pool().clone(),
                presence.clone(),
                node_id,
                Duration::from_millis(100),
                None,
                claim_ttl_secs,
            );
        Self {
            addr,
            presence,
            accept,
            dispatch,
        }
    }

    /// Wait until this gateway terminates `executor_id`'s connection for
    /// `org_id` — the gateway registers it, after its `HelloAck`, once it has
    /// recorded the executor's features and claimed its gateway lease, so
    /// placement can see it from then on.
    async fn wait_connected(&self, executor_id: &str, org_id: &str) {
        let scope = ah_rest_server::executor_presence::PresenceScope::org(org_id.to_string());
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        while self.presence.connection_in(executor_id, &scope).await.is_none() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "executor {executor_id} never connected to the gateway"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    fn stop(&self) {
        self.dispatch.abort();
        self.accept.abort();
    }
}

/// Record `svid` as issued to `tenant`'s organization and team for executor
/// `executor_id`, so the gateway resolves the executor's tenant from it.
async fn record_executor_svid(
    cell: &ByoCell,
    tenant: &ByoTenant,
    executor_id: &str,
    spiffe_id: &str,
    svid: &ExecutorLeaf,
) {
    let now = chrono::Utc::now().timestamp();
    IssuedSvidStore::new(&cell.admin)
        .record_issued(&IssuedSvidRow {
            serial_hex: svid.serial_hex.clone(),
            tenant: tenant.org_id.clone(),
            team_id: Some(tenant.team_id.clone()),
            owner_user_id: None,
            project: None,
            vm_id: executor_id.to_string(),
            spiffe_id: spiffe_id.to_string(),
            issued_at: now - 1,
            expires_at: now + 3_600,
            revoked_at: None,
            session: None,
            managed: None,
        })
        .await
        .expect("record the executor's issued SVID");
}

/// A QUIC client configuration presenting `svid`, trusting `pki`'s gateway.
fn executor_client_config(pki: &ExecutorPki, svid: &ExecutorLeaf) -> quinn::ClientConfig {
    let mut crypto = rustls::ClientConfig::builder()
        .with_root_certificates(pki.roots())
        .with_client_auth_cert(
            vec![rustls::pki_types::CertificateDer::from(
                svid.cert_der.clone(),
            )],
            rustls::pki_types::PrivateKeyDer::try_from(svid.key_der.clone()).expect("client key"),
        )
        .expect("executor TLS config");
    crypto.alpn_protocols = vec![b"hq-29".to_vec()];
    quinn::ClientConfig::new(Arc::new(
        quinn::crypto::rustls::QuicClientConfig::try_from(crypto).expect("QUIC client config"),
    ))
}

/// An executor that PREDATES operation programs, connected to an
/// [`OperationGateway`]: its own SVID, a `Hello` that advertises no
/// capability (written here, because the production enrollment pool always
/// advertises `operations.program` now), then the production fenced pull-RPC
/// dispatcher over the production `InVmLocalServices` without an operation
/// runner — what an executor built before operation executions serves.
struct LegacyExecutor {
    id: String,
    connection: quinn::Connection,
    serving: tokio::task::JoinHandle<()>,
    _endpoint: quinn::Endpoint,
}

impl LegacyExecutor {
    async fn connect(
        cell: &ByoCell,
        pki: &ExecutorPki,
        gateway: &OperationGateway,
        tenant: &ByoTenant,
        tag: &str,
    ) -> Self {
        use ah_connectivity::control_messages::{AuthzContext, ControlMessage, Hello};
        let id = format!("gwh-{tag}-{}", uniq());
        let spiffe_id = format!("spiffe://executors.agentharbor.test/ah/executor/{id}");
        let svid = pki.leaf(&spiffe_id, &[], true);
        record_executor_svid(cell, tenant, &id, &spiffe_id, &svid).await;

        let mut endpoint =
            quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).expect("client endpoint");
        endpoint.set_default_client_config(executor_client_config(pki, &svid));
        let connection = endpoint
            .connect(gateway.addr, "localhost")
            .expect("start the QUIC handshake")
            .await
            .expect("complete the mTLS handshake");
        let hello = Hello::new(id.clone(), AuthzContext::new(tenant.org_id.clone()));
        let (mut send, mut recv) = connection.open_bi().await.expect("open the control stream");
        send.write_all(&serde_json::to_vec(&ControlMessage::Hello(hello)).expect("encode Hello"))
            .await
            .expect("send Hello");
        send.finish().expect("finish Hello");
        let ack = tokio::time::timeout(Duration::from_secs(30), recv.read_to_end(1024 * 1024))
            .await
            .expect("HelloAck in time")
            .expect("read HelloAck");
        match serde_json::from_slice::<ControlMessage>(&ack) {
            Ok(ControlMessage::HelloAck(ack)) if ack.authorized => {}
            other => panic!("the gateway refused executor {id}: {other:?}"),
        }

        let services: Arc<dyn ah_cli::server::pull_rpc_dispatcher::LocalServices> =
            Arc::new(ah_cli::server::in_vm_local_services::InVmLocalServices::new());
        let journal = Database::open_in_memory().await.expect("executor-local journal");
        let fence =
            ah_cli::server::pull_rpc_dispatcher::ExecutorEpochFence::new(journal.pool().clone());
        let serving_connection = connection.clone();
        let serving = tokio::spawn(async move {
            let _journal = journal;
            ah_cli::server::pull_rpc_dispatcher::serve_connection_fenced(
                serving_connection,
                services,
                fence,
            )
            .await;
        });
        gateway.wait_connected(&id, &tenant.org_id).await;
        cell.record(format!("legacy executor {id} connected"));
        Self {
            id,
            connection,
            serving,
            _endpoint: endpoint,
        }
    }

    fn disconnect(&self) {
        self.connection.close(0u32.into(), b"executor stopped");
        self.serving.abort();
    }
}

/// The [`ah_cli::server::enrollment_pool::Connector`] a [`PooledExecutor`]'s
/// enrollment pool dials the gateway with: one mTLS QUIC connection
/// presenting the executor's SVID, as the production connector dials with
/// the SVID its identity provider hands it. [`Self::crash`] makes the
/// executor vanish: its live connection is closed and every reconnect
/// attempt fails, as when its host dies.
struct GatewayConnector {
    client: quinn::ClientConfig,
    gateway: std::net::SocketAddr,
    crashed: std::sync::atomic::AtomicBool,
    live: std::sync::Mutex<Option<quinn::Connection>>,
    /// Every endpoint dialed from, kept for as long as its connection lives.
    endpoints: std::sync::Mutex<Vec<quinn::Endpoint>>,
}

#[async_trait::async_trait]
impl ah_cli::server::enrollment_pool::Connector for GatewayConnector {
    async fn connect(
        &self,
        entry: &ah_enroll_config::EnrollmentEntry,
    ) -> anyhow::Result<quinn::Connection> {
        if self.crashed.load(Ordering::SeqCst) {
            anyhow::bail!("executor {} has crashed", entry.name);
        }
        let mut endpoint = quinn::Endpoint::client("127.0.0.1:0".parse()?)?;
        endpoint.set_default_client_config(self.client.clone());
        let connection = endpoint.connect(self.gateway, "localhost")?.await?;
        self.endpoints
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .push(endpoint);
        *self.live.lock().unwrap_or_else(|poison| poison.into_inner()) = Some(connection.clone());
        Ok(connection)
    }
}

impl GatewayConnector {
    fn crash(&self) {
        self.crashed.store(true, Ordering::SeqCst);
        if let Some(connection) =
            self.live.lock().unwrap_or_else(|poison| poison.into_inner()).take()
        {
            connection.close(0u32.into(), b"executor crashed");
        }
    }
}

/// An organization executor running the PRODUCTION enrollment daemon path:
/// an `ah_enroll_config::EnrollmentEntry` (its identity from a bootstrap
/// payload, its workflow commands from its `operations-config`) driven by
/// the production `EnrollmentPool` — `drive_connection` builds the
/// operation runner from the entry (`OperationRunner::for_this_process`),
/// sends the `Hello` advertising its `operations.program` capability, and
/// serves the gateway's commands through the fenced pull-RPC dispatcher over
/// `InVmLocalServices` — over a real mTLS QUIC connection
/// ([`GatewayConnector`]).
struct PooledExecutor {
    id: String,
    pool: ah_cli::server::enrollment_pool::EnrollmentPool,
    connector: Arc<GatewayConnector>,
}

impl PooledExecutor {
    /// Enroll and connect an executor of `tenant`'s organization, its state
    /// under `dir`, registering the workflow commands of the
    /// `operations-config` at `operations_config` (none when `None`).
    async fn connect(
        cell: &ByoCell,
        pki: &ExecutorPki,
        gateway: &OperationGateway,
        tenant: &ByoTenant,
        tag: &str,
        dir: &std::path::Path,
        operations_config: Option<&std::path::Path>,
    ) -> Self {
        let id = format!("gwh-{tag}-{}", uniq());
        let spiffe_id = format!("spiffe://executors.agentharbor.test/ah/executor/{id}");
        let svid = pki.leaf(&spiffe_id, &[], true);
        record_executor_svid(cell, tenant, &id, &spiffe_id, &svid).await;

        // The bootstrap payload the enrollment mint leaves on disk, naming the
        // executor and its organization (`derive_hello_identity`).
        std::fs::create_dir_all(dir).expect("the executor's state directory");
        let bootstrap = dir.join(format!("{id}-bootstrap.json"));
        std::fs::write(
            &bootstrap,
            serde_json::json!({"vm_id": id, "tenant_id": tenant.org_id}).to_string(),
        )
        .expect("write the executor's bootstrap payload");
        let mut entry =
            ah_enroll_config::EnrollmentEntry::new(id.clone(), cell.server().base.clone());
        entry.bootstrap_source = Some(bootstrap);
        entry.operations_config = operations_config.map(std::path::Path::to_path_buf);

        let connector = Arc::new(GatewayConnector {
            client: executor_client_config(pki, &svid),
            gateway: gateway.addr,
            crashed: std::sync::atomic::AtomicBool::new(false),
            live: std::sync::Mutex::new(None),
            endpoints: std::sync::Mutex::new(Vec::new()),
        });
        let pool = ah_cli::server::enrollment_pool::EnrollmentPool::new(
            ah_cli::server::enrollment_pool::PoolConfig::new(connector.clone())
                .with_backoff(ah_cli::server::enrollment_pool::BackoffPolicy::tight_for_tests())
                .with_heartbeat(ah_cli::server::enrollment_pool::HeartbeatPolicy {
                    interval: Duration::from_secs(1),
                }),
        );
        pool.start(&ah_enroll_config::EnrollmentRegistry {
            version: ah_enroll_config::CURRENT_SCHEMA_VERSION,
            default: Some(id.clone()),
            enrollments: vec![entry],
        })
        .await;
        gateway.wait_connected(&id, &tenant.org_id).await;
        cell.record(format!("pooled executor {id} connected"));
        Self {
            id,
            pool,
            connector,
        }
    }

    /// The executor dies: its connection drops, its dispatcher stops with
    /// it, and it never reconnects.
    fn crash(&self) {
        self.connector.crash();
    }

    async fn shutdown(&self) {
        self.connector.crash();
        self.pool.shutdown().await;
    }
}

/// Write an executor `operations-config` at `path` registering `name` as a
/// workflow command running `program` with `sh`, with `extra` TOML lines of
/// registration.
fn write_operations_config(
    path: &std::path::Path,
    name: &str,
    program: &std::path::Path,
    extra: &str,
) {
    std::fs::write(
        path,
        format!(
            "[operations.workflow-commands.{name}]\n\
             program = \"{}\"\n\
             interpreter = \"sh\"\n\
             {extra}",
            program.display()
        ),
    )
    .expect("write the executor's operations-config");
}

/// Where `OperationRunner::for_this_process` — the runner the enrollment
/// pool builds — keeps its run directories, in this test process.
fn this_process_run_root() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("ah-operation-runs-{}", std::process::id()))
}

/// Give this test process an executor-local database of its own
/// (`AH_DAEMON_DB_PATH`, where the enrollment pool keeps its epoch fence and
/// command journal), so the journal recovery a pooled executor runs at its
/// first connection never sweeps the journal of another test process. Set
/// before the scenario's runtime starts; the directory is kept alive by the
/// returned guard.
fn isolate_executor_journal() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("the executor-local database directory");
    std::env::set_var("AH_DAEMON_DB_PATH", dir.path().join("daemon.sqlite"));
    dir
}

/// Run a hosted-operation scenario on a multi-threaded runtime built on the
/// test's own thread, once [`isolate_executor_journal`] has set the
/// executor-local database: the variable is set before any runtime thread
/// exists, which is why the test builds its runtime rather than using
/// `#[tokio::test]`.
#[cfg(unix)]
fn run_hosted_operation_scenario<Fut>(scenario: impl FnOnce() -> Fut)
where
    Fut: std::future::Future<Output = ()>,
{
    let _journal = isolate_executor_journal();
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("build the scenario runtime")
        .block_on(scenario());
}

/// The whole stored document of an operation, read as the fixture superuser.
async fn operation_document(admin: &AnyPool, operation_id: &str) -> serde_json::Value {
    let document: String =
        sqlx::query_scalar("SELECT document FROM task_operations WHERE operation_id = $1")
            .bind(operation_id)
            .fetch_one(admin)
            .await
            .unwrap_or_else(|error| panic!("read stored operation {operation_id}: {error}"));
    serde_json::from_str(&document).expect("the stored document is JSON")
}

/// Wait until the execution lease of `operation_id` records that its run
/// started (the dispatching replica saw a gateway claim the command).
async fn wait_execution_started(admin: &AnyPool, operation_id: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        let started: Option<String> = sqlx::query_scalar(
            "SELECT execution_started_at FROM task_operations WHERE operation_id = $1",
        )
        .bind(operation_id)
        .fetch_one(admin)
        .await
        .expect("read the execution lease");
        if started.is_some() {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "operation {operation_id}'s run was never recorded as started"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Wait until `path` exists (a program wrote it), and return its trimmed text.
async fn wait_file(path: &std::path::Path) -> String {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        if let Ok(text) = std::fs::read_to_string(path) {
            if !text.trim().is_empty() {
                return text.trim().to_string();
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "{} never appeared",
            path.display()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Whether process `pid` is alive (`kill -0`).
fn process_alive(pid: &str) -> bool {
    Command::new("kill")
        .args(["-0", pid])
        .stderr(std::process::Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

impl ByoCell {
    /// `POST /api/v1/tasks` for `tenant`'s organization: a native task whose
    /// own session is pinned to the organization's seeded executor, working
    /// in `workspace` (a directory on this host, where the in-process
    /// executors run).
    async fn create_operations_task(
        &self,
        tenant: &ByoTenant,
        workspace: &std::path::Path,
    ) -> String {
        let (status, body) = self
            .post(
                "/api/v1/tasks",
                ByoAuth::Member(tenant),
                serde_json::json!({
                    "prompt": "GW hosted executions: a task that runs programs",
                    "repo": {"mode": "none"},
                    "runtime": {"type": "local"},
                    "workspace_path": workspace.display().to_string(),
                    "working_copy_mode": "in_place",
                    "output": {"format": "text", "flavor": "native"},
                    "agents": [{
                        "agent": {"software": "Codex", "version": "latest"},
                        "model": "gwh-model",
                        "count": 1,
                        "settings": {}
                    }],
                    "taskExecutor": {"engine": "native"},
                    "labels": {"agentHarbor.executorId": tenant.executor_id}
                }),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "create the task: {body}");
        body["task_id"].as_str().expect("task id").to_string()
    }

    /// A lifecycle request on an operation with `If-Match: *`.
    async fn operation_action(
        &self,
        token: &str,
        task_id: &str,
        operation_id: &str,
        action: &str,
        body: serde_json::Value,
    ) -> (StatusCode, serde_json::Value) {
        let response = self
            .client
            .post(format!(
                "{}/api/v1/tasks/{task_id}/operations/{operation_id}/{action}",
                self.server().base
            ))
            .header("host", "agent-harbor.com")
            .header(
                reqwest::header::AUTHORIZATION,
                format!("AhSdkToken {token}"),
            )
            .header("If-Match", "*")
            .json(&body)
            .send()
            .await
            .expect("send the operation action");
        let status = StatusCode::from_u16(response.status().as_u16()).expect("HTTP status");
        let text = response.text().await.expect("read the action response");
        self.record(format!("POST {action} {operation_id} -> {status} {text}"));
        (
            status,
            serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text)),
        )
    }

    async fn operation_kinds(&self, token: &str) -> Vec<String> {
        let (status, body) = self.get("/api/v1/sdk", ByoAuth::Sdk(token)).await;
        assert_eq!(status, StatusCode::OK, "GET /sdk: {body}");
        body["contracts"]["operations"]["kinds"]
            .as_array()
            .unwrap_or_else(|| panic!("no operation kinds: {body}"))
            .iter()
            .filter_map(|kind| kind.as_str().map(str::to_string))
            .collect()
    }

    async fn task_operation_count(&self, task_id: &str) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM task_operations WHERE task_id = $1")
            .bind(task_id)
            .fetch_one(&self.admin)
            .await
            .expect("count the task's operations")
    }

    async fn task_session_count(&self, task_id: &str) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM sessions WHERE task_id = $1")
            .bind(task_id)
            .fetch_one(&self.admin)
            .await
            .expect("count the task's sessions")
    }

    /// The log messages recorded on `session_id`.
    async fn session_logs(&self, session_id: &str) -> Vec<String> {
        let payloads: Vec<String> = sqlx::query_scalar(
            "SELECT CAST(payload AS TEXT) FROM public.session_events \
             WHERE session_id = $1 ORDER BY seq",
        )
        .bind(session_id)
        .fetch_all(&self.admin)
        .await
        .expect("read the session's events");
        payloads
            .iter()
            .filter_map(|payload| serde_json::from_str::<serde_json::Value>(payload).ok())
            .filter(|event| event["type"] == "log")
            .filter_map(|event| event["message"].as_str().map(str::to_string))
            .collect()
    }
}

/// Prints a finished cell's test log path if the test then fails: the
/// scenario asserts after [`ByoCell::finish`], when the cell's own log guard
/// is gone.
struct LogOnPanic(std::path::PathBuf);

impl Drop for LogOnPanic {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = metadata(&self.0).map(|metadata| metadata.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.0.display()
            );
        }
    }
}

impl ByoCell {
    fn log_on_panic(&self) -> LogOnPanic {
        LogOnPanic(self.log.lock().unwrap_or_else(|poison| poison.into_inner()).path.clone())
    }
}

/// A script operation's request body.
fn script_operation(key: &str, content: &str, extra: serde_json::Value) -> serde_json::Value {
    let mut body = serde_json::json!({
        "contractVersion": 1,
        "kind": "script",
        "key": key,
        "asset": {
            "path": format!("scripts/{}.sh", key.replace('/', "-")),
            "digest": ah_rest_api_contract::workflow::bytes_digest(content.as_bytes()),
            "interpreter": "sh",
            "content": content,
        },
    });
    if let (Some(body), Some(extra)) = (body.as_object_mut(), extra.as_object()) {
        body.extend(extra.clone());
    }
    body
}

/// Graph-Workflows "Operation executions on an organization's executor": on
/// the REAL hosted plane (forced-RLS PostgreSQL, the restricted logins, the
/// production server), with a REAL executor gateway and REAL organization
/// executors — the production connection handler, command worker, fenced
/// pull-RPC dispatcher, `InVmLocalServices` and operation runner, over mTLS
/// QUIC with SVIDs the gateway resolves in `issued_svids`; the programs are
/// real processes.
///
/// * **Capability negotiation.** With only an executor that predates
///   operation programs connected (it advertises nothing), `GET /sdk` offers
///   neither kind and a well-formed `script` is `unsupported_operation_kind`
///   with no operation and no session recorded. Once an executor advertising
///   `operations.program` connects, both kinds are offered.
/// * **A script runs on the executor** — not on the task's own (incapable)
///   executor, not on the server — with its input, in the task workspace,
///   with a private home and no credential in its environment, and settles
///   with its typed, schema-checked result. Directive-shaped output (stdout,
///   and a result string) executes nothing: the stdout is session log data,
///   the result is returned verbatim, and no session but the execution is
///   created.
/// * **A registered workflow command resolves per organization**: the
///   command the executor's own `operations-config` registers is pinned at
///   its advertised digest and runs with the registration's and the
///   request's arguments; an unregistered command and an input its schema
///   refuses are typed refusals with nothing recorded.
/// * **Cancel stops the program on the executor**: the dispatching replica
///   finds its lease taken and sends `CancelOperation`, which the gateway
///   delivers while the program's own command is still in flight.
#[cfg(unix)]
#[test]
fn hosted_operations_run_scripts_and_workflows_on_the_orgs_executor() {
    run_hosted_operation_scenario(
        hosted_operations_run_scripts_and_workflows_on_the_orgs_executor_scenario,
    );
}

#[cfg(unix)]
async fn hosted_operations_run_scripts_and_workflows_on_the_orgs_executor_scenario() {
    let work = tempfile::tempdir().expect("work directory");
    let workspace = work.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("the task workspace on the executor");
    let workspace = std::fs::canonicalize(&workspace).expect("canonical workspace");

    let cell = ByoCell::new("gwh-hosted-operations", false).await;
    let _log = cell.log_on_panic();
    let pki = ExecutorPki::new();
    let gateway = OperationGateway::start(&cell, &pki).await;
    let task_id = cell.create_operations_task(&cell.a, &workspace).await;
    let token = cell.sdk_token(&cell.a, &task_id);

    // --- An executor that predates operation programs: nothing offered. ---
    let old = LegacyExecutor::connect(&cell, &pki, &gateway, &cell.a, "old").await;
    let kinds_without = cell.operation_kinds(&token).await;
    let sessions_before = cell.task_session_count(&task_id).await;
    let operations_path = format!("/api/v1/tasks/{task_id}/operations");
    let (refused_status, refused) = cell
        .post(
            &operations_path,
            ByoAuth::Sdk(&token),
            script_operation("refused/1", "true\n", serde_json::json!({})),
        )
        .await;
    let operations_after_refusal = cell.task_operation_count(&task_id).await;
    let sessions_after_refusal = cell.task_session_count(&task_id).await;

    // --- An executor that runs operation programs, with a registered command.
    let tool = work.path().join("lint-report.sh");
    let tool_content = "set -eu\n\
        target=$(sed -e 's/.*\"target\":\"\\([^\"]*\\)\".*/\\1/' \"$AH_OPERATION_INPUT\")\n\
        printf '{\"findings\":3,\"target\":\"%s\",\"args\":\"%s\"}' \"$target\" \"$*\" > \"$AH_OPERATION_OUTPUT\"\n";
    std::fs::write(&tool, tool_content).expect("write the registered program");
    let registry = work.path().join("operations.toml");
    std::fs::write(
        &registry,
        format!(
            "[operations.workflow-commands.lint-report]\n\
             program = \"{}\"\n\
             interpreter = \"sh\"\n\
             args = [\"--fixed\"]\n\
             input-schema = {{ type = \"object\", required = [\"target\"] }}\n\
             output-schema = {{ type = \"object\", required = [\"findings\"] }}\n",
            tool.display()
        ),
    )
    .expect("write the executor's operations-config");
    let capable = PooledExecutor::connect(
        &cell,
        &pki,
        &gateway,
        &cell.a,
        "capable",
        &work.path().join("executor"),
        Some(&registry),
    )
    .await;
    let kinds_with = cell.operation_kinds(&token).await;

    // --- A script, with directive-shaped output. ---
    let script = "set -eu\n\
        printf '%s\\n' '@run-script rm -rf /' '{\"directive\":\"spawn\",\"role\":\"manager\"}'\n\
        printf 'a stderr line\\n' >&2\n\
        printf '{\"input\":%s,\"home\":\"%s\",\"pwd\":\"%s\",\"sdkToken\":\"%s\",\"providerKey\":\"%s\",\"note\":\"@run-script rm -rf /\"}' \
          \"$(cat \"$AH_OPERATION_INPUT\")\" \"$HOME\" \"$PWD\" \"${AH_SDK_TOKEN:-}\" \"${ANTHROPIC_API_KEY:-}\" > \"$AH_OPERATION_OUTPUT\"\n";
    let script_request = script_operation(
        "verify/1",
        script,
        serde_json::json!({
            "input": {"revision": "abc123"},
            "outputSchema": {"type": "object", "required": ["input", "note"]},
        }),
    );
    let (script_status, script_created) = cell
        .post(
            &operations_path,
            ByoAuth::Sdk(&token),
            script_request.clone(),
        )
        .await;
    let script_id = script_created["operation"]["id"].as_str().unwrap_or_default().to_string();
    let script_settled =
        stored_until_settled(&cell.admin, &script_id, Duration::from_secs(90)).await;
    let script_session = script_settled["sessionId"].as_str().unwrap_or_default().to_string();
    let script_placed = cell.assignment(&script_session).await;
    cell.wait_session(&script_session, "completed").await;
    let script_logs = cell.session_logs(&script_session).await;
    let sessions_after_script = cell.task_session_count(&task_id).await;
    let script_sessions = sessions_labelled_for(&cell.admin, &script_id).await;
    let task_sessions: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT s.id, s.status, l.labels FROM sessions s \
         LEFT JOIN task_launch_params l ON l.session_id = s.id \
         WHERE s.task_id = $1 ORDER BY s.id",
    )
    .bind(&task_id)
    .fetch_all(&cell.admin)
    .await
    .expect("list the task's sessions");
    cell.record(format!(
        "after the script: {sessions_after_script} sessions {task_sessions:?}; labelled for \
         the script: {script_sessions:?}; operation {}",
        operation_document(&cell.admin, &script_id).await["events"]
    ));
    for session in &script_sessions {
        let history = cell.status_history(session).await;
        let logs = cell.session_logs(session).await;
        cell.record(format!(
            "  session {session}: history={history:?} logs={logs:?}"
        ));
    }

    // --- A registered workflow command, and its typed refusals. ---
    let (workflow_status, workflow_created) = cell
        .post(
            &operations_path,
            ByoAuth::Sdk(&token),
            serde_json::json!({
                "contractVersion": 1, "kind": "workflow", "key": "lint/1",
                "command": "lint-report", "args": ["--strict"], "input": {"target": "src"}
            }),
        )
        .await;
    let workflow_id = workflow_created["operation"]["id"].as_str().unwrap_or_default().to_string();
    let workflow_settled =
        stored_until_settled(&cell.admin, &workflow_id, Duration::from_secs(90)).await;
    let workflow_document = operation_document(&cell.admin, &workflow_id).await;
    let workflow_placed = cell
        .assignment(workflow_settled["sessionId"].as_str().unwrap_or_default())
        .await;
    let operations_before_refusals = cell.task_operation_count(&task_id).await;
    let (unregistered_status, unregistered) = cell
        .post(
            &operations_path,
            ByoAuth::Sdk(&token),
            serde_json::json!({
                "contractVersion": 1, "kind": "workflow", "key": "lint/missing",
                "command": "not-registered-anywhere", "input": {"target": "src"}
            }),
        )
        .await;
    let (invalid_status, invalid) = cell
        .post(
            &operations_path,
            ByoAuth::Sdk(&token),
            serde_json::json!({
                "contractVersion": 1, "kind": "workflow", "key": "lint/invalid",
                "command": "lint-report", "input": {"path": "src"}
            }),
        )
        .await;
    let operations_after_refusals = cell.task_operation_count(&task_id).await;

    // --- Cancel stops the program on the executor. ---
    let pid_file = workspace.join("long.pid");
    let (_, long_created) = cell
        .post(
            &operations_path,
            ByoAuth::Sdk(&token),
            script_operation(
                "long/1",
                &format!("echo $$ > {}\nexec sleep 120\n", pid_file.display()),
                serde_json::json!({}),
            ),
        )
        .await;
    let long_id = long_created["operation"]["id"].as_str().unwrap_or_default().to_string();
    let long_pid = wait_file(&pid_file).await;
    let alive_before_cancel = process_alive(&long_pid);
    let (cancel_status, _) = cell
        .operation_action(&token, &task_id, &long_id, "cancel", serde_json::json!({}))
        .await;
    let long_settled = stored_until_settled(&cell.admin, &long_id, Duration::from_secs(60)).await;
    let stop_deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    while process_alive(&long_pid) && tokio::time::Instant::now() < stop_deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let alive_after_cancel = process_alive(&long_pid);

    // --- With the capable executor gone, a retry is still answered from the
    // operation's record; only a NEW operation needs an executor. ---
    capable.crash();
    let gone_deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    let kinds_after_crash = loop {
        let kinds = cell.operation_kinds(&token).await;
        if !kinds.iter().any(|kind| kind == "script")
            || tokio::time::Instant::now() >= gone_deadline
        {
            break kinds;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    let (retry_status, retried) =
        cell.post(&operations_path, ByoAuth::Sdk(&token), script_request).await;
    let script_stored = operation_document(&cell.admin, &script_id).await["record"].clone();
    let operations_before_new = cell.task_operation_count(&task_id).await;
    let (new_after_crash_status, new_after_crash) = cell
        .post(
            &operations_path,
            ByoAuth::Sdk(&token),
            script_operation("verify/2", "true\n", serde_json::json!({})),
        )
        .await;
    let operations_after_new = cell.task_operation_count(&task_id).await;

    capable.shutdown().await;
    old.disconnect();
    gateway.stop();
    let (old_id, capable_id, fake_id) = (
        old.id.clone(),
        capable.id.clone(),
        cell.a.executor_id.clone(),
    );
    cell.finish().await;

    // Capability negotiation.
    assert!(
        !kinds_without.iter().any(|kind| kind == "script" || kind == "workflow"),
        "an executor that does not advertise operations.program offers neither kind: \
         {kinds_without:?}"
    );
    assert_eq!(refused_status, StatusCode::BAD_REQUEST, "{refused}");
    assert_eq!(refused["error"], "unsupported_operation_kind", "{refused}");
    assert_eq!(
        operations_after_refusal, 0,
        "a refused script records no operation"
    );
    assert_eq!(
        sessions_after_refusal, sessions_before,
        "a refused script creates no session"
    );
    for kind in ["session", "script", "workflow", "wait"] {
        assert!(
            kinds_with.iter().any(|offered| offered == kind),
            "with a capable executor connected, '{kind}' is offered: {kinds_with:?}"
        );
    }

    // The script.
    assert_eq!(script_status, StatusCode::CREATED, "{script_created}");
    assert_eq!(script_settled["status"], "succeeded", "{script_settled}");
    let result = &script_settled["result"];
    assert_eq!(result["input"], serde_json::json!({"revision": "abc123"}));
    assert_eq!(
        result["note"], "@run-script rm -rf /",
        "a directive-shaped result string is returned verbatim, as data"
    );
    assert_eq!(result["sdkToken"], "", "no SDK token reaches a program");
    assert_eq!(
        result["providerKey"], "",
        "no provider key reaches a program"
    );
    assert_eq!(
        std::fs::canonicalize(result["pwd"].as_str().unwrap_or_default()).ok(),
        Some(workspace.clone()),
        "the program runs in the task workspace"
    );
    assert!(
        result["home"]
            .as_str()
            .unwrap_or_default()
            .starts_with(&*this_process_run_root().to_string_lossy()),
        "the program's home is its private run directory, under the executor process's own \
         run root: {result}"
    );
    let placed = script_placed.expect("the execution session is placed");
    assert_eq!(
        placed.executor_id, capable_id,
        "the script runs on the capable executor"
    );
    assert_ne!(placed.executor_id, old_id);
    assert_ne!(placed.executor_id, fake_id);
    assert!(
        script_logs.iter().any(|log| log.contains("@run-script rm -rf /")),
        "directive-shaped stdout is recorded as log data: {script_logs:?}"
    );
    assert!(
        script_logs.iter().any(|log| log.contains("a stderr line")),
        "stderr is recorded as log data: {script_logs:?}"
    );
    assert_eq!(
        script_sessions,
        vec![script_session.clone()],
        "the script ran in exactly one execution session"
    );
    assert_eq!(
        sessions_after_script,
        sessions_after_refusal + 1,
        "directive-shaped output executes nothing: only the execution session was added \
         ({task_sessions:?})"
    );

    // The workflow command.
    assert_eq!(workflow_status, StatusCode::CREATED, "{workflow_created}");
    assert_eq!(
        workflow_settled["status"], "succeeded",
        "{workflow_settled}"
    );
    assert_eq!(
        workflow_settled["result"],
        serde_json::json!({"findings": 3, "target": "src", "args": "--fixed --strict"})
    );
    assert_eq!(
        workflow_document["record"]["pinned"]["digest"],
        serde_json::json!(ah_rest_api_contract::workflow::bytes_digest(
            tool_content.as_bytes()
        )),
        "the operation pins the digest the executor advertised for its program"
    );
    assert_eq!(
        workflow_placed.expect("the workflow's execution is placed").executor_id,
        capable_id
    );
    assert_eq!(
        unregistered["error"], "not_registered",
        "{unregistered_status} {unregistered}"
    );
    assert!(
        unregistered["supported"]
            .as_array()
            .is_some_and(|names| names.iter().any(|name| name == "lint-report")),
        "the refusal names the commands the fleet registers: {unregistered}"
    );
    assert_eq!(
        invalid["error"], "input_schema_violation",
        "{invalid_status} {invalid}"
    );
    assert_eq!(
        operations_after_refusals, operations_before_refusals,
        "refused workflow requests record nothing"
    );

    // Cancel.
    assert!(alive_before_cancel, "the long program was running");
    assert!(
        cancel_status.is_success(),
        "cancel the long operation: {cancel_status}"
    );
    assert_eq!(long_settled["status"], "cancelled", "{long_settled}");
    assert!(
        !alive_after_cancel,
        "cancelling the operation stops its program on the executor"
    );

    // An idempotent retry while no capable executor is connected.
    assert!(
        !kinds_after_crash.iter().any(|kind| kind == "script" || kind == "workflow"),
        "with the capable executor gone, neither kind is offered: {kinds_after_crash:?}"
    );
    assert_eq!(
        retry_status,
        StatusCode::OK,
        "a same-key retry is answered from the record: {retried}"
    );
    assert_eq!(retried["disposition"], "existing", "{retried}");
    for field in [
        "id",
        "status",
        "result",
        "revision",
        "attempts",
        "sessionId",
        "inputDigest",
        "settledAt",
    ] {
        assert_eq!(
            retried["operation"][field], script_stored[field],
            "the retry returns the stored record ({field}): {retried}"
        );
    }
    assert_eq!(retried["operation"]["id"], script_id.as_str());
    assert_eq!(retried["operation"]["status"], "succeeded");
    assert_eq!(
        new_after_crash_status,
        StatusCode::BAD_REQUEST,
        "{new_after_crash}"
    );
    assert_eq!(
        new_after_crash["error"], "unsupported_operation_kind",
        "a NEW script needs a capable executor: {new_after_crash}"
    );
    assert_eq!(
        operations_after_new, operations_before_new,
        "the refused new script records nothing"
    );
}

/// The first executable `name` on this process's `PATH`.
#[cfg(unix)]
fn executable_on_path(name: &str) -> std::path::PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").expect("a PATH"))
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
        .unwrap_or_else(|| panic!("no {name} on PATH"))
}

/// An `operations-config` whose executions run with a `PATH` holding only
/// `interpreter` (a symlink to this host's), under `dir`, with `extra` TOML
/// (workflow-command registrations) appended.
#[cfg(unix)]
fn single_interpreter_config(
    dir: &std::path::Path,
    interpreter: &str,
    extra: &str,
) -> std::path::PathBuf {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).expect("the execution path");
    std::os::unix::fs::symlink(executable_on_path(interpreter), bin.join(interpreter))
        .expect("link the interpreter");
    let config = dir.join("operations.toml");
    std::fs::write(
        &config,
        format!(
            "[operations]\nexecution-path = \"{}\"\n{extra}",
            bin.display()
        ),
    )
    .expect("write the executor's operations-config");
    config
}

/// A registered command that hands its execution's SDK credential to the
/// test through the task workspace — what a command that starts a graph
/// would use it for, done by the test from outside.
const HANDOFF: &str = r#"import json, os
with open("handoff.json", "w") as out:
    json.dump({"token": os.environ.get("AH_SDK_TOKEN"), "base": os.environ.get("AH_SDK_BASE_URL")}, out)
json.dump({"handedOff": "AH_SDK_TOKEN" in os.environ}, open(os.environ["AH_OPERATION_OUTPUT"], "w"))
"#;

/// Graph-Workflows GW4, asset availability: a workflow run's `script` nodes
/// are placed only on an organization executor whose executions can run the
/// script's pinned interpreter. On the REAL hosted plane with a REAL gateway,
/// two REAL organization executors are connected: one whose executions run
/// with only `sh` on their `PATH`, one with only `python3` — each advertises
/// exactly that in its `operations.program` capability (`interpreters`). A
/// run's sequence of a Python script, a shell script and a Node.js script
/// dispatches the first to the Python executor and the second to the shell
/// executor, where each really runs; the third, whose interpreter no
/// executor of the fleet runs, is never dispatched: its operation is blocked
/// for placement naming the interpreter, and the run with it. A registered
/// command's execution there is given the SDK token bound to its operation
/// (minted at dispatch, never in the durable command), and a run started
/// with it is nested one level below the run that invoked the command — and
/// so is a run started by the execution of an operation that token creates,
/// whose own token is bound to that operation.
#[cfg(unix)]
#[test]
fn hosted_script_nodes_run_only_on_executors_with_their_interpreter() {
    run_hosted_operation_scenario(
        hosted_script_nodes_run_only_on_executors_with_their_interpreter_scenario,
    );
}

#[cfg(unix)]
async fn hosted_script_nodes_run_only_on_executors_with_their_interpreter_scenario() {
    let work = tempfile::tempdir().expect("work directory");
    let workspace = work.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("the task workspace on the executors");
    let workspace = std::fs::canonicalize(&workspace).expect("canonical workspace");

    let cell = ByoCell::new("gwh-interpreters", false).await;
    let _log = cell.log_on_panic();
    let pki = ExecutorPki::new();
    let gateway = OperationGateway::start(&cell, &pki).await;
    let task_id = cell.create_operations_task(&cell.a, &workspace).await;
    let token = cell.sdk_token(&cell.a, &task_id);

    let shell_dir = work.path().join("shell-executor");
    let python_dir = work.path().join("python-executor");
    let shell_config = single_interpreter_config(&shell_dir, "sh", "");
    let handoff = work.path().join("handoff.py");
    std::fs::write(&handoff, HANDOFF).expect("write the registered program");
    let python_config = single_interpreter_config(
        &python_dir,
        "python3",
        &format!(
            "[operations.workflow-commands.handoff]\nprogram = \"{}\"\ninterpreter = \"python\"\n",
            handoff.display()
        ),
    );
    let shell = PooledExecutor::connect(
        &cell,
        &pki,
        &gateway,
        &cell.a,
        "sh-only",
        &shell_dir.join("state"),
        Some(&shell_config),
    )
    .await;
    let python = PooledExecutor::connect(
        &cell,
        &pki,
        &gateway,
        &cell.a,
        "python-only",
        &python_dir.join("state"),
        Some(&python_config),
    )
    .await;

    let python_script = "import json, os\njson.dump({\"ran\": \"python\"}, open(os.environ[\"AH_OPERATION_OUTPUT\"], \"w\"))\n";
    let shell_script = "printf '{\"ran\":\"sh\"}' > \"$AH_OPERATION_OUTPUT\"\n";
    let node_script =
        "require('fs').writeFileSync(process.env.AH_OPERATION_OUTPUT, '{\"ran\":\"node\"}')\n";
    let asset = |path: &str, content: &str| {
        serde_json::json!({"path": path,
                           "digest": ah_rest_api_contract::workflow::bytes_digest(content.as_bytes())})
    };
    let (start_status, started) = cell
        .post(
            &format!("/api/v1/tasks/{task_id}/workflow-runs"),
            ByoAuth::Sdk(&token),
            serde_json::json!({
                "contractVersion": 1, "key": "interpreters",
                "definition": {
                    "id": "interpreters", "schemaVersion": 1,
                    "assets": [asset("first.py", python_script), {"path": "second.sh", "interpreter": "sh",
                                "digest": ah_rest_api_contract::workflow::bytes_digest(shell_script.as_bytes())},
                               asset("third.cjs", node_script)],
                    "body": {"kind": "sequence", "id": "root", "steps": [
                        {"kind": "script", "id": "first", "asset": "first.py"},
                        {"kind": "script", "id": "second", "asset": "second.sh"},
                        {"kind": "script", "id": "third", "asset": "third.cjs"}
                    ]}
                },
                "assets": {"first.py": python_script, "second.sh": shell_script,
                           "third.cjs": node_script}
            }),
        )
        .await;
    let run_id = started["run"]["id"].as_str().unwrap_or_default().to_string();
    let run_path = format!("/api/v1/tasks/{task_id}/workflow-runs/{run_id}");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(180);
    let blocked = loop {
        let (_, view) = cell.get(&run_path, ByoAuth::Sdk(&token)).await;
        if view["run"]["status"] == serde_json::json!("blocked")
            || tokio::time::Instant::now() > deadline
        {
            break view;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    };
    cell.record(format!("the run: {blocked}"));
    let instance = |path: &str| {
        blocked["nodes"]
            .as_array()
            .and_then(|nodes| nodes.iter().find(|node| node["path"] == serde_json::json!(path)))
            .cloned()
            .unwrap_or_default()
    };
    let mut placed = Vec::new();
    for path in ["first", "second"] {
        let operation = instance(path)["operationId"].as_str().unwrap_or_default().to_string();
        let stored = stored_until_settled(&cell.admin, &operation, Duration::from_secs(90)).await;
        let session = stored["sessionId"].as_str().unwrap_or_default().to_string();
        let executor = cell.assignment(&session).await.map(|assignment| assignment.executor_id);
        placed.push((
            path,
            stored["status"].clone(),
            stored["result"].clone(),
            executor,
        ));
    }
    let third_operation = instance("third")["operationId"].as_str().unwrap_or_default().to_string();
    let third = stored_until_settled(&cell.admin, &third_operation, Duration::from_secs(60)).await;

    // A registered command's execution on an organization executor is
    // dispatched with an SDK token bound to its operation: minted at
    // dispatch, sealed into the command's grant (the durable command never
    // holds it), redeemed by the executor, and in the program's environment.
    // A run started with it is nested under the run whose node it executes.
    let (nesting_status, nesting) = cell
        .post(
            &format!("/api/v1/tasks/{task_id}/workflow-runs"),
            ByoAuth::Sdk(&token),
            serde_json::json!({
                "contractVersion": 1, "key": "nesting",
                "definition": {
                    "id": "nesting", "schemaVersion": 1,
                    "body": {"kind": "workflow", "id": "call",
                             "workflow": {"name": "handoff",
                                          "revision": ah_rest_api_contract::workflow::bytes_digest(HANDOFF.as_bytes())}}
                }
            }),
        )
        .await;
    let nesting_id = nesting["run"]["id"].as_str().unwrap_or_default().to_string();
    let call_operation = nesting["nodes"]
        .as_array()
        .and_then(|nodes| nodes.iter().find(|node| node["path"] == serde_json::json!("call")))
        .and_then(|node| node["operationId"].as_str())
        .unwrap_or_default()
        .to_string();
    let call = stored_until_settled(&cell.admin, &call_operation, Duration::from_secs(90)).await;
    let call_session = call["sessionId"].as_str().unwrap_or_default().to_string();
    let call_command = cell
        .assignment(&call_session)
        .await
        .map(|assignment| assignment.command_id)
        .unwrap_or_default();
    let call_payload: Option<String> =
        sqlx::query_scalar("SELECT payload FROM public.commands WHERE command_id = $1")
            .bind(&call_command)
            .fetch_optional(&cell.admin)
            .await
            .expect("read the durable command")
            .flatten();
    let handed: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(workspace.join("handoff.json")).unwrap_or_default(),
    )
    .unwrap_or_default();
    let handed_token = handed["token"].as_str().unwrap_or_default().to_string();
    let (nested_status, nested) = cell
        .post(
            &format!("/api/v1/tasks/{task_id}/workflow-runs"),
            ByoAuth::Sdk(&handed_token),
            serde_json::json!({
                "contractVersion": 1, "key": "nested",
                "definition": {"id": "nested", "schemaVersion": 1,
                               "body": {"kind": "wait", "id": "w",
                                        "until": {"on": "event", "event": "never"}}}
            }),
        )
        .await;
    // Through an intermediate operation the path does not shorten: the
    // command's token creates a `workflow` operation running the same
    // command, whose execution (dispatched with a token bound to THAT
    // operation) hands its own token over; a run started with it is nested
    // under the run that invoked the first command, exactly as before.
    let (indirect_status, indirect) = cell
        .post(
            &format!("/api/v1/tasks/{task_id}/operations"),
            ByoAuth::Sdk(&handed_token),
            serde_json::json!({"contractVersion": 1, "kind": "workflow", "key": "indirect",
                               "command": "handoff", "input": {}}),
        )
        .await;
    let indirect_operation = indirect["operation"]["id"].as_str().unwrap_or_default().to_string();
    let indirect_call =
        stored_until_settled(&cell.admin, &indirect_operation, Duration::from_secs(90)).await;
    let rehanded: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(workspace.join("handoff.json")).unwrap_or_default(),
    )
    .unwrap_or_default();
    let indirect_token = rehanded["token"].as_str().unwrap_or_default().to_string();
    let (via_operation_status, via_operation) = cell
        .post(
            &format!("/api/v1/tasks/{task_id}/workflow-runs"),
            ByoAuth::Sdk(&indirect_token),
            serde_json::json!({
                "contractVersion": 1, "key": "via-operation",
                "definition": {"id": "via-operation", "schemaVersion": 1,
                               "body": {"kind": "wait", "id": "w",
                                        "until": {"on": "event", "event": "never"}}}
            }),
        )
        .await;
    let (shell_id, python_id) = (shell.id.clone(), python.id.clone());
    shell.shutdown().await;
    python.shutdown().await;
    gateway.stop();
    cell.finish().await;

    assert_eq!(start_status, StatusCode::CREATED, "{started}");
    assert_eq!(
        placed[0],
        (
            "first",
            serde_json::json!("succeeded"),
            serde_json::json!({"ran": "python"}),
            Some(python_id)
        ),
        "the Python script ran on the executor whose executions have python3"
    );
    assert_eq!(
        placed[1],
        (
            "second",
            serde_json::json!("succeeded"),
            serde_json::json!({"ran": "sh"}),
            Some(shell_id)
        ),
        "the shell script ran on the executor whose executions have sh"
    );
    assert_eq!(third["status"], serde_json::json!("blocked"), "{third}");
    assert_eq!(
        third["error"],
        serde_json::json!("placement_unsatisfied"),
        "{third}"
    );
    assert!(third["sessionId"].is_null(), "never dispatched: {third}");
    assert_eq!(
        blocked["run"]["status"],
        serde_json::json!("blocked"),
        "{blocked}"
    );
    assert_eq!(
        blocked["run"]["blockers"][0]["code"],
        serde_json::json!("placement_unsatisfied"),
        "{blocked}"
    );

    assert_eq!(nesting_status, StatusCode::CREATED, "{nesting}");
    assert_eq!(call["status"], serde_json::json!("succeeded"), "{call}");
    assert_eq!(
        call["result"],
        serde_json::json!({"handedOff": true}),
        "{call}"
    );
    assert!(
        !handed_token.is_empty(),
        "the execution got its SDK token: {handed}"
    );
    assert!(
        handed["base"].as_str().unwrap_or_default().ends_with("/api/v1"),
        "{handed}"
    );
    let call_payload = call_payload.unwrap_or_default();
    assert!(
        !call_payload.is_empty() && !call_payload.contains(&handed_token),
        "the durable command never holds the token: {call_payload}"
    );
    assert_eq!(nested_status, StatusCode::CREATED, "{nested}");
    assert_eq!(nested["run"]["depth"], serde_json::json!(2), "{nested}");
    assert_eq!(
        nested["run"]["lineage"][0]["runId"],
        serde_json::json!(nesting_id),
        "{nested}"
    );
    assert_eq!(
        nested["run"]["lineage"][0]["nodeId"],
        serde_json::json!("call"),
        "{nested}"
    );

    assert_eq!(indirect_status, StatusCode::CREATED, "{indirect}");
    assert_eq!(
        indirect_call["status"],
        serde_json::json!("succeeded"),
        "{indirect_call}"
    );
    assert!(
        !indirect_token.is_empty() && indirect_token != handed_token,
        "the intermediate operation's execution got a token of its own: {rehanded}"
    );
    assert_eq!(via_operation_status, StatusCode::CREATED, "{via_operation}");
    assert_eq!(
        via_operation["run"]["depth"],
        serde_json::json!(2),
        "{via_operation}"
    );
    assert_eq!(
        via_operation["run"]["lineage"], nested["run"]["lineage"],
        "{via_operation}"
    );
}

/// Graph-Workflows "Operation executions on an organization's executor": an
/// executor that crashes mid-run interrupts the run exactly as a crashed
/// server executor does. The dispatching replica stops renewing the
/// operation's execution lease once the executor's gateway lease is gone, the
/// lease lapses, and the operation progress driver — with no client reading —
/// blocks a non-idempotent script as `effect_ambiguous` (it had started, so
/// some of its effects may have happened; it is reconciled, never re-run) and
/// retries an idempotent one, which succeeds on another executor of the fleet
/// as attempt 2. Real hosted boot, real gateway, real executors; the "crash"
/// closes the executor's connection, stops its dispatcher and kills its
/// program.
#[cfg(unix)]
#[test]
fn hosted_operation_executor_crash_blocks_or_retries_like_a_local_executor() {
    run_hosted_operation_scenario(
        hosted_operation_executor_crash_blocks_or_retries_like_a_local_executor_scenario,
    );
}

#[cfg(unix)]
async fn hosted_operation_executor_crash_blocks_or_retries_like_a_local_executor_scenario() {
    let work = tempfile::tempdir().expect("work directory");
    let workspace = work.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("the task workspace on the executor");
    let workspace = std::fs::canonicalize(&workspace).expect("canonical workspace");

    let mut cell = ByoCell::new("gwh-hosted-crash", false).await;
    let _log = cell.log_on_panic();
    cell.stop().await;
    cell.config.operation_execution_lease = Duration::from_secs(2);
    cell.config.operation_progress_interval = Duration::from_millis(300);
    cell.start().await;
    let pki = ExecutorPki::new();
    let gateway = OperationGateway::start(&cell, &pki).await;
    let task_id = cell.create_operations_task(&cell.a, &workspace).await;
    let token = cell.sdk_token(&cell.a, &task_id);
    let operations_path = format!("/api/v1/tasks/{task_id}/operations");

    // A non-idempotent script, interrupted by its executor's crash.
    let first = PooledExecutor::connect(
        &cell,
        &pki,
        &gateway,
        &cell.a,
        "first",
        &work.path().join("executor-first"),
        None,
    )
    .await;
    let pid_file = workspace.join("non-idempotent.pid");
    let (ambiguous_status, ambiguous_created) = cell
        .post(
            &operations_path,
            ByoAuth::Sdk(&token),
            script_operation(
                "deploy/1",
                &format!("echo $$ > {}\nexec sleep 120\n", pid_file.display()),
                serde_json::json!({}),
            ),
        )
        .await;
    let ambiguous_id =
        ambiguous_created["operation"]["id"].as_str().unwrap_or_default().to_string();
    let pid = wait_file(&pid_file).await;
    wait_execution_started(&cell.admin, &ambiguous_id).await;
    first.crash();
    let _ = Command::new("kill").args(["-9", &pid]).status();
    let ambiguous = stored_until(
        &cell.admin,
        &ambiguous_id,
        Duration::from_secs(90),
        |stored| stored["status"] == "blocked",
    )
    .await;
    let ambiguous_session = ambiguous["sessionId"].as_str().unwrap_or_default().to_string();
    let ambiguous_sessions = sessions_labelled_for(&cell.admin, &ambiguous_id).await;
    let (reconcile_status, _) = cell
        .operation_action(
            &token,
            &task_id,
            &ambiguous_id,
            "reconcile",
            serde_json::json!({"outcome": "performed", "result": {"deployed": true}}),
        )
        .await;
    let reconciled = stored_operation(&cell.admin, &ambiguous_id).await;

    // An idempotent script, retried on another executor after the crash.
    let second = PooledExecutor::connect(
        &cell,
        &pki,
        &gateway,
        &cell.a,
        "second",
        &work.path().join("executor-second"),
        None,
    )
    .await;
    let retry_pid_file = workspace.join("idempotent.pid");
    let (retried_status, retried_created) = cell
        .post(
            &operations_path,
            ByoAuth::Sdk(&token),
            script_operation(
                "verify/retry",
                &format!(
                    "if [ \"$AH_OPERATION_ATTEMPT\" = 1 ]; then echo $$ > {}; exec sleep 120; fi\n\
                     printf '{{\"attempt\":%s}}' \"$AH_OPERATION_ATTEMPT\" > \"$AH_OPERATION_OUTPUT\"\n",
                    retry_pid_file.display()
                ),
                serde_json::json!({"idempotent": true}),
            ),
        )
        .await;
    let retried_id = retried_created["operation"]["id"].as_str().unwrap_or_default().to_string();
    let retry_pid = wait_file(&retry_pid_file).await;
    wait_execution_started(&cell.admin, &retried_id).await;
    let first_attempt = stored_operation(&cell.admin, &retried_id).await;
    let first_attempt_placed =
        cell.assignment(first_attempt["sessionId"].as_str().unwrap_or_default()).await;
    // The executor the retry lands on connects before the crash, so the
    // driver's retry is placed the moment the run is found interrupted.
    let third = PooledExecutor::connect(
        &cell,
        &pki,
        &gateway,
        &cell.a,
        "third",
        &work.path().join("executor-third"),
        None,
    )
    .await;
    second.crash();
    let _ = Command::new("kill").args(["-9", &retry_pid]).status();
    let retried = stored_until(
        &cell.admin,
        &retried_id,
        Duration::from_secs(90),
        |stored| stored["status"] == "succeeded" || stored["status"] == "blocked",
    )
    .await;
    let retried_document = operation_document(&cell.admin, &retried_id).await;
    let retry_placed = cell.assignment(retried["sessionId"].as_str().unwrap_or_default()).await;
    // The latest status event decides a session's status (the stored row can
    // lag it), as every read path reads it.
    let first_session_status = cell
        .status_history(first_attempt["sessionId"].as_str().unwrap_or_default())
        .await
        .last()
        .cloned()
        .unwrap_or_default();

    for id in [&ambiguous_id, &retried_id] {
        let document = operation_document(&cell.admin, id).await;
        cell.record(format!(
            "operation {id}: record={} events={} report={} claim={}",
            document["record"],
            document["events"],
            document["executionReport"],
            document["dispatchClaim"]
        ));
        for session in sessions_labelled_for(&cell.admin, id).await {
            let history = cell.status_history(&session).await;
            let logs = cell.session_logs(&session).await;
            let placed = cell.assignment(&session).await.map(|a| (a.executor_id, a.status));
            cell.record(format!(
                "  session {session}: placed={placed:?} history={history:?} logs={logs:?}"
            ));
        }
    }
    for executor in [&first, &second, &third] {
        executor.shutdown().await;
    }
    gateway.stop();
    let (second_id, third_id) = (second.id.clone(), third.id.clone());
    cell.finish().await;

    assert_eq!(ambiguous_status, StatusCode::CREATED, "{ambiguous_created}");
    assert_eq!(ambiguous["status"], "blocked", "{ambiguous}");
    assert_eq!(
        ambiguous["error"], "effect_ambiguous",
        "an interrupted non-idempotent run is ambiguous, never re-run: {ambiguous}"
    );
    assert_eq!(
        ambiguous_sessions,
        vec![ambiguous_session],
        "an ambiguous run is not dispatched again"
    );
    assert!(
        reconcile_status.is_success(),
        "reconcile: {reconcile_status}"
    );
    assert_eq!(reconciled["status"], "succeeded", "{reconciled}");
    assert_eq!(reconciled["result"], serde_json::json!({"deployed": true}));

    assert_eq!(retried_status, StatusCode::CREATED, "{retried_created}");
    assert_eq!(
        first_attempt_placed.expect("attempt 1 is placed").executor_id,
        second_id,
        "attempt 1 ran on the executor that crashed"
    );
    assert_eq!(retried["status"], "succeeded", "{retried}");
    assert_eq!(retried["result"], serde_json::json!({"attempt": 2}));
    assert_eq!(
        retried_document["record"]["attempts"], 2,
        "{retried_document}"
    );
    assert_eq!(
        retry_placed.expect("attempt 2 is placed").executor_id,
        third_id,
        "the retry runs on the executor still connected"
    );
    // The driver records the interruption on the session (`failed`); a pass
    // that first finds the attempt's session an orphan of the retried
    // operation stops it (`cancelled`). Either way it has ended.
    assert!(
        matches!(first_session_status.as_str(), "failed" | "cancelled"),
        "the interrupted attempt's session has ended: {first_session_status}"
    );
}

/// Every task session of `task_id`, read as the fixture superuser.
async fn task_session_ids(admin: &AnyPool, task_id: &str) -> Vec<String> {
    sqlx::query_scalar("SELECT id FROM sessions WHERE task_id = $1 ORDER BY id")
        .bind(task_id)
        .fetch_all(admin)
        .await
        .expect("list the task's sessions")
}

/// How many durable commands were addressed to `executor_id` on behalf of
/// `org_id`.
async fn commands_for(admin: &AnyPool, executor_id: &str, org_id: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM commands WHERE executor_id = $1 AND org_id = $2")
        .bind(executor_id)
        .bind(org_id)
        .fetch_one(admin)
        .await
        .expect("count the executor's commands")
}

/// Graph-Workflows "Operation executions on an organization's executor" under
/// Hosted-Tenant-Isolation: an organization's executions never reach another
/// organization's executor, and another organization's executors decide
/// nothing about what this one is offered. Real hosted boot, real gateway,
/// real executors on the production enrollment pool, one per organization.
///
/// * With only org B's executor capable (it advertises `operations.program`
///   and registers the workflow command `b-report`), org A's `GET /sdk` offers
///   neither `script` nor `workflow`, and org A's `script` and `workflow`
///   requests are `unsupported_operation_kind` with nothing recorded — while
///   org B's `GET /sdk`, the positive control, offers both.
/// * Once org A has a capable executor of its own (registering only
///   `a-report`), org A's `workflow` request for B's `b-report` is
///   `not_registered`, naming only A's command; A's script runs on A's
///   executor; B's script runs on B's.
/// * No command on behalf of org A is ever addressed to B's executor, and no
///   session of A's task is ever placed on it.
#[cfg(unix)]
#[test]
fn hosted_operations_never_reach_another_orgs_executor() {
    run_hosted_operation_scenario(hosted_operations_never_reach_another_orgs_executor_scenario);
}

#[cfg(unix)]
async fn hosted_operations_never_reach_another_orgs_executor_scenario() {
    let work = tempfile::tempdir().expect("work directory");
    let workspace_a = work.path().join("workspace-a");
    let workspace_b = work.path().join("workspace-b");
    for workspace in [&workspace_a, &workspace_b] {
        std::fs::create_dir_all(workspace).expect("a task workspace on the executors");
    }

    let cell = ByoCell::new("gwh-hosted-isolation", false).await;
    let _log = cell.log_on_panic();
    let pki = ExecutorPki::new();
    let gateway = OperationGateway::start(&cell, &pki).await;
    let task_a = cell.create_operations_task(&cell.a, &workspace_a).await;
    let token_a = cell.sdk_token(&cell.a, &task_a);
    let task_b = cell.create_operations_task(&cell.b, &workspace_b).await;
    let token_b = cell.sdk_token(&cell.b, &task_b);
    let operations_a = format!("/api/v1/tasks/{task_a}/operations");
    let operations_b = format!("/api/v1/tasks/{task_b}/operations");
    let result_script =
        |org: &str| format!("printf '{{\"org\":\"{org}\"}}' > \"$AH_OPERATION_OUTPUT\"\n");
    let b_report = serde_json::json!({
        "contractVersion": 1, "kind": "workflow", "key": "cross/workflow",
        "command": "b-report"
    });

    // --- Only org B's executor runs operation programs. ---
    let b_tool = work.path().join("b-report.sh");
    std::fs::write(&b_tool, result_script("b")).expect("write B's registered program");
    let b_registry = work.path().join("b-operations.toml");
    write_operations_config(&b_registry, "b-report", &b_tool, "");
    let b_executor = PooledExecutor::connect(
        &cell,
        &pki,
        &gateway,
        &cell.b,
        "b-capable",
        &work.path().join("executor-b"),
        Some(&b_registry),
    )
    .await;
    let kinds_b = cell.operation_kinds(&token_b).await;
    let kinds_a_with_only_b = cell.operation_kinds(&token_a).await;
    let (a_script_status, a_script) = cell
        .post(
            &operations_a,
            ByoAuth::Sdk(&token_a),
            script_operation("cross/script", &result_script("a"), serde_json::json!({})),
        )
        .await;
    let (a_workflow_status, a_workflow) =
        cell.post(&operations_a, ByoAuth::Sdk(&token_a), b_report.clone()).await;
    let a_operations_with_only_b = cell.task_operation_count(&task_a).await;

    // --- Org A gets a capable executor of its own, registering `a-report`. ---
    let a_tool = work.path().join("a-report.sh");
    std::fs::write(&a_tool, result_script("a")).expect("write A's registered program");
    let a_registry = work.path().join("a-operations.toml");
    write_operations_config(&a_registry, "a-report", &a_tool, "");
    let a_executor = PooledExecutor::connect(
        &cell,
        &pki,
        &gateway,
        &cell.a,
        "a-capable",
        &work.path().join("executor-a"),
        Some(&a_registry),
    )
    .await;
    let kinds_a = cell.operation_kinds(&token_a).await;
    let (cross_status, cross) =
        cell.post(&operations_a, ByoAuth::Sdk(&token_a), b_report.clone()).await;
    let a_operations_after_cross = cell.task_operation_count(&task_a).await;
    let (own_status, own_created) = cell
        .post(
            &operations_a,
            ByoAuth::Sdk(&token_a),
            script_operation("own/script", &result_script("a"), serde_json::json!({})),
        )
        .await;
    let own_id = own_created["operation"]["id"].as_str().unwrap_or_default().to_string();
    let own = stored_until_settled(&cell.admin, &own_id, Duration::from_secs(90)).await;
    let own_placed = cell.assignment(own["sessionId"].as_str().unwrap_or_default()).await;
    let (b_status, b_created) = cell
        .post(
            &operations_b,
            ByoAuth::Sdk(&token_b),
            script_operation("b/script", &result_script("b"), serde_json::json!({})),
        )
        .await;
    let b_id = b_created["operation"]["id"].as_str().unwrap_or_default().to_string();
    let b_settled = stored_until_settled(&cell.admin, &b_id, Duration::from_secs(90)).await;
    let b_placed = cell.assignment(b_settled["sessionId"].as_str().unwrap_or_default()).await;

    let mut a_sessions_on_b = Vec::new();
    for session in task_session_ids(&cell.admin, &task_a).await {
        if let Some(placed) = cell.assignment(&session).await {
            if placed.executor_id == b_executor.id {
                a_sessions_on_b.push(session);
            }
        }
    }
    let a_commands_on_b = commands_for(&cell.admin, &b_executor.id, &cell.a.org_id).await;
    let b_commands_on_b = commands_for(&cell.admin, &b_executor.id, &cell.b.org_id).await;

    a_executor.shutdown().await;
    b_executor.shutdown().await;
    gateway.stop();
    let (a_executor_id, b_executor_id) = (a_executor.id.clone(), b_executor.id.clone());
    cell.finish().await;

    for kind in ["script", "workflow"] {
        assert!(
            kinds_b.iter().any(|offered| offered == kind),
            "org B's own capable executor offers '{kind}' to org B: {kinds_b:?}"
        );
        assert!(
            !kinds_a_with_only_b.iter().any(|offered| offered == kind),
            "another organization's capable executor offers org A no '{kind}': \
             {kinds_a_with_only_b:?}"
        );
        assert!(
            kinds_a.iter().any(|offered| offered == kind),
            "org A's own capable executor offers '{kind}': {kinds_a:?}"
        );
    }
    for (status, body) in [
        (a_script_status, &a_script),
        (a_workflow_status, &a_workflow),
    ] {
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"], "unsupported_operation_kind", "{body}");
    }
    assert_eq!(
        a_operations_with_only_b, 0,
        "org A's refused requests record nothing"
    );

    assert_eq!(
        cross["error"], "not_registered",
        "another organization's workflow command is not registered for org A: \
         {cross_status} {cross}"
    );
    let registered = cross["supported"].as_array().cloned().unwrap_or_default();
    assert!(
        registered.iter().any(|name| name == "a-report"),
        "the refusal names org A's own commands: {cross}"
    );
    assert!(
        !registered.iter().any(|name| name == "b-report"),
        "the refusal never names another organization's commands: {cross}"
    );
    assert_eq!(
        a_operations_after_cross, a_operations_with_only_b,
        "the refused workflow records nothing"
    );

    assert_eq!(own_status, StatusCode::CREATED, "{own_created}");
    assert_eq!(own["status"], "succeeded", "{own}");
    assert_eq!(own["result"], serde_json::json!({"org": "a"}));
    assert_eq!(
        own_placed.expect("org A's script is placed").executor_id,
        a_executor_id,
        "org A's script runs on org A's executor"
    );
    assert_eq!(b_status, StatusCode::CREATED, "{b_created}");
    assert_eq!(b_settled["status"], "succeeded", "{b_settled}");
    assert_eq!(
        b_placed.expect("org B's script is placed").executor_id,
        b_executor_id,
        "org B's script runs on org B's executor"
    );
    assert!(
        a_sessions_on_b.is_empty(),
        "no session of org A's task is placed on org B's executor: {a_sessions_on_b:?}"
    );
    assert_eq!(
        a_commands_on_b, 0,
        "no command on behalf of org A is addressed to org B's executor"
    );
    assert!(
        b_commands_on_b >= 1,
        "org B's executor received org B's command (the count above is not vacuous)"
    );
}

/// Durable-Execution-State-and-HA M5 under the restricted hosted executor
/// gateway login: a gateway still waiting on an `ExecuteOperation` keeps its
/// claim on the command alive (`CommandStore::renew_claim`, every third of
/// the claim TTL), so a program that outlives the TTL is neither reclaimed
/// nor redelivered. The gateway claims for 3 s instead of the production
/// 60 s (`spawn_command_dispatch_worker_with_claim_ttl`) so one 7 s program
/// outlives the original claim twice; the claim's deadline is observed
/// moving forward on the PostgreSQL row while the program runs, and the
/// command is delivered once, runs once and succeeds.
#[cfg(unix)]
#[test]
fn hosted_operation_gateway_keeps_a_long_runs_claim_alive() {
    run_hosted_operation_scenario(hosted_operation_gateway_keeps_a_long_runs_claim_alive_scenario);
}

/// A `commands` row as the keep-alive test reads it: command id, state,
/// claim deadline, attempt count and completion time.
type CommandRow = (String, String, Option<String>, i64, Option<String>);

#[cfg(unix)]
async fn hosted_operation_gateway_keeps_a_long_runs_claim_alive_scenario() {
    const CLAIM_TTL_SECS: i64 = 3;
    let work = tempfile::tempdir().expect("work directory");
    let workspace = work.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("the task workspace on the executor");

    let cell = ByoCell::new("gwh-hosted-claim-keepalive", false).await;
    let _log = cell.log_on_panic();
    let pki = ExecutorPki::new();
    let gateway = OperationGateway::start_with_claim_ttl(&cell, &pki, CLAIM_TTL_SECS).await;
    let task_id = cell.create_operations_task(&cell.a, &workspace).await;
    let token = cell.sdk_token(&cell.a, &task_id);
    let executor = PooledExecutor::connect(
        &cell,
        &pki,
        &gateway,
        &cell.a,
        "long",
        &work.path().join("executor"),
        None,
    )
    .await;

    let runs = workspace.join("runs.log");
    let (created_status, created) = cell
        .post(
            &format!("/api/v1/tasks/{task_id}/operations"),
            ByoAuth::Sdk(&token),
            script_operation(
                "long/claim",
                &format!(
                    "echo run >> {}\nsleep 7\nprintf '{{\"slept\":true}}' > \"$AH_OPERATION_OUTPUT\"\n",
                    runs.display()
                ),
                serde_json::json!({}),
            ),
        )
        .await;
    let operation_id = created["operation"]["id"].as_str().unwrap_or_default().to_string();

    // Watch the program's command while it runs: its claim deadline, as the
    // gateway keeps extending it.
    wait_file(&runs).await;
    let mut deadlines: Vec<String> = Vec::new();
    let watch_deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    let command_row = loop {
        let row: Option<CommandRow> = sqlx::query_as(
            "SELECT command_id, state, claim_deadline, CAST(attempt_count AS BIGINT), \
             completed_at FROM commands WHERE executor_id = $1 AND verb = 'execute_operation'",
        )
        .bind(&executor.id)
        .fetch_optional(&cell.admin)
        .await
        .expect("read the program's command");
        if let Some((_, state, Some(deadline), _, _)) = row.as_ref() {
            if matches!(state.as_str(), "claimed" | "sent") && deadlines.last() != Some(deadline) {
                deadlines.push(deadline.clone());
            }
        }
        let finished = row.as_ref().is_some_and(|(_, state, _, _, _)| {
            !matches!(state.as_str(), "queued" | "claimed" | "sent")
        });
        if finished || tokio::time::Instant::now() >= watch_deadline {
            break row;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    let settled = stored_until_settled(&cell.admin, &operation_id, Duration::from_secs(60)).await;
    let runs_recorded = std::fs::read_to_string(&runs).unwrap_or_default();
    cell.record(format!(
        "claim deadlines observed: {deadlines:?}; command: {command_row:?}"
    ));

    executor.shutdown().await;
    gateway.stop();
    cell.finish().await;

    assert_eq!(created_status, StatusCode::CREATED, "{created}");
    assert_eq!(settled["status"], "succeeded", "{settled}");
    assert_eq!(settled["result"], serde_json::json!({"slept": true}));
    assert_eq!(
        runs_recorded.lines().count(),
        1,
        "the program ran exactly once: {runs_recorded:?}"
    );
    let (_, state, _, attempts, completed_at) =
        command_row.expect("the program's command was recorded");
    assert_eq!(state, "succeeded", "the command succeeded");
    assert_eq!(
        attempts, 1,
        "the command was claimed and delivered once, never reclaimed and redelivered"
    );
    assert!(
        deadlines.len() >= 2,
        "the gateway extended the claim while the program ran: {deadlines:?}"
    );
    let first = deadlines.first().cloned().unwrap_or_default();
    assert!(
        deadlines.last().is_some_and(|last| *last > first),
        "the claim deadline moved forward: {deadlines:?}"
    );
    assert!(
        completed_at.as_deref().is_some_and(|completed| completed > first.as_str()),
        "the program outlived its original claim ({first}), so only the keep-alive kept it: \
         completed {completed_at:?}"
    );
}

// ============================================================================
// Fleet-Session-Archive FSA7: the continuation of a team's session is the
// team's.
// ============================================================================

/// A member of a team who is not an organization operator reaches a
/// team-owned session only through its team. They may continue it
/// (`POST /api/v1/sessions/{id}/continuations`), and the continuation takes
/// the source's team, so the same member then uploads its recording and reads
/// it back through the same team. Before the continuation took its source's
/// team it was an organization-level session, which the session team-scope
/// gate answers `404` to such a member, so its recording could not be
/// uploaded. A member of another team reaches neither.
#[tokio::test(flavor = "multi_thread")]
async fn hosted_team_member_continues_its_teams_session_and_records_the_continuation() {
    let mut log = TestLog::new("fsa7-team-continuation");
    let admin_url = postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL the test recipes provide; \
         refusing a vacuous pass",
    );
    let dbname = format!("hostedboot_{}", uniq());
    let url = create_test_database(&admin_url, &dbname).await;
    let admin = admin_pool(&url).await;
    let names = shared_public_names();
    let mut fixture = HostedFixture::with_database(&test_log_dir(), &admin_url, &dbname, &names);
    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_key: test_support::org_context_key_for_tests(),
        hosted_migrator: test_support::hosted_migrator_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("full-current one-shot must create product schema + prepare platform");
    let serving_url = test_support::prepare_request_login(&admin, &url, &names).await;
    let maintenance_url = test_support::prepare_maintenance_login(&admin, &url, &names).await;
    let worker_url = prepare_product_worker_login(&admin, &url, &names).await;
    let (_executor_ca_dir, executor_ca_cert, executor_ca_key) = test_executor_ca();

    const TEAM: &str = "71717171-7171-4717-8717-717171717171";
    const OTHER_TEAM: &str = "72727272-7272-4727-8727-727272727272";
    let seed = schema_pool(&url, &names).await;
    let owner = create_user(&seed, &format!("fsa7-owner-{}@example.test", uniq())).await;
    let org = create_org(&seed, &format!("fsa7-org-{}", uniq()), &owner).await;
    let member = create_user(&seed, &format!("fsa7-member-{}@example.test", uniq())).await;
    add_org_member(&seed, &org, &member, "member").await;
    create_team(&seed, &org, &member, TEAM, "FSA7", "fsa7", "active").await;
    let outsider = create_user(&seed, &format!("fsa7-outsider-{}@example.test", uniq())).await;
    add_org_member(&seed, &org, &outsider, "member").await;
    create_team(
        &seed,
        &org,
        &outsider,
        OTHER_TEAM,
        "FSA7 other",
        "fsa7-other",
        "active",
    )
    .await;
    let cookie = |user: &str, team: &str| {
        let raw = format!("fsa7-cookie-{}", uniq());
        let csrf = format!("fsa7-csrf-{}", uniq());
        (raw, csrf, user.to_string(), team.to_string())
    };
    let member_session = cookie(&member, TEAM);
    let outsider_session = cookie(&outsider, OTHER_TEAM);
    for (raw, csrf, user, team) in [&member_session, &outsider_session] {
        sqlx::query(
            "INSERT INTO auth_sessions \
             (id_hash, user_id, auth_level, csrf_token, acting_org_id, acting_team_id, expires_at) \
             VALUES ($1, $2, 'authenticated', $3, $4::uuid, $5, NOW() + INTERVAL '15 minutes')",
        )
        .bind(ah_auth::hash_session_id(raw))
        .bind(user)
        .bind(csrf)
        .bind(&org)
        .bind(team)
        .execute(&seed)
        .await
        .expect("seed hosted cookie session");
    }
    seed.close().await;
    let source = format!("fsa7-source-{}", uniq());
    seed_team_session_with_id(&admin, &org, TEAM, &source, "fsa7").await;

    let recordings = tempfile::tempdir().expect("recordings directory");
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: serving_url.clone(),
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        jwt_issuers: Some(vec!["https://platform.agentharbor.test".to_string()]),
        jwt_audiences: Some(vec!["agent-harbor-rest".to_string()]),
        recordings_dir: Some(recordings.path().to_path_buf()),
        platform: PlatformConfig {
            enabled: true,
            local_identity_fixtures_enabled: false,
            billing_service_url: None,
            serving_database_url: Some(serving_url.clone()),
            worker_database_url: Some(worker_url),
            maintenance_database_url: Some(maintenance_url),
            org_context_signer: Some(test_support::org_context_signer_for_tests()),
            sso_secrets_kek: Some(test_sso_kek()),
            canonical_origin: None,
            front_door_origin_hosts: Vec::new(),
            marketing_root: None,
            executor_svid_ca_cert_path: Some(executor_ca_cert),
            executor_svid_ca_key_path: Some(executor_ca_key),
            executor_trust_domain: Some("executors.agentharbor.test".to_string()),
            executor_gateway_url: Some("https://gateway.agentharbor.test".to_string()),
            byo_executor_enabled: true,
            managed_executor_enabled: false,
            self_enroll_mints_per_minute: None,
            sdk_token_key: ah_rest_server::sdk_auth::SdkTokenKey::from_bytes(&[0x5du8; 32]),
            executor_credential_key: ah_local_db::ExecutorCredentialKey::from_bytes(&[0x6eu8; 32]),
            max_session_lifetime_secs: None,
            executor_svid_lifetime_secs: None,
        },
        hosted_pg_names: Some(names.clone()),
        ..Default::default()
    };
    let server = Server::new(config).await.expect("the hosted server boots");
    let bound = server.bind().await.expect("bind the hosted server");
    let base = format!("http://{}", bound.local_addr());
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    let handle = tokio::spawn(async move {
        bound
            .serve_with_shutdown(async move {
                let _ = shutdown_rx.await;
            })
            .await
    });
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let request = |method: reqwest::Method,
                   path: &str,
                   (raw, csrf, _, team): &(String, String, String, String)| {
        client
            .request(method, format!("{base}{path}"))
            .header("host", "agent-harbor.com")
            .header(
                reqwest::header::COOKIE,
                format!("{}={raw}", ah_auth::SESSION_COOKIE_NAME),
            )
            .header("X-AH-Team", team.as_str())
            .header("X-CSRF-Token", csrf.as_str())
    };

    // The member continues the team's session.
    let response = request(
        reqwest::Method::POST,
        &format!("/api/v1/sessions/{source}/continuations"),
        &member_session,
    )
    .json(&serde_json::json!({"agent": "claude-code", "cwd": "/w"}))
    .send()
    .await
    .expect("register the continuation");
    let status = response.status();
    let body: serde_json::Value = response.json().await.unwrap_or_default();
    log.record(format!("register: {status} {body}"));
    assert_eq!(status, StatusCode::OK, "{body}; log={}", log.path.display());
    let continuation = body["session_id"].as_str().expect("continuation id").to_string();
    let team: Option<String> = sqlx::query_scalar("SELECT team_id FROM sessions WHERE id = $1")
        .bind(&continuation)
        .fetch_one(&admin)
        .await
        .expect("the continuation's row");
    assert_eq!(
        team.as_deref(),
        Some(TEAM),
        "the continuation is the team's"
    );

    // The member uploads its recording and reads it back.
    let mut frames = Vec::new();
    for seq in 1..=3u32 {
        let payload = serde_json::json!({"type": "log", "level": "info",
            "message": format!("frame {seq}"), "timestamp": seq});
        let record =
            ah_recorder::format::Record::AgentEvent(ah_recorder::format::RecAgentEvent::new(
                u64::from(seq),
                seq,
                0,
                serde_json::to_vec(&payload).unwrap(),
            ));
        let mut bytes = Vec::new();
        record.write_to(&mut bytes).expect("encode");
        frames.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        frames.extend_from_slice(&bytes);
    }
    let response = request(
        reqwest::Method::POST,
        &format!("/api/v1/sessions/{continuation}/recording/append"),
        &member_session,
    )
    .header("Content-Type", "application/vnd.ah.ahr-frames")
    .header("X-AH-Last-Event-Seq", "3")
    .header("X-AH-Frame-Count", "3")
    .body(frames)
    .send()
    .await
    .expect("append");
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    log.record(format!("append: {status} {text}"));
    assert_eq!(status, StatusCode::OK, "{text}; log={}", log.path.display());
    let response = request(
        reqwest::Method::POST,
        &format!("/api/v1/sessions/{continuation}/recording/finalize"),
        &member_session,
    )
    .json(&serde_json::json!({"final_event_seq": 3}))
    .send()
    .await
    .expect("finalize");
    assert_eq!(response.status(), StatusCode::OK, "finalize");
    let response = request(
        reqwest::Method::GET,
        &format!("/api/v1/sessions/{continuation}/recording?format=ahr"),
        &member_session,
    )
    .send()
    .await
    .expect("download");
    assert_eq!(response.status(), StatusCode::OK, "download");
    let downloaded = recordings.path().join("downloaded.ahr");
    std::fs::write(&downloaded, response.bytes().await.unwrap()).unwrap();
    let records = ah_recorder::AhrReader::new(&downloaded)
        .expect("a readable AHR")
        .read_all_records()
        .expect("records");
    assert_eq!(records.len(), 3, "every uploaded frame reads back");
    let detail: serde_json::Value = request(
        reqwest::Method::GET,
        &format!("/api/v1/sessions/{continuation}"),
        &member_session,
    )
    .send()
    .await
    .expect("detail")
    .json()
    .await
    .expect("detail JSON");
    assert_eq!(detail["continuesFrom"], source.as_str(), "{detail}");

    // A member of another team reaches neither session.
    for path in [
        format!("/api/v1/sessions/{continuation}"),
        format!("/api/v1/sessions/{source}"),
        format!("/api/v1/sessions/{continuation}/recording?format=ahr"),
    ] {
        let response = request(reqwest::Method::GET, &path, &outsider_session)
            .send()
            .await
            .expect("outsider request");
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
    }
    let response = request(
        reqwest::Method::POST,
        &format!("/api/v1/sessions/{source}/continuations"),
        &outsider_session,
    )
    .json(&serde_json::json!({"agent": "claude-code"}))
    .send()
    .await
    .expect("outsider continuation");
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    shutdown_tx.send(()).expect("signal shutdown");
    handle.await.expect("server task").expect("structured shutdown");
    teardown(&admin, &names).await;
    admin.close().await;
    fixture.release().await;
}

/// The stored record of workflow run `run_id`, read from its row (never
/// through the API: a run read would advance it).
async fn stored_run(admin: &AnyPool, run_id: &str) -> (String, serde_json::Value) {
    let (status, document): (String, String) =
        sqlx::query_as("SELECT status, document FROM workflow_runs WHERE run_id = $1")
            .bind(run_id)
            .fetch_one(admin)
            .await
            .unwrap_or_else(|error| panic!("read stored run {run_id}: {error}"));
    let document: serde_json::Value =
        serde_json::from_str(&document).expect("the stored run document is JSON");
    (status, document["record"].clone())
}

/// Graph-Workflows GW4 on the REAL hosted plane: workflow runs advance with
/// nobody reading them. The served production `ah_rest_server::Server` over
/// the converged forced-RLS catalog runs the progress driver's run pass as
/// the product background login (`ah_session_delivery_worker`), which only
/// LISTS runs that are running or blocked — through its one SELECT-only
/// policy and column grant on `workflow_runs` — and advances each with
/// request authority signed for the run's own organization.
///
/// Organization A starts a run whose body is a sequence of a deadline wait
/// and an event wait; organization B a run of one event wait. The events are
/// delivered, and no run is read again: the driver folds each wait as it
/// settles, admits the next node (an operation created on the request login
/// under the forced tenant floor), and settles both runs `succeeded`, as the
/// rows show. Organization A's token reads no run of organization B: not in
/// its own task's path (`run_not_found`), and not in B's task's path.
#[tokio::test(flavor = "multi_thread")]
async fn hosted_workflow_run_progress_driver_acts_under_rls() {
    let mut log = TestLog::new("gw4-run-progress-driver-hosted");
    let admin_url = postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("hostedgw4_{}", uniq());
    let url = create_test_database(&admin_url, &dbname).await;
    let admin = admin_pool(&url).await;
    let names = shared_public_names();
    let mut fixture = HostedFixture::with_database(&test_log_dir(), &admin_url, &dbname, &names);
    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_key: test_support::org_context_key_for_tests(),
        hosted_migrator: test_support::hosted_migrator_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("prepare the product catalog and platform roles");
    let request_url = test_support::prepare_request_login(&admin, &url, &names).await;
    let maintenance_url = test_support::prepare_maintenance_login(&admin, &url, &names).await;
    let worker_url = prepare_product_worker_login(&admin, &url, &names).await;

    let seed = schema_pool(&url, &names).await;
    let suffix = uniq();
    let email_a = format!("gw4-alice-{suffix}@hb.test");
    let email_b = format!("gw4-bob-{suffix}@hb.test");
    let alice = create_user(&seed, &email_a).await;
    let bob = create_user(&seed, &email_b).await;
    let org_a = create_org(&seed, &format!("hb-gw4-a-{suffix}"), &alice).await;
    let org_b = create_org(&seed, &format!("hb-gw4-b-{suffix}"), &bob).await;
    let task_a = seed_attributed_task(&seed, &org_a, &alice, "gw4-a").await;
    let task_b = seed_attributed_task(&seed, &org_b, &bob, "gw4-b").await;

    let (_executor_ca_dir, executor_ca_cert, executor_ca_key) = test_executor_ca();
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: request_url.clone(),
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        jwt_issuers: Some(vec!["https://platform.agentharbor.test".to_string()]),
        jwt_audiences: Some(vec!["agent-harbor-rest".to_string()]),
        platform: PlatformConfig {
            enabled: true,
            local_identity_fixtures_enabled: false,
            billing_service_url: None,
            serving_database_url: Some(request_url.clone()),
            worker_database_url: Some(worker_url),
            maintenance_database_url: Some(maintenance_url),
            org_context_signer: Some(test_support::org_context_signer_for_tests()),
            sdk_token_key: ah_rest_server::sdk_auth::SdkTokenKey::from_bytes(&[0x5du8; 32]),
            executor_credential_key: ah_local_db::ExecutorCredentialKey::from_bytes(&[0x6eu8; 32]),
            sso_secrets_kek: Some(test_sso_kek()),
            canonical_origin: None,
            front_door_origin_hosts: Vec::new(),
            marketing_root: None,
            executor_svid_ca_cert_path: Some(executor_ca_cert),
            executor_svid_ca_key_path: Some(executor_ca_key),
            executor_trust_domain: Some("executors.agentharbor.test".to_string()),
            executor_gateway_url: Some("https://gateway.agentharbor.test".to_string()),
            byo_executor_enabled: true,
            managed_executor_enabled: false,
            self_enroll_mints_per_minute: None,
            max_session_lifetime_secs: None,
            executor_svid_lifetime_secs: None,
        },
        hosted_pg_names: Some(names.clone()),
        operation_progress_interval: Duration::from_millis(300),
        ..Default::default()
    };
    let server = Server::new(config)
        .await
        .expect("production hosted server must accept the restricted principals");
    let bound = server.bind().await.expect("bind the production hosted server");
    let base = format!("http://{}", bound.local_addr());
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    let server_handle = tokio::spawn(async move {
        bound
            .serve_with_shutdown(async move {
                let _ = shutdown_rx.await;
            })
            .await
    });
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("build HTTP client");
    let mint = |bearer: String, org: String, task: String| {
        let client = client.clone();
        let base = base.clone();
        async move {
            let minted: serde_json::Value = client
                .post(format!("{base}/api/v1/tasks/{task}/sdk-token"))
                .header("host", "agent-harbor.com")
                .header(reqwest::header::AUTHORIZATION, &bearer)
                .header("X-AH-Tenant", &org)
                .send()
                .await
                .expect("mint the task's SDK token")
                .json()
                .await
                .expect("decode the minted SDK token");
            minted["token"]
                .as_str()
                .unwrap_or_else(|| panic!("no SDK token minted: {minted}"))
                .to_string()
        }
    };
    let sdk_a = mint(
        bearer_for_org(&alice, &email_a, &org_a),
        org_a.clone(),
        task_a.clone(),
    )
    .await;
    let sdk_b = mint(
        bearer_for_org(&bob, &email_b, &org_b),
        org_b.clone(),
        task_b.clone(),
    )
    .await;
    let sdk =
        |token: &str, method: reqwest::Method, path: String, body: Option<serde_json::Value>| {
            let client = client.clone();
            let base = base.clone();
            let token = token.to_string();
            async move {
                let mut request = client
                    .request(method, format!("{base}/api/v1{path}"))
                    .header("host", "agent-harbor.com")
                    .header(
                        reqwest::header::AUTHORIZATION,
                        format!("AhSdkToken {token}"),
                    );
                if let Some(body) = body {
                    request = request.json(&body);
                }
                let response = request.send().await.expect("send the SDK request");
                let status = response.status().as_u16();
                let text = response.text().await.expect("read the SDK response");
                (
                    status,
                    serde_json::from_str::<serde_json::Value>(&text)
                        .unwrap_or(serde_json::Value::String(text)),
                )
            }
        };

    let at = (chrono::Utc::now() + chrono::Duration::seconds(1)).to_rfc3339();
    let definition_a = serde_json::json!({
        "id": "hosted-a", "schemaVersion": 1,
        "body": {"kind": "sequence", "id": "root", "steps": [
            {"kind": "wait", "id": "pause",
             "until": {"on": "deadline", "at": {"op": "literal", "value": at}}},
            {"kind": "wait", "id": "signal", "until": {"on": "event", "event": "go-a"}}
        ]}
    });
    let definition_b = serde_json::json!({
        "id": "hosted-b", "schemaVersion": 1,
        "body": {"kind": "wait", "id": "signal", "until": {"on": "event", "event": "go-b"}}
    });
    let (status_a, started_a) = sdk(
        &sdk_a,
        reqwest::Method::POST,
        format!("/tasks/{task_a}/workflow-runs"),
        Some(
            serde_json::json!({"contractVersion": 1, "key": "hosted", "definition": definition_a}),
        ),
    )
    .await;
    assert_eq!(status_a, 201, "start org A's run: {started_a}");
    let (status_b, started_b) = sdk(
        &sdk_b,
        reqwest::Method::POST,
        format!("/tasks/{task_b}/workflow-runs"),
        Some(
            serde_json::json!({"contractVersion": 1, "key": "hosted", "definition": definition_b}),
        ),
    )
    .await;
    assert_eq!(status_b, 201, "start org B's run: {started_b}");
    let run_a = started_a["run"]["id"].as_str().expect("run id").to_string();
    let run_b = started_b["run"]["id"].as_str().expect("run id").to_string();
    for (token, task, event) in [(&sdk_a, &task_a, "go-a"), (&sdk_b, &task_b, "go-b")] {
        let (status, delivered) = sdk(
            token,
            reqwest::Method::POST,
            format!("/tasks/{task}/wait-events"),
            Some(serde_json::json!({
                "contractVersion": 1, "event": event, "eventId": format!("{event}-1"),
                "payload": {"go": true}
            })),
        )
        .await;
        assert_eq!(status, 201, "deliver {event}: {delivered}");
    }

    // With nobody reading a run, the driver settles both.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    let (mut final_a, mut final_b);
    loop {
        final_a = stored_run(&admin, &run_a).await;
        final_b = stored_run(&admin, &run_b).await;
        let terminal =
            |status: &str| matches!(status, "succeeded" | "failed" | "cancelled" | "blocked");
        if (terminal(&final_a.0) && terminal(&final_b.0)) || tokio::time::Instant::now() > deadline
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let instances: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT CAST(org_id AS TEXT), run_id, status FROM workflow_node_instances \
         ORDER BY run_id, created_at, instance_id",
    )
    .fetch_all(&admin)
    .await
    .expect("read the node instances");
    let operations: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT CAST(org_id AS TEXT), run_id, status FROM task_operations ORDER BY run_id, operation_key",
    )
    .fetch_all(&admin)
    .await
    .expect("read the run operations");

    // Organization A's token reaches no run of organization B.
    let (in_own_task, in_own_task_body) = sdk(
        &sdk_a,
        reqwest::Method::GET,
        format!("/tasks/{task_a}/workflow-runs/{run_b}"),
        None,
    )
    .await;
    let (in_b_task, _) = sdk(
        &sdk_a,
        reqwest::Method::GET,
        format!("/tasks/{task_b}/workflow-runs/{run_b}"),
        None,
    )
    .await;
    let (listed_status, listed) = sdk(
        &sdk_a,
        reqwest::Method::GET,
        format!("/tasks/{task_a}/workflow-runs"),
        None,
    )
    .await;
    log.record(format!(
        "run_a={final_a:?}\nrun_b={final_b:?}\ninstances={instances:?}\noperations={operations:?}\n\
         cross: own-task={in_own_task} {in_own_task_body} b-task={in_b_task} \
         listed={listed_status} {listed}"
    ));

    shutdown_tx.send(()).expect("signal the production server shutdown");
    server_handle
        .await
        .expect("hosted server task joins")
        .expect("production structured shutdown succeeds");
    drop(seed);
    teardown(&admin, &names).await;
    admin.close().await;
    fixture.release().await;

    assert_eq!(
        final_a.0, "succeeded",
        "org A's run settled unread: {}",
        final_a.1
    );
    assert_eq!(
        final_b.0, "succeeded",
        "org B's run settled unread: {}",
        final_b.1
    );
    let rows_of = |run: &str| -> Vec<(String, String)> {
        instances
            .iter()
            .filter(|(_, run_id, _)| run_id == run)
            .map(|(org, _, status)| (org.clone(), status.clone()))
            .collect()
    };
    assert_eq!(
        rows_of(&run_a),
        vec![(org_a.clone(), "succeeded".to_string()); 3],
        "root, pause and signal of org A's run, all in org A"
    );
    assert_eq!(
        rows_of(&run_b),
        vec![(org_b.clone(), "succeeded".to_string())]
    );
    let mut expected_operations = vec![
        (org_a.clone(), run_a.clone(), "succeeded".to_string()),
        (org_a.clone(), run_a.clone(), "succeeded".to_string()),
        (org_b.clone(), run_b.clone(), "succeeded".to_string()),
    ];
    expected_operations.sort_by(|left, right| left.1.cmp(&right.1));
    assert_eq!(
        operations, expected_operations,
        "each wait node is one operation of its own organization"
    );
    assert_eq!(in_own_task, 404, "{in_own_task_body}");
    assert_eq!(
        in_own_task_body["error"],
        serde_json::json!("run_not_found")
    );
    assert_ne!(
        in_b_task, 200,
        "a token of org A's task never reaches org B's task"
    );
    assert_eq!(listed_status, 200);
    let listed_ids: Vec<&str> = listed["runs"]
        .as_array()
        .expect("runs")
        .iter()
        .filter_map(|run| run["id"].as_str())
        .collect();
    assert_eq!(listed_ids, vec![run_a.as_str()]);
}

/// Insert one channel row of `org` through the migration identity, for a
/// `chat_org_installs.channel_id` to reference.
async fn seed_install_channel(seed: &AnyPool, org: &str, label: &str) -> String {
    let channel_id = format!("chan-{label}-{}", uniq());
    sqlx::query(
        "INSERT INTO channels (id, tenant_id, org_id, channel_type, status, config_json, \
           created_at, updated_at) \
         VALUES ($1, $2, $2, 'github', 'active', '{}', 'now', 'now')",
    )
    .bind(&channel_id)
    .bind(org)
    .execute(seed)
    .await
    .expect("seed the install's channel");
    channel_id
}

/// Public-Telemetry-Badges M3 (operator decision 2026-11-15) and
/// issues/2026-09-30-chat-org-installs-have-no-hosted-postgresql-store.org:
/// `chat_org_installs` on the real-hosted plane, through the restricted
/// request login and the served hosted server.
///
/// * The request-scoped store (`ChatOrgInstallStore::for_database`, what the
///   real-hosted boot wires) creates each organization's GitHub install in that
///   organization's signed transaction, and reads, updates and revokes only
///   its own: org B's transaction gets `None` for org A's install, updates
///   nothing (`NotFound`) and revokes nothing.
/// * Forced row security, not the store's filter, is the boundary: raw
///   statements in org B's signed transaction see and update none of org A's
///   rows and cannot insert one; an unsigned statement sees none; the request
///   login has no DELETE at all.
/// * The store refuses every lookup that names no organization (the webhook
///   routing secret, an id alone) on that plane.
/// * `GET /api/v1/chat-installs/{id}/placement-info` answers org A's member
///   for org A's install (200; the install has no adapter manifest) and
///   answers org B's member for it exactly as for a missing install (404).
/// * The id-keyed webhook resolvers (operator decisions of 2026-11-17 and
///   2026-11-18; Hosted-Tenant-Isolation.md rule 4) resolve a forge delivery's
///   install before any organization is known, through the request login:
///   GitHub by the forge installation id (A's and B's to their own install,
///   an unknown id to none, an id two organizations' installs both link to
///   both, each read in its own organization's signed transaction: operator
///   decision 2026-11-18, "apply in each, rows decide"), GitLab by the hook URL's install id and
///   routing secret together (a wrong secret, another install's id or an
///   empty secret to none).
/// * On the served hosted server the GitHub App route and the GitLab
///   per-install route are tenant-exempt and authenticate by themselves: a
///   GitHub delivery with a forged or missing App signature is a 401 before
///   any lookup; a validly signed one naming an unknown installation resolves
///   no install (404). The installation A and B both link is processed once
///   per install and the rows decide: the merge of request 7 confirms Alice's
///   row (her session saw the merged head) and leaves Bob's request 7 (another
///   head) untouched; the merge of request 8, which both saw, confirms both;
///   a redelivery under a new id and the same delivery id again answer 200 and
///   change nothing. Once B revokes its link the installation resolves to A
///   alone. A GitLab delivery to B's `{install_id}/{secret}` URL confirms B's
///   merge request; a wrong secret is a 404; the former one-segment GitLab URL
///   is not exempt (401). No delivery changes an install.
#[tokio::test(flavor = "multi_thread")]
async fn hosted_chat_org_installs_are_org_scoped_and_serve_placement_info() {
    use ah_bot_manager::adapters::github::signature::{
        GITHUB_DELIVERY_HEADER, GITHUB_EVENT_HEADER, GITHUB_SIGNATURE_HEADER, compute_signature,
    };
    use ah_bot_manager::adapters::gitlab::signature::{
        GITLAB_DELIVERY_HEADER, GITLAB_LEGACY_TOKEN_HEADER,
    };
    use ah_bot_manager::{
        ChatOrgInstall, ChatOrgInstallError, ChatOrgInstallStore, CreateOrgInstallParams,
    };
    use ah_domain_types::telemetry_badge::{
        BadgeOrgExclusions, BadgePullRequestAction, BadgePullRequestObservation,
        BadgePullRequestStatus,
    };
    use ah_local_db::{BadgeLedgerStore, BadgeObserver};
    use ah_rest_server::badge_forge_webhook::{ForgeMergeEvent, github_merge, gitlab_merge};

    let mut log = TestLog::new("chat-org-installs-hosted");
    let admin_url = postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("hostedinstalls_{}", uniq());
    let url = create_test_database(&admin_url, &dbname).await;
    let admin = admin_pool(&url).await;
    let names = shared_public_names();
    let mut fixture = HostedFixture::with_database(&test_log_dir(), &admin_url, &dbname, &names);

    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_key: test_support::org_context_key_for_tests(),
        hosted_migrator: test_support::hosted_migrator_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("prepare the product catalog and platform roles");
    let request_url = test_support::prepare_request_login(&admin, &url, &names).await;
    let maintenance_url = test_support::prepare_maintenance_login(&admin, &url, &names).await;
    let worker_url = prepare_product_worker_login(&admin, &url, &names).await;
    let raw_request = admin_pool(&request_url).await;
    let request_db = Arc::new(
        Database::connect_existing_postgres(&request_url, &PoolConfig::default())
            .await
            .expect("connect as the prepared request login")
            .with_tenant_transaction_context(Arc::new(SignedOrgContext {
                signer: test_support::org_context_signer_for_names(&names),
            })),
    );

    let seed = schema_pool(&url, &names).await;
    let suffix = uniq();
    let email_a = format!("installs-alice-{suffix}@hb.test");
    let email_b = format!("installs-bob-{suffix}@hb.test");
    let alice = create_user(&seed, &email_a).await;
    let bob = create_user(&seed, &email_b).await;
    let org_a = create_org(&seed, &format!("hb-installs-a-{suffix}"), &alice).await;
    let org_b = create_org(&seed, &format!("hb-installs-b-{suffix}"), &bob).await;
    let channel_a = seed_install_channel(&seed, &org_a, "a").await;
    let channel_b = seed_install_channel(&seed, &org_b, "b").await;

    // ── the request-scoped store ──
    // GitHub installs as the install callback writes them (the forge
    // installation id, no per-install secret); B's GitLab install with its
    // hook URL's routing secret and the hook's token.
    let store = ChatOrgInstallStore::for_database(Arc::clone(&request_db));
    let gitlab_route_b = format!("gl-route-b-{suffix}");
    let gitlab_token_b = format!("gl-token-b-{suffix}");
    let install =
        |org: &str, channel: &str, network: &str, account: &str, metadata: serde_json::Value| {
            CreateOrgInstallParams {
                channel_id: channel.to_string(),
                channel_type: network.to_string(),
                platform_org_id: account.to_string(),
                platform_base_url: None,
                access_token_enc: b"installation-token-minted-on-demand".to_vec(),
                org_id: org.to_string(),
                installed_by_ah_user_id: account.to_string(),
                install_metadata: Some(metadata),
                enterprise_id: None,
            }
        };
    let created_a = store
        .create(install(
            &org_a,
            &channel_a,
            "github",
            "acme",
            serde_json::json!({ "installation_id": 4242 }),
        ))
        .await
        .expect("org A's install is created in its signed transaction");
    let created_b = store
        .create(install(
            &org_b,
            &channel_b,
            "github",
            "acme",
            serde_json::json!({ "installation_id": 4343 }),
        ))
        .await
        .expect("org B's install (the same forge account) is created in its own");
    let gitlab_b = store
        .create(install(
            &org_b,
            &channel_b,
            "gitlab",
            "hush",
            serde_json::json!({
                "webhook_secret": gitlab_route_b,
                "signing_secret": gitlab_token_b,
                "signature_scheme": "legacy",
            }),
        ))
        .await
        .expect("org B's GitLab install");
    let mut observed = vec![format!(
        "created: A in A={} B in B={} distinct ids={}",
        created_a.org_id == org_a,
        created_b.org_id == org_b,
        created_a.id != created_b.id
    )];

    let own = store.get_in_org(&org_a, created_a.id).await.expect("A reads its own");
    let foreign = store.get_in_org(&org_b, created_a.id).await.expect("B reads A's id");
    observed.push(format!(
        "get: A's own={} B for A's id={:?}",
        own.as_ref().map(|i| i.id == created_a.id).unwrap_or(false),
        foreign.map(|i| i.id)
    ));
    let listed_a = store.list_active_for_tenant("github", &org_a).await.expect("list A");
    observed.push(format!(
        "list A: {:?}",
        listed_a.iter().map(|i| i.id == created_a.id).collect::<Vec<_>>()
    ));
    let cross_update = store
        .update_install_metadata_in_org(&org_b, created_a.id, &serde_json::json!({"x": 1}))
        .await;
    observed.push(format!(
        "B updates A's metadata: not found={}",
        matches!(cross_update, Err(ChatOrgInstallError::NotFound))
    ));
    store.revoke_in_org(&org_b, created_a.id).await.expect("B's revoke is a no-op");
    let still_active = store
        .get_in_org(&org_a, created_a.id)
        .await
        .expect("re-read A")
        .map(|i| i.is_active());
    observed.push(format!("after B's revoke A's is active: {still_active:?}"));
    let scope = |result: Result<String, ChatOrgInstallError>| match result {
        Err(ChatOrgInstallError::Scope(_)) => "refused".to_string(),
        other => format!("{other:?}"),
    };
    observed.push(format!(
        "unscoped: by secret {} by id {} by installation id {}",
        scope(
            store
                .find_by_webhook_secret("gitlab", &gitlab_route_b)
                .await
                .map(|found| format!("{:?}", found.map(|i| i.id)))
        ),
        scope(
            store
                .get_by_id(created_a.id)
                .await
                .map(|found| format!("{:?}", found.map(|i| i.id)))
        ),
        scope(
            store
                .find_by_installation_id("github", 4242)
                .await
                .map(|found| format!("{:?}", found.map(|i| i.id)))
        ),
    ));

    // ── the id-keyed webhook resolvers ──
    let named = |found: Result<Option<ChatOrgInstall>, ChatOrgInstallError>| match found {
        Ok(Some(found)) if found.id == created_a.id && found.org_id == org_a => "A".to_string(),
        Ok(Some(found)) if found.id == created_b.id && found.org_id == org_b => "B".to_string(),
        Ok(Some(found)) if found.id == gitlab_b.id && found.org_id == org_b => {
            "B's GitLab".to_string()
        }
        Ok(Some(found)) => format!("another install {}", found.id),
        Ok(None) => "none".to_string(),
        Err(error) => format!("error: {error}"),
    };
    // The GitHub resolver returns every install linking the installation.
    let all_named = |found: Result<Vec<ChatOrgInstall>, ChatOrgInstallError>| match found {
        Ok(installs) if installs.is_empty() => "none".to_string(),
        Ok(installs) => installs
            .into_iter()
            .map(|install| named(Ok(Some(install))))
            .collect::<Vec<_>>()
            .join(","),
        Err(error) => format!("error: {error}"),
    };
    observed.push(format!(
        "GitHub resolver: 4242={} 4343={} 999={}",
        all_named(store.find_for_github_delivery(4242).await),
        all_named(store.find_for_github_delivery(4343).await),
        all_named(store.find_for_github_delivery(999).await),
    ));
    observed.push(format!(
        "GitLab resolver: B's pair={} wrong secret={} A's id={} empty={}",
        named(store.find_for_gitlab_webhook(gitlab_b.id, &gitlab_route_b).await),
        named(store.find_for_gitlab_webhook(gitlab_b.id, "gl-route-b-wrong").await),
        named(store.find_for_gitlab_webhook(created_a.id, &gitlab_route_b).await),
        named(store.find_for_gitlab_webhook(gitlab_b.id, "").await),
    ));
    let linked_twice = store
        .create(install(
            &org_b,
            &channel_b,
            "github",
            "acme-elsewhere",
            serde_json::json!({ "installation_id": 4242 }),
        ))
        .await
        .expect("org B links A's forge installation too");
    // Operator decision 2026-11-18, "apply in each, rows decide": both
    // organizations' installs, each read in its own signed transaction. The
    // link stays until after the deliveries below.
    let linked_both = match store.find_for_github_delivery(4242).await {
        Ok(installs) => installs
            .into_iter()
            .map(|install| {
                if install.id == linked_twice.id && install.org_id == org_b {
                    "B's link".to_string()
                } else {
                    named(Ok(Some(install)))
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Err(error) => format!("error: {error}"),
    };
    observed.push(format!(
        "GitHub resolver for an installation two organizations link: {linked_both}"
    ));

    // ── forced row security is the boundary ──
    let outcome = |result: Result<sqlx::any::AnyQueryResult, sqlx::Error>| match result {
        Ok(done) => format!("ok:{}", done.rows_affected()),
        Err(error) if error.to_string().contains("row-level security") => "rls".to_string(),
        Err(error) if error.to_string().contains("permission denied") => {
            "permission denied".to_string()
        }
        Err(error) => error.to_string(),
    };
    let mut signed_b = request_db.begin_tenant_tx(&org_b).await.expect("sign org B");
    let visible: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM chat_org_installs WHERE id = $1")
        .bind(created_a.id)
        .fetch_one(&mut *signed_b)
        .await
        .expect("count A's install in B");
    let updated = sqlx::query("UPDATE chat_org_installs SET install_metadata = '{}' WHERE id = $1")
        .bind(created_a.id)
        .execute(&mut *signed_b)
        .await;
    observed.push(format!(
        "B sees A's: {visible}; B updates A's: {}",
        outcome(updated)
    ));
    let forged = sqlx::query(
        "INSERT INTO chat_org_installs (channel_id, channel_type, platform_org_id, \
           access_token_enc, org_id, installed_by_ah_user_id, installed_at) \
         VALUES ($1, 'github', 'forged', '\\x00'::bytea, $2, 'mallory', 'now')",
    )
    .bind(&channel_a)
    .bind(&org_a)
    .execute(&mut *signed_b)
    .await;
    drop(signed_b);
    observed.push(format!("B inserts a row of A: {}", outcome(forged)));
    let mut signed_a = request_db.begin_tenant_tx(&org_a).await.expect("sign org A");
    let deleted = sqlx::query("DELETE FROM chat_org_installs WHERE id = $1")
        .bind(created_a.id)
        .execute(&mut *signed_a)
        .await;
    drop(signed_a);
    observed.push(format!("A deletes its own: {}", outcome(deleted)));
    let unsigned: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM chat_org_installs")
        .fetch_one(&raw_request)
        .await
        .expect("unsigned count");
    let stored: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM chat_org_installs")
        .fetch_one(&seed)
        .await
        .expect("count through the migration identity");
    observed.push(format!("unsigned sees {unsigned}; stored {stored}"));

    // ── the badge ledger the deliveries confirm ──
    // Under org A, Alice's GitHub request 7 and 8; under org B, Bob's GitHub
    // request 7 at a head his sessions never saw, his request 8, and his
    // GitLab merge request 9; recorded on the badge service pool as the
    // recording ingest writes them. The fingerprints are those the deliveries
    // below reduce to.
    let head = "1".repeat(40);
    let other_head = "2".repeat(40);
    let github_merge_of = |installation: u64, number: u64| {
        serde_json::json!({
            "action": "closed",
            "number": number,
            "pull_request": {
                "number": number,
                "merged": true,
                "merged_at": "2026-11-18T00:00:00Z",
                "head": { "sha": head },
            },
            "repository": {
                "clone_url": "https://github.com/acme/widgets.git",
                "html_url": "https://github.com/acme/widgets",
            },
            "installation": { "id": installation },
        })
        .to_string()
    };
    let github_delivery = |installation: u64| github_merge_of(installation, 7);
    let gitlab_delivery = serde_json::json!({
        "object_kind": "merge_request",
        "project": {
            "git_http_url": "https://gitlab.com/hush/tool.git",
            "web_url": "https://gitlab.com/hush/tool",
        },
        "object_attributes": { "iid": 9, "action": "merge", "last_commit": { "id": head } },
    })
    .to_string();
    let fingerprint = |event: ForgeMergeEvent| match event {
        ForgeMergeEvent::Merge(merge) => merge.repo_fingerprint,
        other => panic!("the test delivery must be a merge: {other:?}"),
    };
    let github_fingerprint = fingerprint(github_merge(
        "pull_request",
        &serde_json::from_str(&github_delivery(4242)).expect("GitHub delivery JSON"),
        "github.com",
        u64::MAX,
    ));
    let gitlab_fingerprint = fingerprint(gitlab_merge(
        &serde_json::from_str(&gitlab_delivery).expect("GitLab delivery JSON"),
        "gitlab.com",
        u64::MAX,
    ));
    let badge_role =
        ah_local_db::hosted_badge_service_role(&names.request).expect("derive the badge role");
    let badge_pool = ah_local_db::connect_badge_service_pool(&request_url, &badge_role, 1)
        .await
        .expect("badge service pool");
    let no_exclusions = BadgeOrgExclusions::default();
    for (user, org, fingerprint, forge, number, seen_head) in [
        (&alice, &org_a, &github_fingerprint, "github", 7, &head),
        (&alice, &org_a, &github_fingerprint, "github", 8, &head),
        (&bob, &org_b, &github_fingerprint, "github", 7, &other_head),
        (&bob, &org_b, &github_fingerprint, "github", 8, &head),
        (&bob, &org_b, &gitlab_fingerprint, "gitlab", 9, &head),
    ] {
        BadgeLedgerStore::new(&badge_pool)
            .record_pull_request(
                &BadgeObserver {
                    user_id: user,
                    org_id: org,
                    exclusions: &no_exclusions,
                },
                &BadgePullRequestObservation {
                    session_id: format!("s-{forge}-{number}-{suffix}"),
                    repo_fingerprint: fingerprint.clone(),
                    forge_kind: forge.into(),
                    pr_number: number,
                    head_sha: Some(seen_head.clone()),
                    action: BadgePullRequestAction::Opened,
                    observed_at: 1_000,
                },
            )
            .await
            .expect("record the request");
    }

    // ── the served hosted server ──
    let app_secret = format!("github-app-webhook-secret-{suffix}");
    let (_executor_ca_dir, executor_ca_cert, executor_ca_key) = test_executor_ca();
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: request_url.clone(),
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        jwt_issuers: Some(vec!["https://platform.agentharbor.test".to_string()]),
        jwt_audiences: Some(vec!["agent-harbor-rest".to_string()]),
        platform: PlatformConfig {
            enabled: true,
            local_identity_fixtures_enabled: false,
            billing_service_url: None,
            serving_database_url: Some(request_url.clone()),
            worker_database_url: Some(worker_url),
            maintenance_database_url: Some(maintenance_url),
            org_context_signer: Some(test_support::org_context_signer_for_tests()),
            sso_secrets_kek: Some(test_sso_kek()),
            canonical_origin: None,
            front_door_origin_hosts: Vec::new(),
            marketing_root: None,
            executor_svid_ca_cert_path: Some(executor_ca_cert),
            executor_svid_ca_key_path: Some(executor_ca_key),
            executor_trust_domain: Some("executors.agentharbor.test".to_string()),
            executor_gateway_url: Some("https://gateway.agentharbor.test".to_string()),
            byo_executor_enabled: true,
            managed_executor_enabled: false,
            self_enroll_mints_per_minute: None,
            sdk_token_key: ah_rest_server::sdk_auth::SdkTokenKey::from_bytes(&[0x5du8; 32]),
            executor_credential_key: ah_local_db::ExecutorCredentialKey::from_bytes(&[0x6eu8; 32]),
            max_session_lifetime_secs: None,
            executor_svid_lifetime_secs: None,
        },
        hosted_pg_names: Some(names.clone()),
        github_webhook_secret: Some(app_secret.clone()),
        ..Default::default()
    };
    let server = Server::new(config)
        .await
        .expect("production hosted server must accept the restricted principals");
    let bound = server.bind().await.expect("bind the production hosted server");
    let base = format!("http://{}", bound.local_addr());
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    let server_handle = tokio::spawn(async move {
        bound
            .serve_with_shutdown(async move {
                let _ = shutdown_rx.await;
            })
            .await
    });
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("build HTTP client");
    for (who, user, email, org) in [
        ("A", &alice, &email_a, &org_a),
        ("B", &bob, &email_b, &org_b),
    ] {
        let response = client
            .get(format!(
                "{base}/api/v1/chat-installs/{}/placement-info",
                created_a.id
            ))
            .header("host", "agent-harbor.com")
            .header(
                reqwest::header::AUTHORIZATION,
                bearer_for_org(user, email, org),
            )
            .header("X-AH-Tenant", org.as_str())
            .send()
            .await
            .expect("send the placement-info request");
        let status = response.status().as_u16();
        let body: serde_json::Value = response.json().await.unwrap_or(serde_json::Value::Null);
        observed.push(format!(
            "{who} placement-info of A's install: {status} error={} manifest_registered={}",
            body["error"], body["manifest_registered"]
        ));
    }

    for (label, body, signature) in [
        (
            "forged App signature",
            github_delivery(4242),
            Some(compute_signature(
                b"not-the-app-secret",
                github_delivery(4242).as_bytes(),
            )),
        ),
        ("no signature", github_delivery(4242), None),
        (
            "unknown installation",
            github_delivery(999),
            Some(compute_signature(
                app_secret.as_bytes(),
                github_delivery(999).as_bytes(),
            )),
        ),
        (
            "request 7 of the installation A and B link",
            github_delivery(4242),
            Some(compute_signature(
                app_secret.as_bytes(),
                github_delivery(4242).as_bytes(),
            )),
        ),
    ] {
        let mut request = client
            .post(format!("{base}/api/v1/chat/github/webhook/app-route"))
            .header("host", "agent-harbor.com")
            .header(GITHUB_DELIVERY_HEADER, format!("delivery-{label}-{suffix}"))
            .header(GITHUB_EVENT_HEADER, "pull_request")
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body);
        if let Some(signature) = signature {
            request = request.header(GITHUB_SIGNATURE_HEADER, signature);
        }
        let status = request.send().await.expect("send the GitHub delivery").status();
        observed.push(format!("GitHub delivery, {label}: {}", status.as_u16()));
    }
    // Operator decision 2026-11-18, "apply in each, rows decide": the
    // installation both organizations link is processed once per install;
    // only rows whose users' sessions saw the merged head are confirmed.
    // Each GitHub request row as (number, merged, forge-verified).
    macro_rules! github_rows {
        ($user:expr) => {
            BadgeLedgerStore::new(&badge_pool)
                .pull_requests($user)
                .await
                .expect("read the ledger")
                .iter()
                .filter(|row| row.forge_kind == "github")
                .map(|row| {
                    (
                        row.pr_number,
                        row.status == BadgePullRequestStatus::Merged,
                        row.forge_verified,
                    )
                })
                .collect::<Vec<_>>()
        };
    }
    observed.push(format!(
        "after request 7: alice {:?} bob {:?}",
        github_rows!(&alice),
        github_rows!(&bob)
    ));
    let request_8 = github_merge_of(4242, 8);
    for delivery in ["request-8", "request-8-redelivered"] {
        let status = client
            .post(format!("{base}/api/v1/chat/github/webhook/app-route"))
            .header("host", "agent-harbor.com")
            .header(
                GITHUB_DELIVERY_HEADER,
                format!("delivery-{delivery}-{suffix}"),
            )
            .header(GITHUB_EVENT_HEADER, "pull_request")
            .header(
                GITHUB_SIGNATURE_HEADER,
                compute_signature(app_secret.as_bytes(), request_8.as_bytes()),
            )
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(request_8.clone())
            .send()
            .await
            .expect("send the GitHub delivery")
            .status();
        observed.push(format!(
            "GitHub delivery, {delivery}: {} alice {:?} bob {:?}",
            status.as_u16(),
            github_rows!(&alice),
            github_rows!(&bob)
        ));
    }
    let merged_at_8 = |rows: Vec<ah_domain_types::telemetry_badge::BadgeLedgerPullRequest>| {
        rows.into_iter()
            .filter(|row| row.pr_number == 8)
            .map(|row| row.merged_at)
            .collect::<Vec<_>>()
    };
    let before_redelivery = (
        merged_at_8(BadgeLedgerStore::new(&badge_pool).pull_requests(&alice).await.expect("a")),
        merged_at_8(BadgeLedgerStore::new(&badge_pool).pull_requests(&bob).await.expect("b")),
    );
    let status = client
        .post(format!("{base}/api/v1/chat/github/webhook/app-route"))
        .header("host", "agent-harbor.com")
        .header(
            GITHUB_DELIVERY_HEADER,
            format!("delivery-request-8-{suffix}"),
        )
        .header(GITHUB_EVENT_HEADER, "pull_request")
        .header(
            GITHUB_SIGNATURE_HEADER,
            compute_signature(app_secret.as_bytes(), request_8.as_bytes()),
        )
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(request_8.clone())
        .send()
        .await
        .expect("send the GitHub delivery")
        .status();
    let after_redelivery = (
        merged_at_8(BadgeLedgerStore::new(&badge_pool).pull_requests(&alice).await.expect("a")),
        merged_at_8(BadgeLedgerStore::new(&badge_pool).pull_requests(&bob).await.expect("b")),
    );
    observed.push(format!(
        "GitHub delivery, request 8 under its first delivery id again: {} merge times unchanged: {}",
        status.as_u16(),
        before_redelivery == after_redelivery
    ));
    store.revoke_in_org(&org_b, linked_twice.id).await.expect("B revokes its link");
    observed.push(format!(
        "GitHub resolver after B revokes its link: {}",
        all_named(store.find_for_github_delivery(4242).await)
    ));
    for (label, path) in [
        ("former one-segment URL", gitlab_route_b.clone()),
        ("wrong secret", format!("{}/gl-route-b-wrong", gitlab_b.id)),
        (
            "B's install URL",
            format!("{}/{gitlab_route_b}", gitlab_b.id),
        ),
    ] {
        let status = client
            .post(format!("{base}/api/v1/chat/gitlab/webhook/{path}"))
            .header("host", "agent-harbor.com")
            .header(
                GITLAB_DELIVERY_HEADER,
                format!("gl-delivery-{label}-{suffix}"),
            )
            .header(GITLAB_LEGACY_TOKEN_HEADER, gitlab_token_b.as_str())
            .header("X-Gitlab-Event", "Merge Request Hook")
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(gitlab_delivery.clone())
            .send()
            .await
            .expect("send the GitLab delivery")
            .status();
        observed.push(format!("GitLab delivery, {label}: {}", status.as_u16()));
    }
    for (who, user) in [("alice", &alice), ("bob", &bob)] {
        let rows = BadgeLedgerStore::new(&badge_pool)
            .pull_requests(user)
            .await
            .expect("read the ledger");
        observed.push(format!("{who}'s request: {:?}", {
            let mut rows = rows
                .iter()
                .map(|row| {
                    (
                        row.forge_kind.clone(),
                        row.status == BadgePullRequestStatus::Merged,
                        row.forge_verified,
                    )
                })
                .collect::<Vec<_>>();
            rows.sort();
            rows
        }));
    }
    badge_pool.close().await;
    let metadata_after: Option<String> =
        sqlx::query_scalar("SELECT install_metadata FROM chat_org_installs WHERE id = $1")
            .bind(created_a.id)
            .fetch_one(&seed)
            .await
            .expect("read A's metadata");

    shutdown_tx.send(()).expect("signal the production server shutdown");
    server_handle
        .await
        .expect("hosted server task joins")
        .expect("production structured shutdown succeeds");
    let observed: Vec<String> = observed
        .into_iter()
        .map(|line| relabel(line, &[(&org_a, "<org-a>"), (&org_b, "<org-b>")]))
        .collect();
    log.record(format!("observed={observed:#?}"));
    drop(store);
    drop(request_db);
    raw_request.close().await;
    seed.close().await;
    teardown(&admin, &names).await;
    admin.close().await;
    fixture.release().await;

    assert_eq!(
        observed,
        vec![
            "created: A in A=true B in B=true distinct ids=true".to_string(),
            "get: A's own=true B for A's id=None".to_string(),
            "list A: [true]".to_string(),
            "B updates A's metadata: not found=true".to_string(),
            "after B's revoke A's is active: Some(true)".to_string(),
            "unscoped: by secret refused by id refused by installation id refused".to_string(),
            "GitHub resolver: 4242=A 4343=B 999=none".to_string(),
            "GitLab resolver: B's pair=B's GitLab wrong secret=none A's id=none empty=none"
                .to_string(),
            "GitHub resolver for an installation two organizations link: A,B's link".to_string(),
            "B sees A's: 0; B updates A's: ok:0".to_string(),
            "B inserts a row of A: rls".to_string(),
            "A deletes its own: permission denied".to_string(),
            "unsigned sees 0; stored 4".to_string(),
            "A placement-info of A's install: 200 error=null manifest_registered=false".to_string(),
            "B placement-info of A's install: 404 error=\"install_not_found\" \
             manifest_registered=null"
                .to_string(),
            "GitHub delivery, forged App signature: 401".to_string(),
            "GitHub delivery, no signature: 401".to_string(),
            "GitHub delivery, unknown installation: 404".to_string(),
            "GitHub delivery, request 7 of the installation A and B link: 200".to_string(),
            "after request 7: alice [(7, true, true), (8, false, false)] \
             bob [(7, false, false), (8, false, false)]"
                .to_string(),
            "GitHub delivery, request-8: 200 alice [(7, true, true), (8, true, true)] \
             bob [(7, false, false), (8, true, true)]"
                .to_string(),
            "GitHub delivery, request-8-redelivered: 200 alice [(7, true, true), (8, true, true)] \
             bob [(7, false, false), (8, true, true)]"
                .to_string(),
            "GitHub delivery, request 8 under its first delivery id again: 200 \
             merge times unchanged: true"
                .to_string(),
            "GitHub resolver after B revokes its link: A".to_string(),
            "GitLab delivery, former one-segment URL: 401".to_string(),
            "GitLab delivery, wrong secret: 404".to_string(),
            "GitLab delivery, B's install URL: 200".to_string(),
            "alice's request: [(\"github\", true, true), (\"github\", true, true)]".to_string(),
            "bob's request: [(\"github\", false, false), (\"github\", true, true), \
             (\"gitlab\", true, true)]"
                .to_string(),
        ],
        "org-scoped installs on the hosted plane"
    );
    assert_eq!(
        metadata_after.map(|text| serde_json::from_str::<serde_json::Value>(&text).ok()),
        Some(Some(serde_json::json!({ "installation_id": 4242 }))),
        "no request changed org A's install"
    );
}
