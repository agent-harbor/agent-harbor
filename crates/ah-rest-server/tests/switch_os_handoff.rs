// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Leadership-Migration **M1** — handoff orchestration & target
//! provisioning verification tests.
//!
//! These are the three named M1 verification tests. They exercise the real
//! server-side orchestration (`SwitchOsOrchestrator`) against a real
//! `DatabaseSessionStore` (file-backed SQLite) and the real durable
//! `LeaseStore`. The **only** mocked boundary is the network/substrate
//! provisioning seam (`TargetExecutorProvisioner`) — an in-memory provisioner
//! that records calls and returns a synthetic enrolled executor id — so the
//! orchestration LOGIC + lease lifecycle + emitted event are what is tested, per
//! `docs/contributors/Designing-Automated-Tests.md` (mock only the
//! network/provisioning boundary; everything else runs for real).
//!
//! @tag session-leadership-migration
//! @tag switch-os
//! @spec milestones/Session-Leadership-Migration.milestones.org

use std::sync::Arc;

use ah_domain_types::OperatingSystem;
use ah_local_db::{
    Database, DesiredState, IntendParams, LeaseKind, LeaseState, LeaseStore, PoolConfig, TeamId,
    TenantContext,
};
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    SessionEvent, SessionStatus,
};
use ah_rest_server::models::{DatabaseSessionStore, SessionStore};
use ah_rest_server::switch_os::{
    AllowAllSwitchOsPolicy, ProvisionedTarget, SwitchOsError, SwitchOsOrchestrator, SwitchOsPolicy,
    SwitchOsRequest, TargetExecutorProvisioner,
};
use async_trait::async_trait;

/// The orchestrator the source lease is provisioned under — it must match the
/// canonical `switch-os-{session}-{executor}` lease id scheme the orchestrator
/// uses to resolve the source lease for retirement.
const SOURCE_ORCHESTRATOR: &str = "tart";
const TARGET_ORCHESTRATOR: &str = "tart";

/// In-memory provisioner: the single mocked boundary. Records every
/// `provision_target` / `teardown_source` call and returns a synthetic enrolled
/// target executor id. `confirmed_gone` controls whether teardown reports the
/// substrate confirmed the resource gone (drives the I3 `mark_terminated`).
#[derive(Default)]
struct RecordingProvisioner {
    provisioned: tokio::sync::Mutex<Vec<(String, OperatingSystem, Option<String>)>>,
    torn_down: tokio::sync::Mutex<Vec<(String, String)>>,
    /// Explicit target executor id to return; when `None`, a fresh synthetic id
    /// is minted per call (models "always launch fresh").
    fixed_target: Option<String>,
    confirmed_gone: bool,
    /// When set, `provision_target` fails with this message (post-confirmation
    /// failure path is the server's responsibility; not exercised by the
    /// pre-confirmation test).
    fail_provision: Option<String>,
}

impl RecordingProvisioner {
    fn fresh(confirmed_gone: bool) -> Arc<Self> {
        Arc::new(Self {
            confirmed_gone,
            ..Default::default()
        })
    }

    fn pinned(executor_id: &str, confirmed_gone: bool) -> Arc<Self> {
        Arc::new(Self {
            fixed_target: Some(executor_id.to_string()),
            confirmed_gone,
            ..Default::default()
        })
    }

    async fn provisioned(&self) -> Vec<(String, OperatingSystem, Option<String>)> {
        self.provisioned.lock().await.clone()
    }

    async fn torn_down(&self) -> Vec<(String, String)> {
        self.torn_down.lock().await.clone()
    }
}

#[async_trait]
impl TargetExecutorProvisioner for RecordingProvisioner {
    async fn provision_target(
        &self,
        session_id: &str,
        target_os: OperatingSystem,
        pinned_executor: Option<&str>,
        preferred_host: Option<&str>,
    ) -> Result<ProvisionedTarget, String> {
        self.provisioned.lock().await.push((
            session_id.to_string(),
            target_os,
            pinned_executor.map(str::to_string),
        ));
        if let Some(msg) = &self.fail_provision {
            return Err(msg.clone());
        }
        // Precedence mirrors production: an explicit pin wins; otherwise honor the
        // M3 placement preference; otherwise provision fresh.
        let executor_id = pinned_executor
            .map(str::to_string)
            .or_else(|| preferred_host.map(str::to_string))
            .or_else(|| self.fixed_target.clone())
            .unwrap_or_else(|| format!("fresh-{}-{:?}", session_id, target_os).to_lowercase());
        Ok(ProvisionedTarget {
            executor_id,
            orchestrator: TARGET_ORCHESTRATOR.to_string(),
        })
    }

    async fn teardown_source(
        &self,
        session_id: &str,
        source_executor: &str,
    ) -> Result<bool, String> {
        self.torn_down
            .lock()
            .await
            .push((session_id.to_string(), source_executor.to_string()));
        Ok(self.confirmed_gone)
    }
}

/// A policy that denies every switch with a fixed reason — used to exercise the
/// pre-confirmation authorization failure path.
struct DenyAllPolicy;

impl SwitchOsPolicy for DenyAllPolicy {
    fn authorize(
        &self,
        _tenant: &TenantContext,
        _session_id: &str,
        _target_os: OperatingSystem,
        _pinned_executor: Option<&str>,
    ) -> Result<(), String> {
        Err("tenant is not entitled to switch-os".to_string())
    }
}

fn make_request() -> CreateTaskRequest {
    use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "do the work".into(),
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
        workspace_path: None,
        working_copy_mode: None,
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".into(),
            },
            model: "sonnet".into(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: Some("sonnet".into()),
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
        labels: std::collections::HashMap::new(),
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

/// Open a unique file-backed SQLite database (a per-test file avoids the
/// process-wide `cache=shared` in-memory schema that races under nextest).
async fn open_db() -> (tempfile::TempDir, Arc<Database>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let url = format!("sqlite:{}", dir.path().join("state.sqlite").display());
    let db = Database::open(&url, &PoolConfig::default()).await.expect("open db");
    (dir, Arc::new(db))
}

/// Create a session and set its persisted status to Running (Live), without
/// announcing its start: its recording holds no account handoff yet.
async fn create_live_session(store: &DatabaseSessionStore) -> String {
    let ids = store.create_session(&make_request()).await.expect("create session");
    let session_id = ids.into_iter().next().expect("one session id");
    let mut internal = store.get_session(&session_id).await.unwrap().unwrap();
    internal.session.status = SessionStatus::Running;
    store.update_session(&session_id, &internal).await.unwrap();
    session_id
}

/// Announce the session's start, as its launch does: the store then writes
/// the session's account handoff into its recording (FM2 Spec Changes
/// record 20), from the binding its row holds at that moment.
async fn record_session_start(store: &DatabaseSessionStore, session_id: &str) {
    store
        .add_session_event(session_id, SessionEvent::session_started(1))
        .await
        .unwrap();
}

/// A Live session that has started: its recording carries the account
/// handoff of its row, which a migration requires (FM2 Spec Changes record
/// 22). The row here has no account, so the handoff is the empty one.
async fn seed_live_session(store: &DatabaseSessionStore) -> String {
    let session_id = create_live_session(store).await;
    record_session_start(store, &session_id).await;
    session_id
}

/// Record enough events on the session that the server "holds" a history whose
/// length reaches `up_to_seq` (the flushed high-water-mark). This models the M0
/// synchronous flush having landed the frames on the server before the handoff.
async fn seed_flushed_history(store: &DatabaseSessionStore, session_id: &str, up_to_seq: u64) {
    let existing = store.get_session_events(session_id).await.unwrap().len() as u64;
    for i in existing..up_to_seq {
        store
            .add_session_event(
                session_id,
                SessionEvent::log(
                    ah_rest_api_contract::SessionLogLevel::Info,
                    format!("frame {i}"),
                    None,
                    1_000 + i,
                ),
            )
            .await
            .unwrap();
    }
}

/// Provision a durable source lease under the canonical
/// `switch-os-{session}-{executor}` id + link its executor, so the orchestrator
/// resolves and retires it exactly like a leader that was provisioned via the
/// standard lease path.
async fn seed_source_lease(db: &Database, session_id: &str, source_executor: &str) -> String {
    let lease_id = format!("switch-os-{session_id}-{source_executor}");
    let store = LeaseStore::new(db.pool());
    store
        .intend(&IntendParams {
            lease_id: lease_id.clone(),
            org_id: TenantContext::default().org_id().as_str().to_string(),
            // Org-level source lease (NULL team_id): OT5 follow-up.
            team_id: None,
            orchestrator: SOURCE_ORCHESTRATOR.to_string(),
            lease_kind: LeaseKind::SessionInstance,
            session_id: Some(session_id.to_string()),
            session_group_id: None,
            shard_id: None,
            region: None,
            attributes: None,
            expires_at: None,
        })
        .await
        .unwrap();
    store.mark_running(&lease_id, Some(source_executor)).await.unwrap();
    lease_id
}

fn orchestrator(
    db: &Arc<Database>,
    store: &Arc<DatabaseSessionStore>,
    policy: Arc<dyn SwitchOsPolicy>,
    provisioner: Arc<dyn TargetExecutorProvisioner>,
) -> SwitchOsOrchestrator {
    SwitchOsOrchestrator::new(
        db.pool().clone(),
        store.clone() as Arc<dyn SessionStore>,
        TenantContext::default(),
        policy,
        provisioner,
    )
}

/// M1 verification `e2e_switch_os_provisions_target_and_retires_source`:
/// switch-os provisions a fresh target-OS executor (or the pinned one) and tears
/// down the source lease after the handoff.
#[tokio::test]
async fn e2e_switch_os_provisions_target_and_retires_source() {
    let (_dir, db) = open_db().await;
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));

    let session_id = seed_live_session(&store).await;
    seed_flushed_history(&store, &session_id, 5).await;
    let source_executor = "linux-exec-1";
    let source_lease_id = seed_source_lease(&db, &session_id, source_executor).await;

    let provisioner = RecordingProvisioner::fresh(/* confirmed_gone */ true);
    let orch = orchestrator(
        &db,
        &store,
        Arc::new(AllowAllSwitchOsPolicy),
        provisioner.clone(),
    );

    let outcome = orch
        .handle_switch_os(SwitchOsRequest {
            session_id: session_id.clone(),
            source_executor: Some(source_executor.to_string()),
            target_os: OperatingSystem::Windows,
            pinned_executor: None,
            flushed_seq: 5,
            fenced_snapshot_id: None,
            allow_account_switch: false,
            account_handoff: None,
        })
        .await
        .expect("handoff succeeds");

    // A FRESH target-OS executor was provisioned (no pin was requested).
    let provisioned = provisioner.provisioned().await;
    assert_eq!(provisioned.len(), 1, "one target provision");
    assert_eq!(provisioned[0].0, session_id);
    assert_eq!(provisioned[0].1, OperatingSystem::Windows);
    assert_eq!(provisioned[0].2, None, "no pinned executor => fresh");
    assert!(!outcome.target_executor.is_empty());

    // A durable session_instance lease was minted + marked running for the target.
    let lease_store = LeaseStore::new(db.pool());
    let target_lease = lease_store.get(&outcome.target_lease_id).await.unwrap().unwrap();
    assert_eq!(target_lease.state, LeaseState::Running);
    assert_eq!(
        target_lease.executor_id.as_deref(),
        Some(outcome.target_executor.as_str())
    );
    assert_eq!(
        target_lease.session_id.as_deref(),
        Some(session_id.as_str())
    );

    // The SOURCE lease was retired: desired=terminated, torn down, and — because
    // the substrate confirmed gone — driven to the terminal `terminated` state.
    assert_eq!(
        outcome.retired_source_lease_id.as_deref(),
        Some(source_lease_id.as_str())
    );
    let torn = provisioner.torn_down().await;
    assert_eq!(torn.len(), 1);
    assert_eq!(torn[0], (session_id.clone(), source_executor.to_string()));
    let source_lease = lease_store.get(&source_lease_id).await.unwrap().unwrap();
    assert_eq!(
        source_lease.desired,
        DesiredState::Terminated,
        "retirement goal set"
    );
    assert_eq!(
        source_lease.state,
        LeaseState::Terminated,
        "terminal only after the substrate confirmed gone (I3)"
    );

    // The session transitioned to Dormant (persisted as Paused, Dormant-mapped).
    let internal = store.get_session(&session_id).await.unwrap().unwrap();
    assert_eq!(internal.session.status, SessionStatus::Paused);
}

/// M1 verification `e2e_switch_os_provisions_target_and_retires_source` (pinned
/// variant): the `--executor` pin selects a SPECIFIC target machine instead of a
/// fresh one, and the source is still retired.
#[tokio::test]
async fn e2e_switch_os_provisions_pinned_target_and_retires_source() {
    let (_dir, db) = open_db().await;
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));

    let session_id = seed_live_session(&store).await;
    seed_flushed_history(&store, &session_id, 3).await;
    let source_executor = "linux-exec-2";
    let source_lease_id = seed_source_lease(&db, &session_id, source_executor).await;

    let pinned = "win-builder-3";
    let provisioner = RecordingProvisioner::pinned(pinned, /* confirmed_gone */ true);
    let orch = orchestrator(
        &db,
        &store,
        Arc::new(AllowAllSwitchOsPolicy),
        provisioner.clone(),
    );

    let outcome = orch
        .handle_switch_os(SwitchOsRequest {
            session_id: session_id.clone(),
            source_executor: Some(source_executor.to_string()),
            target_os: OperatingSystem::Windows,
            pinned_executor: Some(pinned.to_string()),
            flushed_seq: 3,
            fenced_snapshot_id: None,
            allow_account_switch: false,
            account_handoff: None,
        })
        .await
        .expect("handoff succeeds");

    // The pin was honored: the provisioner saw the pinned executor and the
    // target executor is the pinned machine.
    let provisioned = provisioner.provisioned().await;
    assert_eq!(provisioned[0].2.as_deref(), Some(pinned));
    assert_eq!(outcome.target_executor, pinned);

    // Source still retired.
    assert_eq!(
        outcome.retired_source_lease_id.as_deref(),
        Some(source_lease_id.as_str())
    );
    let source_lease = LeaseStore::new(db.pool()).get(&source_lease_id).await.unwrap().unwrap();
    assert_eq!(source_lease.state, LeaseState::Terminated);
}

/// M1 verification `test_switch_os_preconfirm_failure_keeps_session_local`: a
/// failure BEFORE server confirmation (here: entitlement denied, and separately:
/// the flushed history is not yet held) leaves the session on the current
/// executor and the agent continues unaffected — no target is provisioned, the
/// source lease is untouched (no premature teardown), and no handoff event is
/// recorded.
#[tokio::test]
async fn test_switch_os_preconfirm_failure_keeps_session_local() {
    let (_dir, db) = open_db().await;
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));

    let session_id = seed_live_session(&store).await;
    seed_flushed_history(&store, &session_id, 4).await;
    let source_executor = "linux-exec-3";
    let source_lease_id = seed_source_lease(&db, &session_id, source_executor).await;
    let events_before = store.get_session_events(&session_id).await.unwrap().len();

    // --- (a) Entitlement/policy denial (pre-confirmation) -----------------
    let provisioner = RecordingProvisioner::fresh(true);
    let orch = orchestrator(&db, &store, Arc::new(DenyAllPolicy), provisioner.clone());

    let err = orch
        .handle_switch_os(SwitchOsRequest {
            session_id: session_id.clone(),
            source_executor: Some(source_executor.to_string()),
            target_os: OperatingSystem::Macos,
            pinned_executor: None,
            flushed_seq: 4,
            fenced_snapshot_id: None,
            allow_account_switch: false,
            account_handoff: None,
        })
        .await
        .expect_err("denied switch must fail before confirmation");
    assert!(
        matches!(err, SwitchOsError::Unauthorized(_)),
        "policy denial: {err:?}"
    );

    // No target provisioned, no teardown, session STILL Running (local), source
    // lease untouched, no handoff event recorded.
    assert!(
        provisioner.provisioned().await.is_empty(),
        "no target provisioned on denial"
    );
    assert!(
        provisioner.torn_down().await.is_empty(),
        "no premature source teardown"
    );
    let internal = store.get_session(&session_id).await.unwrap().unwrap();
    assert_eq!(
        internal.session.status,
        SessionStatus::Running,
        "the session stays on the current executor (Live)"
    );
    let source_lease = LeaseStore::new(db.pool()).get(&source_lease_id).await.unwrap().unwrap();
    assert_eq!(
        source_lease.state,
        LeaseState::Running,
        "source lease untouched"
    );
    assert_eq!(
        source_lease.desired,
        DesiredState::Running,
        "source lease not retired"
    );
    assert_eq!(
        store.get_session_events(&session_id).await.unwrap().len(),
        events_before,
        "no handoff event recorded before confirmation"
    );
    assert!(
        !migration_event_present(&store, &session_id).await,
        "no leadership-migration event on the denied path"
    );

    // --- (b) Flushed history not yet held (pre-confirmation) --------------
    // The client claims a higher flushed high-water-mark than the server holds;
    // the server refuses to confirm rather than hand off on a partial flush.
    let provisioner2 = RecordingProvisioner::fresh(true);
    let orch2 = orchestrator(
        &db,
        &store,
        Arc::new(AllowAllSwitchOsPolicy),
        provisioner2.clone(),
    );
    let err = orch2
        .handle_switch_os(SwitchOsRequest {
            session_id: session_id.clone(),
            source_executor: Some(source_executor.to_string()),
            target_os: OperatingSystem::Macos,
            pinned_executor: None,
            flushed_seq: 99, // more than the 4 frames the server holds
            fenced_snapshot_id: None,
            allow_account_switch: false,
            account_handoff: None,
        })
        .await
        .expect_err("must refuse to confirm without the full flushed history");
    assert!(
        matches!(err, SwitchOsError::FlushedHistoryNotHeld { .. }),
        "history-not-held: {err:?}"
    );
    assert!(
        provisioner2.provisioned().await.is_empty(),
        "no provision on partial flush"
    );
    assert!(
        provisioner2.torn_down().await.is_empty(),
        "no teardown on partial flush"
    );
    let internal = store.get_session(&session_id).await.unwrap().unwrap();
    assert_eq!(
        internal.session.status,
        SessionStatus::Running,
        "the session still runs locally after a refused confirmation"
    );
    let source_lease = LeaseStore::new(db.pool()).get(&source_lease_id).await.unwrap().unwrap();
    assert_eq!(source_lease.state, LeaseState::Running);
}

/// M1 verification `test_leadership_migration_event_emitted`: a completed handoff
/// records a `SessionLeadershipMigrated` event carrying the source/target
/// executors, the target OS, and the flushed sequence high-water-mark.
#[tokio::test]
async fn test_leadership_migration_event_emitted() {
    let (_dir, db) = open_db().await;
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));

    let session_id = seed_live_session(&store).await;
    seed_flushed_history(&store, &session_id, 7).await;
    let source_executor = "macos-exec-1";
    seed_source_lease(&db, &session_id, source_executor).await;

    let provisioner = RecordingProvisioner::pinned("linux-target-9", true);
    let orch = orchestrator(&db, &store, Arc::new(AllowAllSwitchOsPolicy), provisioner);

    let outcome = orch
        .handle_switch_os(SwitchOsRequest {
            session_id: session_id.clone(),
            source_executor: Some(source_executor.to_string()),
            target_os: OperatingSystem::Linux,
            pinned_executor: Some("linux-target-9".to_string()),
            flushed_seq: 7,
            fenced_snapshot_id: None,
            allow_account_switch: false,
            account_handoff: None,
        })
        .await
        .expect("handoff succeeds");

    let events = store.get_session_events(&session_id).await.unwrap();
    let migrated = events
        .iter()
        .find_map(|e| match e {
            SessionEvent::SessionLeadershipMigrated(m) => Some(m),
            _ => None,
        })
        .expect("a SessionLeadershipMigrated event was recorded");

    assert_eq!(
        String::from_utf8_lossy(&migrated.source_executor),
        source_executor
    );
    assert_eq!(
        String::from_utf8_lossy(&migrated.target_executor),
        "linux-target-9"
    );
    assert_eq!(String::from_utf8_lossy(&migrated.target_os), "linux");
    assert_eq!(
        migrated.flushed_seq, 7,
        "records the flushed high-water-mark"
    );
    // The event's target executor matches the outcome's provisioned target.
    assert_eq!(
        String::from_utf8_lossy(&migrated.target_executor),
        outcome.target_executor
    );
}

/// Org-Team **OT5** follow-up: the target session-instance lease minted by the
/// handoff records the REAL active team (from the orchestrator's `with_team`,
/// sourced at a live route from the request's OT2 `TeamContext`), and an
/// org-level handoff records a NULL `team_id` — NOT the org id. The column is
/// fully nullable (NULL ⇒ org-level), so we no longer overload it with the org.
#[tokio::test]
async fn verify_instance_lease_carries_active_team_else_null() {
    // --- (a) An active team is recorded on the minted lease. ---
    let (_dir, db) = open_db().await;
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));

    // Prove the schema made the column NULLABLE per backend (SQLite here): the
    // whole change hinges on `instance_leases.team_id` being nullable.
    let notnull: i64 = {
        let rows = sqlx::query("PRAGMA table_info(instance_leases)")
            .fetch_all(db.pool())
            .await
            .unwrap();
        rows.iter()
            .find(|r| sqlx::Row::get::<String, _>(*r, "name") == "team_id")
            .map(|r| {
                sqlx::Row::try_get::<i64, _>(r, "notnull")
                    .or_else(|_| sqlx::Row::try_get::<i32, _>(r, "notnull").map(|v| v as i64))
                    .unwrap_or(1)
            })
            .expect("instance_leases has a team_id column")
    };
    assert_eq!(
        notnull, 0,
        "instance_leases.team_id must be NULLABLE (NULL ⇒ org-level)"
    );

    let session_id = seed_live_session(&store).await;
    seed_flushed_history(&store, &session_id, 4).await;
    let source_executor = "linux-team-exec-1";
    seed_source_lease(&db, &session_id, source_executor).await;

    let team = TeamId::new("11111111-1111-1111-1111-111111111111").unwrap();
    let provisioner = RecordingProvisioner::pinned("win-team-target-1", true);
    let orch = orchestrator(&db, &store, Arc::new(AllowAllSwitchOsPolicy), provisioner)
        .with_team(Some(team.clone()));

    let outcome = orch
        .handle_switch_os(SwitchOsRequest {
            session_id: session_id.clone(),
            source_executor: Some(source_executor.to_string()),
            target_os: OperatingSystem::Windows,
            pinned_executor: Some("win-team-target-1".to_string()),
            flushed_seq: 4,
            fenced_snapshot_id: None,
            allow_account_switch: false,
            account_handoff: None,
        })
        .await
        .expect("handoff under an active team succeeds");

    let lease_store = LeaseStore::new(db.pool());
    let lease = lease_store.get(&outcome.target_lease_id).await.unwrap().unwrap();
    assert_eq!(
        lease.team_id.as_deref(),
        Some("11111111-1111-1111-1111-111111111111"),
        "the lease records the REAL active team"
    );
    // The org id must NOT have leaked into team_id (no overload).
    assert_ne!(
        lease.team_id.as_deref(),
        Some(TenantContext::default().org_id().as_str()),
        "team_id must not be overloaded with the org id"
    );

    // --- (b) An org-level handoff records a NULL team_id (not the org id). ---
    let (_dir2, db2) = open_db().await;
    let store2 = Arc::new(DatabaseSessionStore::new(Arc::clone(&db2)));
    let session2 = seed_live_session(&store2).await;
    seed_flushed_history(&store2, &session2, 2).await;
    let source2 = "linux-orglevel-exec-1";
    seed_source_lease(&db2, &session2, source2).await;

    // Default orchestrator: no `with_team` ⇒ org-level.
    let provisioner2 = RecordingProvisioner::pinned("win-orglevel-target-1", true);
    let orch2 = orchestrator(
        &db2,
        &store2,
        Arc::new(AllowAllSwitchOsPolicy),
        provisioner2,
    );
    let outcome2 = orch2
        .handle_switch_os(SwitchOsRequest {
            session_id: session2.clone(),
            source_executor: Some(source2.to_string()),
            target_os: OperatingSystem::Windows,
            pinned_executor: Some("win-orglevel-target-1".to_string()),
            flushed_seq: 2,
            fenced_snapshot_id: None,
            allow_account_switch: false,
            account_handoff: None,
        })
        .await
        .expect("org-level handoff succeeds");

    let lease2 = LeaseStore::new(db2.pool())
        .get(&outcome2.target_lease_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        lease2.team_id, None,
        "an org-level handoff records a NULL team_id (not the org id)"
    );
}

async fn migration_event_present(store: &DatabaseSessionStore, session_id: &str) -> bool {
    store
        .get_session_events(session_id)
        .await
        .unwrap()
        .iter()
        .any(|e| matches!(e, SessionEvent::SessionLeadershipMigrated(_)))
}

/// A credential registry on disk with the two corporate accounts, classified by
/// kind: `corp-account-a` with `a_kind`, `corp-account-b` a long-lived issued
/// token (vault-synced, materializable anywhere).
async fn corp_registry(
    dir: &std::path::Path,
    a_kind: ah_credentials::kind::CredentialKind,
) -> ah_credentials::CredentialsConfig {
    use ah_credentials::{Account, AccountRegistry, AgentSoftware, kind::CredentialKind};
    let config = ah_credentials::CredentialsConfig {
        storage_path: Some(dir.to_path_buf()),
        ..Default::default()
    };
    let registry = AccountRegistry::new(config.clone());
    registry
        .add_account(
            Account::new("corp-account-a".to_string(), AgentSoftware::Claude)
                .with_credential_kind(a_kind),
        )
        .await
        .expect("add corp-account-a");
    registry
        .add_account(
            Account::new("corp-account-b".to_string(), AgentSoftware::Claude)
                .with_credential_kind(CredentialKind::LongLivedIssuedToken),
        )
        .await
        .expect("add corp-account-b");
    registry.save().await.expect("save registry");
    config
}

/// Bind the session to `corp-account-a`, permitted `corp-account-a` and
/// `corp-account-b` by its governed repositories.
async fn bind_corp_session(db: &Database, session_id: &str) {
    use ah_domain_types::{AccountLineageReason, SessionAccountAffinity};
    let mut affinity = SessionAccountAffinity {
        effective_allowed_accounts: Some(vec![
            "corp-account-a".to_string(),
            "corp-account-b".to_string(),
        ]),
        history_exposed_repositories: vec!["repo-company-a".to_string()],
        ..Default::default()
    };
    affinity.bind(
        "corp-account-a",
        Some("anthropic".to_string()),
        AccountLineageReason::Initial,
        1,
    );
    assert!(
        ah_local_db::SessionStore::new(db.pool(), &TenantContext::default())
            .record_account_affinity(session_id, &affinity)
            .await
            .expect("bind")
    );
}

/// RAR4: the server consults the session's durable account affinity before
/// confirming. A HostBound associated account without `--allow-account-switch`
/// refuses the migration before step 3 (nothing provisioned, the session still
/// Live); with the flag the permitted alternate is bound, persisted, stamped on
/// the target lease and recorded as `SessionAccountSwitched(executor_migration)`;
/// a vault-synced account is preserved.
#[tokio::test]
async fn e2e_switch_os_carries_associated_account_and_fails_closed_before_confirmation() {
    use ah_credentials::kind::CredentialKind;
    use ah_rest_server::switch_os::RegistryAccountPortability;

    let (_dir, db) = open_db().await;
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let creds = tempfile::tempdir().expect("credentials dir");

    // --- HostBound (a rotating token with no target lineage) -------------
    let session_id = create_live_session(&store).await;
    bind_corp_session(&db, &session_id).await;
    record_session_start(&store, &session_id).await;
    seed_flushed_history(&store, &session_id, 3).await;
    let host_bound = corp_registry(creds.path(), CredentialKind::RotatingToken).await;
    let request = |allow_account_switch: bool| SwitchOsRequest {
        session_id: session_id.clone(),
        source_executor: None,
        target_os: OperatingSystem::Linux,
        pinned_executor: None,
        flushed_seq: 3,
        fenced_snapshot_id: None,
        allow_account_switch,
        account_handoff: None,
    };

    let provisioner = RecordingProvisioner::fresh(true);
    let refused = orchestrator(
        &db,
        &store,
        Arc::new(AllowAllSwitchOsPolicy),
        provisioner.clone(),
    )
    .with_account_portability(Arc::new(RegistryAccountPortability::new(
        host_bound.clone(),
    )))
    .handle_switch_os(request(false))
    .await
    .expect_err("a HostBound account must not migrate without --allow-account-switch");
    assert!(
        matches!(refused, SwitchOsError::AccountAffinity(_)),
        "{refused:?}"
    );
    assert!(
        provisioner.provisioned().await.is_empty(),
        "refused before step 3"
    );
    assert_eq!(
        store.get_session(&session_id).await.unwrap().unwrap().session.status,
        SessionStatus::Running,
        "the session stays Live on its executor"
    );

    // --- --allow-account-switch binds the permitted alternate ------------
    let outcome = orchestrator(
        &db,
        &store,
        Arc::new(AllowAllSwitchOsPolicy),
        provisioner.clone(),
    )
    .with_account_portability(Arc::new(RegistryAccountPortability::new(host_bound)))
    .handle_switch_os(request(true))
    .await
    .expect("an authorized account switch migrates");
    let target = outcome.target_account.expect("bound account");
    assert_eq!(target.account, "corp-account-b");
    assert_eq!(target.switched_from.as_deref(), Some("corp-account-a"));
    let lease = LeaseStore::new(db.pool())
        .get(&outcome.target_lease_id)
        .await
        .unwrap()
        .expect("target lease");
    let attributes: serde_json::Value =
        serde_json::from_str(lease.attributes.as_deref().expect("attributes")).unwrap();
    assert_eq!(attributes["associated_account"], "corp-account-b");
    assert_eq!(attributes["account_switched_from"], "corp-account-a");
    let row = ah_local_db::SessionStore::new(db.pool(), &TenantContext::default())
        .get(&session_id)
        .await
        .unwrap()
        .expect("row");
    assert_eq!(row.associated_account.as_deref(), Some("corp-account-b"));
    assert_eq!(
        row.account_lineage.last().map(|entry| entry.reason),
        Some(ah_domain_types::AccountLineageReason::ExecutorMigration)
    );
    let events = store.get_session_events(&session_id).await.unwrap();
    assert!(events.iter().any(|event| matches!(
        event.account_event(),
        Some(
            ah_domain_types::SessionAccountEvent::SessionAccountSwitched {
                reason: ah_domain_types::AccountLineageReason::ExecutorMigration,
                ..
            }
        )
    )));
    let migrated = events
        .iter()
        .find_map(|event| match event {
            SessionEvent::SessionLeadershipMigrated(migrated) => Some(migrated.clone()),
            _ => None,
        })
        .expect("migration event");
    assert_eq!(
        migrated.associated_account.as_deref(),
        Some(b"corp-account-b".as_slice())
    );

    // --- A vault-synced account is preserved ------------------------------
    let synced_dir = tempfile::tempdir().expect("credentials dir");
    let synced = corp_registry(synced_dir.path(), CredentialKind::LongLivedIssuedToken).await;
    let preserved_session = create_live_session(&store).await;
    bind_corp_session(&db, &preserved_session).await;
    record_session_start(&store, &preserved_session).await;
    seed_flushed_history(&store, &preserved_session, 2).await;
    let outcome = orchestrator(&db, &store, Arc::new(AllowAllSwitchOsPolicy), provisioner)
        .with_account_portability(Arc::new(RegistryAccountPortability::new(synced)))
        .handle_switch_os(SwitchOsRequest {
            session_id: preserved_session.clone(),
            source_executor: None,
            target_os: OperatingSystem::Macos,
            pinned_executor: None,
            flushed_seq: 2,
            fenced_snapshot_id: None,
            allow_account_switch: false,
            account_handoff: None,
        })
        .await
        .expect("a migratable account migrates");
    let target = outcome.target_account.expect("bound account");
    assert_eq!(target.account, "corp-account-a");
    assert_eq!(target.switched_from, None);
    assert_eq!(
        target.portability,
        ah_rest_api_contract::AccountPortability::LongLivedIssuedToken
    );
}

/// The handoff `bind_corp_session` records on the row.
fn corp_row_handoff() -> ah_rest_api_contract::SwitchOsAccountHandoff {
    ah_rest_api_contract::SwitchOsAccountHandoff {
        associated_account: Some("corp-account-a".to_string()),
        associated_provider: Some("anthropic".to_string()),
        effective_allowed_providers: None,
        effective_allowed_accounts: Some(vec![
            "corp-account-a".to_string(),
            "corp-account-b".to_string(),
        ]),
        history_exposed_repositories: vec!["repo-company-a".to_string()],
        workspace_facts: None,
        governing_data_sources: Vec::new(),
    }
}

/// A data source that admits `corp-account-a` only.
fn finance_source() -> ah_domain_types::DataSourceGovernance {
    ah_domain_types::DataSourceGovernance {
        source: "directory:finance".to_string(),
        allowed_providers: None,
        allowed_accounts: Some(vec!["corp-account-a".to_string()]),
    }
}

fn tool_result(id: &str) -> SessionEvent {
    SessionEvent::ToolResult(ah_rest_api_contract::SessionToolResultEvent {
        tool_name: b"Bash".to_vec(),
        tool_output: b"ok".to_vec(),
        tool_execution_id: id.as_bytes().to_vec(),
        status: ah_rest_api_contract::SessionToolStatus::Completed,
        exit_code: 0,
        output_metrics_json: None,
        pipeline_stages_json: None,
        timestamp: 1,
    })
}

/// FM2 Spec Changes record 20: the session's recording carries its account
/// handoff, written at start and again whenever it changes. The server
/// writes it from the session's row: right after `SessionStarted` (the
/// binding the launch recorded), and, when a data source joined the
/// governing set during the turn (a row change no event announces), right
/// before the tool result that let its content in. An unchanged handoff is
/// not written again. Replaying the `events.ahr` the server wrote gives the
/// current handoff, exposure record included.
#[tokio::test]
async fn the_recording_carries_the_account_handoff_from_start_and_on_change() {
    use ah_rest_server::ahr_events::{
        AhrEventWriterRegistry, events_ahr_path, reconstruct_session_events,
    };

    let (dir, db) = open_db().await;
    let recordings = dir.path().join("recordings");
    let writers = Arc::new(AhrEventWriterRegistry::new(
        recordings.clone(),
        ah_core::EventStoragePolicy::Hybrid,
    ));
    let store = Arc::new(DatabaseSessionStore::with_ahr_writers(
        Arc::clone(&db),
        Arc::clone(&writers),
    ));
    let session_id = create_live_session(&store).await;
    bind_corp_session(&db, &session_id).await;

    record_session_start(&store, &session_id).await;
    // A tool reads a governed data source: the row's governing set grows.
    assert!(
        ah_local_db::SessionStore::new(db.pool(), &TenantContext::default())
            .record_data_source_read(&session_id, &finance_source())
            .await
            .expect("the read is recorded")
    );
    store.add_session_event(&session_id, tool_result("call-1")).await.unwrap();
    // Nothing changed since: no handoff is written again.
    store.add_session_event(&session_id, tool_result("call-2")).await.unwrap();
    writers.flush_session(&session_id);

    let recorded =
        reconstruct_session_events(&events_ahr_path(&recordings, &session_id)).expect("read");
    let kinds: Vec<&str> = recorded
        .iter()
        .map(|event| match event {
            SessionEvent::SessionStarted(_) => "started",
            SessionEvent::SessionAccountHandoff(_) => "handoff",
            SessionEvent::ToolResult(_) => "result",
            _ => "other",
        })
        .filter(|kind| *kind != "other")
        .collect();
    assert_eq!(
        kinds,
        vec!["started", "handoff", "handoff", "result", "result"],
        "written at start, and again before the content the change let in"
    );
    let handoffs: Vec<_> = recorded.iter().filter_map(SessionEvent::account_handoff).collect();
    assert_eq!(handoffs[0], corp_row_handoff(), "the handoff at start");
    let mut grown = corp_row_handoff();
    grown.governing_data_sources = vec![finance_source()];
    assert_eq!(handoffs[1], grown, "the exposure record grew");
    assert_eq!(
        ah_rest_api_contract::replay_account_handoff(&recorded),
        Some(grown),
        "replaying the recording reconstructs the current handoff"
    );
}

/// FM2 Spec Changes record 20 (`specs/Credentials-Management.md`, "History
/// exposure, in general": the exposure record never shrinks): a
/// whole-affinity write that knows less than the row (a snapshot taken
/// earlier, an inherited child affinity) does not shrink it, so the handoff
/// the server writes into the recording afterwards still carries the full
/// exposure: the exposed repository and the narrowed account allow-list.
#[tokio::test]
async fn the_handoff_after_a_smaller_affinity_write_carries_the_full_exposure() {
    use ah_domain_types::{AccountLineageReason, SessionAccountAffinity};

    let (_dir, db) = open_db().await;
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let session_id = create_live_session(&store).await;
    bind_corp_session(&db, &session_id).await;
    // The same binding, no exposed repository and unrestricted allow-lists.
    let mut smaller = SessionAccountAffinity::default();
    smaller.bind(
        "corp-account-a",
        Some("anthropic".to_string()),
        AccountLineageReason::Initial,
        2,
    );
    assert!(
        ah_local_db::SessionStore::new(db.pool(), &TenantContext::default())
            .record_account_affinity(&session_id, &smaller)
            .await
            .expect("the write lands")
    );

    record_session_start(&store, &session_id).await;
    let events = store.get_session_events(&session_id).await.unwrap();
    assert_eq!(
        ah_rest_api_contract::replay_account_handoff(&events),
        Some(corp_row_handoff()),
        "the handoff carries the exposure the row held before the smaller write"
    );
}

/// FM2 Spec Changes record 20 (`specs/Session-Leadership-Migration.md`
/// § Migration Flow, steps 1 and 6): the target binds the handoff the
/// flushed recording carries, exposure record included, not one rebuilt from
/// the session row. The recording's handoff holds a data source that admits
/// `corp-account-a` only; the row (rebuilt without it) admits
/// `corp-account-b` as well. `corp-account-a` is HostBound, so with
/// `--allow-account-switch` a row-based plan would bind `corp-account-b`;
/// the recording's exposure leaves no permitted alternate, and the migration
/// is refused before confirmation.
#[tokio::test]
async fn switch_os_binds_the_handoff_the_flushed_recording_carries() {
    use ah_credentials::kind::CredentialKind;
    use ah_rest_server::switch_os::RegistryAccountPortability;

    let (_dir, db) = open_db().await;
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let creds = tempfile::tempdir().expect("credentials dir");
    let host_bound = corp_registry(creds.path(), CredentialKind::RotatingToken).await;

    let session_id = seed_live_session(&store).await;
    seed_flushed_history(&store, &session_id, 2).await;
    let mut recorded = corp_row_handoff();
    recorded.governing_data_sources = vec![finance_source()];
    store
        .add_session_event(
            &session_id,
            SessionEvent::session_account_handoff(&recorded, 5),
        )
        .await
        .unwrap();
    bind_corp_session(&db, &session_id).await;

    let provisioner = RecordingProvisioner::fresh(true);
    let refused = orchestrator(
        &db,
        &store,
        Arc::new(AllowAllSwitchOsPolicy),
        provisioner.clone(),
    )
    .with_account_portability(Arc::new(RegistryAccountPortability::new(host_bound)))
    .handle_switch_os(SwitchOsRequest {
        session_id: session_id.clone(),
        source_executor: None,
        target_os: OperatingSystem::Linux,
        pinned_executor: None,
        flushed_seq: 3,
        fenced_snapshot_id: None,
        allow_account_switch: true,
        account_handoff: None,
    })
    .await
    .expect_err("the recorded exposure permits no alternate the target can materialize");
    assert!(
        matches!(refused, SwitchOsError::AccountAffinity(_)),
        "{refused:?}"
    );
    assert!(
        provisioner.provisioned().await.is_empty(),
        "refused before step 3"
    );
    let row = ah_local_db::SessionStore::new(db.pool(), &TenantContext::default())
        .get(&session_id)
        .await
        .unwrap()
        .expect("row");
    assert_eq!(
        row.associated_account.as_deref(),
        Some("corp-account-a"),
        "no alternate was bound"
    );
}

/// FM2 Spec Changes record 22 (`specs/Session-Leadership-Migration.md`
/// § Migration Flow, step 6): a session whose held, flushed recording carries
/// no account handoff (one written before recordings carried it) is refused
/// at step 2, before anything is provisioned, with an error that says so, and
/// its row is unchanged. The handoff is not taken from the row instead: the
/// row here binds a vault-synced account that would migrate, so a fallback
/// to it would succeed. The refusal is a `409 Conflict`, as the other
/// step-2 account refusals are.
#[tokio::test]
async fn switch_os_refuses_a_session_whose_recording_carries_no_handoff() {
    use ah_credentials::kind::CredentialKind;
    use ah_rest_server::switch_os::RegistryAccountPortability;

    let (_dir, db) = open_db().await;
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let creds = tempfile::tempdir().expect("credentials dir");
    let synced = corp_registry(creds.path(), CredentialKind::LongLivedIssuedToken).await;

    // No start was announced, and log frames are no refresh point: the held
    // recording carries no handoff, while the row binds `corp-account-a`.
    let session_id = create_live_session(&store).await;
    bind_corp_session(&db, &session_id).await;
    seed_flushed_history(&store, &session_id, 3).await;
    assert!(
        ah_rest_api_contract::replay_account_handoff(
            &store.get_session_events(&session_id).await.unwrap()
        )
        .is_none(),
        "the fixture's recording carries no handoff"
    );
    let row_before = ah_local_db::SessionStore::new(db.pool(), &TenantContext::default())
        .get(&session_id)
        .await
        .unwrap()
        .expect("row");

    let provisioner = RecordingProvisioner::fresh(true);
    let refused = orchestrator(
        &db,
        &store,
        Arc::new(AllowAllSwitchOsPolicy),
        provisioner.clone(),
    )
    .with_account_portability(Arc::new(RegistryAccountPortability::new(synced)))
    .handle_switch_os(SwitchOsRequest {
        session_id: session_id.clone(),
        source_executor: None,
        target_os: OperatingSystem::Linux,
        pinned_executor: None,
        flushed_seq: 3,
        fenced_snapshot_id: None,
        allow_account_switch: true,
        account_handoff: None,
    })
    .await
    .expect_err("a recording without an account handoff is refused");
    assert!(
        matches!(
            &refused,
            SwitchOsError::RecordingCarriesNoAccountHandoff(id) if id == &session_id
        ),
        "{refused:?}"
    );
    let text = refused.to_string();
    assert!(
        text.contains(&session_id) && text.contains("carries no account handoff"),
        "the refusal names the session and the missing handoff: {text}"
    );
    assert!(
        matches!(
            ah_rest_server::error::ServerError::from(refused),
            ah_rest_server::error::ServerError::Conflict(_)
        ),
        "a 409, as the other step-2 account refusals"
    );

    assert!(
        provisioner.provisioned().await.is_empty(),
        "refused before step 3: nothing provisioned"
    );
    assert!(
        provisioner.torn_down().await.is_empty(),
        "nothing torn down"
    );
    assert_eq!(
        store.get_session(&session_id).await.unwrap().unwrap().session.status,
        SessionStatus::Running,
        "the session stays Live on its executor"
    );
    let row_after = ah_local_db::SessionStore::new(db.pool(), &TenantContext::default())
        .get(&session_id)
        .await
        .unwrap()
        .expect("row");
    assert_eq!(
        (
            &row_after.associated_account,
            &row_after.account_lineage,
            &row_after.status
        ),
        (
            &row_before.associated_account,
            &row_before.account_lineage,
            &row_before.status
        ),
        "the row is unchanged"
    );
    assert!(
        !migration_event_present(&store, &session_id).await,
        "no migration event"
    );
}

/// FM2 Spec Changes record 22 makes the handoff load-bearing for every
/// session: one with no account at all (no associated account,
/// unrestricted, no exposure) still has its handoff written at start, the
/// empty one, or it could be neither seeded from nor migrated. The
/// `events.ahr` the server writes carries it ahead of the first user input,
/// replaying it gives the empty handoff, and an unchanged handoff is not
/// written again. Such a session then migrates.
#[tokio::test]
async fn an_account_less_session_records_the_empty_handoff_and_migrates() {
    use ah_rest_server::ahr_events::{
        AhrEventWriterRegistry, events_ahr_path, reconstruct_session_events,
    };

    let (dir, db) = open_db().await;
    let recordings = dir.path().join("recordings");
    let writers = Arc::new(AhrEventWriterRegistry::new(
        recordings.clone(),
        ah_core::EventStoragePolicy::Hybrid,
    ));
    let store = Arc::new(DatabaseSessionStore::with_ahr_writers(
        Arc::clone(&db),
        Arc::clone(&writers),
    ));
    let session_id = create_live_session(&store).await;
    let row = ah_local_db::SessionStore::new(db.pool(), &TenantContext::default())
        .account_affinity(&session_id)
        .await
        .unwrap()
        .expect("the session has a row");
    assert!(
        row.is_empty(),
        "the fixture's session has no account: {row:?}"
    );

    record_session_start(&store, &session_id).await;
    store
        .add_session_event(
            &session_id,
            SessionEvent::UserInput(ah_rest_api_contract::SessionUserInputEvent {
                content: b"hello".to_vec(),
                input_type: b"text".to_vec(),
                user_id: None,
                user_name: None,
                timestamp: 2,
            }),
        )
        .await
        .unwrap();
    store.add_session_event(&session_id, tool_result("call-1")).await.unwrap();
    writers.flush_session(&session_id);

    let recorded =
        reconstruct_session_events(&events_ahr_path(&recordings, &session_id)).expect("read");
    let kinds: Vec<&str> = recorded
        .iter()
        .map(|event| match event {
            SessionEvent::SessionStarted(_) => "started",
            SessionEvent::SessionAccountHandoff(_) => "handoff",
            SessionEvent::UserInput(_) => "input",
            SessionEvent::ToolResult(_) => "result",
            _ => "other",
        })
        .filter(|kind| *kind != "other")
        .collect();
    assert_eq!(
        kinds,
        vec!["started", "handoff", "input", "result"],
        "written once at start, ahead of the content"
    );
    assert_eq!(
        ah_rest_api_contract::replay_account_handoff(&recorded),
        Some(ah_rest_api_contract::SwitchOsAccountHandoff::default()),
        "the empty handoff: no account, unrestricted, no exposure"
    );

    let held = store.get_session_events(&session_id).await.unwrap().len() as u64;
    let provisioner = RecordingProvisioner::fresh(true);
    let outcome = orchestrator(
        &db,
        &store,
        Arc::new(AllowAllSwitchOsPolicy),
        provisioner.clone(),
    )
    .handle_switch_os(SwitchOsRequest {
        session_id: session_id.clone(),
        source_executor: None,
        target_os: OperatingSystem::Windows,
        pinned_executor: None,
        flushed_seq: held,
        fenced_snapshot_id: None,
        allow_account_switch: false,
        account_handoff: None,
    })
    .await
    .expect("an account-less session migrates");
    assert_eq!(outcome.target_account, None, "no account to bind");
    assert_eq!(provisioner.provisioned().await.len(), 1);
}
