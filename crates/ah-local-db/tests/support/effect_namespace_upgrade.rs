// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Upgrade tests use isolated databases and the original migration's schema.
use super::*;
use sha2::{Digest, Sha256};
use sqlx::ConnectOptions;
use std::str::FromStr;

fn legacy_key(root: &str, label: &str) -> String {
    let digest = Sha256::digest(format!(
        "agent-harbor/session-supervision/v1\0{root}\0{label}"
    ));
    format!("ss-{}", &format!("{digest:x}")[..32])
}

async fn insert_legacy_start(
    db: &Database,
    launch: &NewSessionObligation,
    version: Option<u64>,
    org_id: &str,
) -> Result<()> {
    let mut tx = db.pool().begin().await?;
    insert_start_in_tx(tx.as_mut(), db.backend(), launch, version, org_id).await?;
    tx.commit().await?;
    Ok(())
}

async fn insert_start_in_tx(
    connection: &mut sqlx::AnyConnection,
    backend: DatabaseBackend,
    launch: &NewSessionObligation,
    version: Option<u64>,
    org_id: &str,
) -> Result<()> {
    // This is deliberately the old writer contract: no new version column.
    let sql = "INSERT INTO session_obligations (obligation_id, org_id, session_id, task_id, branch_id, owner_id, launch_surface_id, desired_progress, observed_execution, profile_generation, execution_epoch, agent_software, integration_kind, agent_version_constraint, capability_revision, native_session_id, launch_capsule_revision, launch_capsule_json, activation_payload_identity, payload_release_authority, payload_pin_state, start_effect_root_id, prerequisite_digest, prerequisite_ready_generation, admitted_at, updated_at, last_event_id) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)";
    let sql = match version {
        Some(version) => {
            sql.replacen(
                "last_event_id)",
                "last_event_id, effect_identity_version)",
                1,
            )
            .strip_suffix(')')
            .expect("insert values suffix")
            .to_string()
                + &format!(", {version})")
        }
        None => sql.to_string(),
    };
    let sql = ah_local_db::dialect::portable_conn(connection, &sql);
    // Default UUID is written literally with the backend's inferred column type.
    let sql = if backend == DatabaseBackend::Postgres {
        sql.replacen("$2", "$2::uuid", 1)
    } else {
        sql
    };
    sqlx::query(&sql)
        .bind(&launch.obligation_id)
        .bind(org_id)
        .bind(&launch.session_id)
        .bind(&launch.task_id)
        .bind(&launch.branch_id)
        .bind(&launch.owner_id)
        .bind(&launch.launch_surface_id)
        .bind("progressing")
        .bind("absent")
        .bind(launch.profile_generation as i64)
        .bind(launch.state.current_execution_epoch() as i64)
        .bind(
            serde_json::to_value(launch.agent_software)?
                .as_str()
                .context("legacy agent software tag")?
                .to_owned(),
        )
        .bind(&launch.integration_kind)
        .bind(&launch.agent_version_constraint)
        .bind(&launch.capability_revision)
        .bind(&launch.native_identities.native_session_id)
        .bind(&launch.launch_capsule.revision)
        .bind(serde_json::to_string(&launch.launch_capsule)?)
        .bind(serde_json::to_string(
            &launch.launch_capsule.activation_payloads,
        )?)
        .bind("legacy-private-release-authority")
        .bind("unpinned")
        .bind(&launch.start_effect_root_id)
        .bind(launch.prerequisite.as_ref().map(|p| &p.command_digest))
        .bind(launch.prerequisite.as_ref().map(|p| p.ready_generation as i64))
        .bind("2026-09-01T00:00:00.000Z")
        .bind("2026-09-01T00:00:00.000Z")
        .bind(&launch.last_event_id)
        .execute(connection)
        .await?;
    Ok(())
}

async fn raw(db: &Database, sql: &str) -> Result<()> {
    sqlx::raw_sql(sql).execute(db.pool()).await?;
    Ok(())
}

/// Seed the exact original-schema operation/assignment/resource write set for
/// a valid Preflight transition, not an orphan operation impossible to admit.
async fn insert_legacy_continuation(db: &Database) -> Result<ContinuationAdmission> {
    let source = unique("legacy-continuation-source");
    let launch = admission(
        &source,
        nonterminal_state(
            &source,
            1,
            DesiredProgress::Progressing,
            ObservedExecution::Absent,
        ),
    );
    insert_legacy_start(db, &launch, None, DEFAULT_TENANT_ID).await?;
    let root = unique("legacy-continuation");
    let operation_id = legacy_key(&root, "operation");
    let assignment_id = legacy_key(&root, "target-assignment");
    let resource_id = legacy_key(&root, "resource-0");
    let branch_id = legacy_key(&root, "branch");
    let mut operation = SessionContinuationOperation::new(
        operation_id.clone(),
        &source,
        1,
        ContinuationOperationKind::ProfileTransition,
        initiator(&source),
        profile(ExecutorSelector::Specific("executor-b".to_string())),
    )?;
    operation.transition_to(
        ContinuationOperationState::Preflight,
        ContinuationOperationEvidence {
            resolved_target_executor_id: Some("executor-b".to_string()),
            target_assignment_intent_id: Some(assignment_id.clone()),
            target_resource_intent_ids: vec![resource_id.clone()],
            ..Default::default()
        },
    )?;
    let assignment = ExecutorSessionAssignment::new(
        &assignment_id,
        &source,
        "executor-b",
        4,
        2,
        vec![resource_id.clone()],
    )?;
    let plan = ResourceIntentPlan {
        branch_id: branch_id.clone(),
        provider: ResourceProvider::Devcontainer,
        resource_kind: "target-runtime".to_string(),
        planned_name: resource_id.clone(),
        idempotency_token: resource_id.clone(),
    };
    let org_bind = if db.backend() == DatabaseBackend::Postgres {
        "?::uuid"
    } else {
        "?"
    };
    let mut tx = db.pool().begin().await?;
    let sql = ah_local_db::dialect::portable_conn(
        tx.as_mut(),
        &format!(
            "INSERT INTO session_continuation_operations (operation_id, org_id, source_session_id, source_execution_epoch, operation_kind, operation_state, initiator_json, target_profile_generation, target_profile_json, resolved_target_executor_id, operation_json, root_idempotency_key, created_at, updated_at) VALUES (?, {org_bind}, ?, 1, 'profile_transition', 'preflight', ?, 4, ?, 'executor-b', ?, ?, 'old', 'old')"
        ),
    );
    sqlx::query(&sql)
        .bind(&operation_id)
        .bind(DEFAULT_TENANT_ID)
        .bind(&source)
        .bind(serde_json::to_string(operation.initiator())?)
        .bind(serde_json::to_string(operation.target_profile())?)
        .bind(serde_json::to_string(&operation)?)
        .bind(&root)
        .execute(&mut *tx)
        .await?;
    let sql = ah_local_db::dialect::portable_conn(
        tx.as_mut(),
        &format!(
            "INSERT INTO executor_session_assignments (assignment_id, org_id, operation_id, session_id, executor_id, profile_generation, execution_epoch, assignment_state, resource_intent_ids_json, resources_confirmed_absent, assignment_json, created_at, updated_at, revision) VALUES (?, {org_bind}, ?, ?, 'executor-b', 4, 2, 'intent_committed', ?, ?, ?, 'old', 'old', 0)"
        ),
    );
    sqlx::query(&sql)
        .bind(&assignment_id)
        .bind(DEFAULT_TENANT_ID)
        .bind(&operation_id)
        .bind(&source)
        .bind(serde_json::to_string(assignment.resource_intent_ids())?)
        .bind(false)
        .bind(serde_json::to_string(&assignment)?)
        .execute(&mut *tx)
        .await?;
    let sql = ah_local_db::dialect::portable_conn(
        tx.as_mut(),
        "INSERT INTO resource_branches (id, created_at, last_seen) VALUES (?, 'old', 'old')",
    );
    sqlx::query(&sql).bind(&branch_id).execute(&mut *tx).await?;
    let sql = ah_local_db::dialect::portable_conn(
        tx.as_mut(),
        &format!(
            "INSERT INTO resource_intents (id, branch_id, provider, resource_kind, planned_name, idempotency_token, state, resource_identity, created_at, last_seen, owner_org_id) VALUES (?, ?, 'devcontainer', 'target-runtime', ?, ?, 'creating', NULL, 'old', 'old', {org_bind})"
        ),
    );
    sqlx::query(&sql)
        .bind(&resource_id)
        .bind(&branch_id)
        .bind(&plan.planned_name)
        .bind(&resource_id)
        .bind(DEFAULT_TENANT_ID)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(ContinuationAdmission {
        operation,
        approval: None,
        target_profile_generation: 4,
        root_idempotency_key: root,
        target_assignment: Some(assignment),
        target_resource_plans: vec![plan],
        fork: None,
    })
}

async fn catalog(db: &Database) -> Result<Vec<String>> {
    let sql = if db.backend() == DatabaseBackend::Sqlite {
        "SELECT type || ':' || name || ':' || COALESCE(sql, '') FROM sqlite_master ORDER BY 1"
    } else {
        "SELECT definition FROM (SELECT 'column:' || table_name || ':' || column_name || ':' || data_type || ':' || COALESCE(column_default,'') || ':' || is_nullable AS definition FROM information_schema.columns WHERE table_schema='public' UNION ALL SELECT 'constraint:' || conrelid::regclass::text || ':' || conname || ':' || pg_get_constraintdef(oid) FROM pg_constraint WHERE connamespace='public'::regnamespace UNION ALL SELECT 'trigger:' || tgrelid::regclass::text || ':' || tgname || ':' || pg_get_triggerdef(oid) FROM pg_trigger WHERE NOT tgisinternal AND tgrelid IN (SELECT oid FROM pg_class WHERE relnamespace='public'::regnamespace)) definitions ORDER BY definition"
    };
    Ok(sqlx::query_scalar(sql).fetch_all(db.pool()).await?)
}

const PG_NAMESPACE_DOWN: &str =
    include_str!("../../migrations/postgres/20260918000002_namespace_session_effects.down.sql");
const PG_NAMESPACE_UP: &str =
    include_str!("../../migrations/postgres/20260918000002_namespace_session_effects.up.sql");

async fn reject_namespace_catalog_drift(db: &Database, pg_url: &str) -> Result<()> {
    // ALTER TYPE cannot retain an UPDATE OF dependency. Recreate the exact
    // trigger before authenticating the changed type, so missing trigger
    // protection is never the oracle for this isolated catalog-drift fixture.
    let with_type_change = |ddl: &str| {
        format!(
            "DROP TRIGGER trg_session_continuation_operations_effect_version_immutable ON session_continuation_operations; {ddl}; CREATE TRIGGER trg_session_continuation_operations_effect_version_immutable BEFORE UPDATE OF effect_identity_version, root_idempotency_key ON session_continuation_operations FOR EACH ROW EXECUTE FUNCTION reject_session_effect_version_change()"
        )
    };
    let type_mutation = with_type_change(
        "ALTER TABLE session_continuation_operations ALTER COLUMN effect_identity_version TYPE NUMERIC",
    );
    let type_restore = with_type_change(
        "ALTER TABLE session_continuation_operations ALTER COLUMN effect_identity_version TYPE BIGINT; ALTER TABLE session_continuation_operations ALTER COLUMN effect_identity_version SET DEFAULT 1; ALTER TABLE session_continuation_operations DROP CONSTRAINT session_continuation_operations_effect_identity_version_check; ALTER TABLE session_continuation_operations ADD CONSTRAINT session_continuation_operations_effect_identity_version_check CHECK (effect_identity_version > 0)",
    );
    for (mutation, restore) in [
        (
            "ALTER TABLE session_obligations ALTER COLUMN effect_identity_version SET DEFAULT 2",
            "ALTER TABLE session_obligations ALTER COLUMN effect_identity_version SET DEFAULT 1",
        ),
        (type_mutation.as_str(), type_restore.as_str()),
        (
            "ALTER TABLE session_recovery_attempts RENAME COLUMN effect_identity_version TO forged_effect_version",
            "ALTER TABLE session_recovery_attempts RENAME COLUMN forged_effect_version TO effect_identity_version",
        ),
    ] {
        raw(db, mutation).await?;
        let error = match Database::open_postgres(pg_url, &PostgresConfig::default()).await {
            Ok(unexpected) => {
                unexpected.pool().close().await;
                anyhow::bail!("hostile namespace catalog was accepted: {mutation}");
            }
            Err(error) => error,
        };
        assert!(
            error.to_string().contains("hosted current-additive catalog"),
            "unexpected refusal: {error}"
        );
        raw(db, restore).await?;
        let accepted = Database::open_postgres(pg_url, &PostgresConfig::default()).await?;
        accepted.pool().close().await;
    }
    // Re-add the two recovery columns in reversed visible order, with every
    // original name/type/default/trigger intact. Dense physical-hole handling
    // must not normalize an actual visible-order change.
    let version = "ALTER TABLE session_recovery_attempts ADD COLUMN IF NOT EXISTS effect_identity_version BIGINT NOT NULL DEFAULT 1 CHECK (effect_identity_version > 0);";
    let provider =
        "ALTER TABLE session_recovery_attempts ADD COLUMN IF NOT EXISTS provider_effect_id TEXT;";
    let newline = if PG_NAMESPACE_UP.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let ordered = format!("{version}{newline}{provider}");
    let reversed = PG_NAMESPACE_UP.replace(&ordered, &format!("{provider}{newline}{version}"));
    assert_ne!(
        reversed, PG_NAMESPACE_UP,
        "fixture must reverse the actual migration declarations"
    );
    let mut tx = db.pool().begin().await?;
    sqlx::raw_sql(PG_NAMESPACE_DOWN).execute(&mut *tx).await?;
    sqlx::raw_sql(&reversed).execute(&mut *tx).await?;
    tx.commit().await?;
    let error = match Database::open_postgres(pg_url, &PostgresConfig::default()).await {
        Ok(unexpected) => {
            unexpected.pool().close().await;
            anyhow::bail!("visible namespace column reordering was accepted");
        }
        Err(error) => error,
    };
    assert!(error.to_string().contains("hosted current-additive catalog"));
    let mut tx = db.pool().begin().await?;
    sqlx::raw_sql(PG_NAMESPACE_DOWN).execute(&mut *tx).await?;
    sqlx::raw_sql(PG_NAMESPACE_UP).execute(&mut *tx).await?;
    tx.commit().await?;
    let accepted = Database::open_postgres(pg_url, &PostgresConfig::default()).await?;
    accepted.pool().close().await;
    Ok(())
}

/// A migration advisory lock does not exclude ordinary writers. Hold a real
/// v2 insert uncommitted, observe the down migration waiting on its table lock,
/// then commit and require refusal (not a drop based on an earlier snapshot).
async fn concurrent_pg_downgrade(db: &Database) -> Result<()> {
    let session = unique("concurrent-v2-downgrade");
    let launch = admission(
        &session,
        nonterminal_state(
            &session,
            0,
            DesiredProgress::Progressing,
            ObservedExecution::Absent,
        ),
    );
    let before = catalog(db).await?;
    let mut writer = db.pool().begin().await?;
    insert_start_in_tx(
        writer.as_mut(),
        DatabaseBackend::Postgres,
        &launch,
        Some(2),
        DEFAULT_TENANT_ID,
    )
    .await?;
    let pool = db.pool().clone();
    let (pid_sender, pid_receiver) = tokio::sync::oneshot::channel();
    // Join two actual connections locally: raw_sql's executor future is not
    // Send on SQLx Any, and database concurrency does not require a spawned task.
    let downgrade = async move {
        let mut tx = pool.begin().await?;
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *tx).await?;
        pid_sender.send(pid).map_err(|_| anyhow::anyhow!("downgrade observer lost"))?;
        let result = sqlx::raw_sql(PG_NAMESPACE_DOWN).execute(&mut *tx).await;
        tx.rollback().await?;
        Ok::<_, anyhow::Error>(result)
    };
    let observe_and_commit = async {
        let pid = pid_receiver.await?;
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let waiting: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_locks WHERE pid=$1 AND relation='session_obligations'::regclass AND mode='AccessExclusiveLock' AND NOT granted").bind(pid).fetch_one(db.pool()).await?;
                if waiting == 1 { break Ok::<_, anyhow::Error>(()); }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }).await.context("observe downgrade/writer serialization")??;
        writer.commit().await?;
        Ok::<_, anyhow::Error>(())
    };
    let (downgrade, observed) = tokio::join!(downgrade, observe_and_commit);
    observed?;
    let error = downgrade?.expect_err("committed v2 admission must block downgrade");
    anyhow::ensure!(
        error
            .to_string()
            .contains("cannot downgrade persisted versioned session effects")
    );
    assert_eq!(catalog(db).await?, before);
    let store = SessionObligationStore::new(db.pool(), &TenantContext::default());
    assert_eq!(
        store
            .get(&session)
            .await?
            .context("concurrent admission preserved")?
            .effect_identity_version,
        2
    );
    Ok(())
}

/// An actual non-bypass owner can perform DDL but cannot see FORCE-RLS rows.
/// The down guard must error on that filtered view, without changing policy or
/// leaking its transaction-local row_security setting back to the connection.
async fn forced_rls_owner_downgrade(db: &Database, pg_url: &str, role: &str) -> Result<()> {
    let tables = [
        "session_obligations",
        "session_continuation_operations",
        "session_recovery_attempts",
    ];
    let owner: String =
        sqlx::query_scalar("SELECT current_user::text").fetch_one(db.pool()).await?;
    raw(db, &format!("CREATE ROLE {role} LOGIN NOSUPERUSER NOBYPASSRLS PASSWORD 'isolated-effects-fixture'; GRANT USAGE, CREATE ON SCHEMA public TO {role}")).await?;
    for table in tables {
        raw(db, &format!("ALTER TABLE {table} OWNER TO {role}; ALTER TABLE {table} ENABLE ROW LEVEL SECURITY; ALTER TABLE {table} FORCE ROW LEVEL SECURITY; CREATE POLICY namespace_downgrade_deny ON {table} USING (false) WITH CHECK (false)")).await?;
    }
    raw(
        db,
        &format!("ALTER FUNCTION reject_session_effect_version_change() OWNER TO {role}"),
    )
    .await?;
    let before = catalog(db).await?;
    let url = sqlx::postgres::PgConnectOptions::from_str(pg_url)?
        .username(role)
        .password("isolated-effects-fixture")
        .to_url_lossy()
        .to_string();
    let restricted = sqlx::any::AnyPoolOptions::new().max_connections(1).connect(&url).await?;
    let posture: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_roles WHERE rolname=current_user AND NOT rolsuper AND NOT rolbypassrls").fetch_one(&restricted).await?;
    assert_eq!(posture, 1);
    let owns: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_class WHERE relowner=current_user::regrole AND relname IN ('session_obligations','session_continuation_operations','session_recovery_attempts') AND relrowsecurity AND relforcerowsecurity").fetch_one(&restricted).await?;
    assert_eq!(owns, 3);
    let visible: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM session_obligations WHERE effect_identity_version=2",
    )
    .fetch_one(&restricted)
    .await?;
    let actual: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM session_obligations WHERE effect_identity_version=2",
    )
    .fetch_one(db.pool())
    .await?;
    assert_eq!(visible, 0);
    assert!(actual > 0);
    let mut connection = restricted.acquire().await?;
    let original: String =
        sqlx::query_scalar("SHOW row_security").fetch_one(&mut *connection).await?;
    assert_eq!(original, "on");
    let mut tx = sqlx::Connection::begin(&mut *connection).await?;
    let error = sqlx::raw_sql(PG_NAMESPACE_DOWN)
        .execute(&mut *tx)
        .await
        .expect_err("RLS-filtered downgrade must refuse");
    assert!(
        error.to_string().contains("row-level security"),
        "unexpected refusal: {error}"
    );
    tx.rollback().await?;
    let restored: String =
        sqlx::query_scalar("SHOW row_security").fetch_one(&mut *connection).await?;
    assert_eq!(restored, original);
    assert_eq!(catalog(db).await?, before);
    let preserved: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM session_obligations WHERE effect_identity_version=2",
    )
    .fetch_one(db.pool())
    .await?;
    assert_eq!(preserved, actual);
    drop(connection);
    restricted.close().await;
    // Restore the isolated fixture before the final owned-database cleanup.
    // Quote the actual server-provided owner identifier, not an assumed login.
    let owner = owner.replace('"', "\"\"");
    for table in tables {
        raw(db, &format!("DROP POLICY namespace_downgrade_deny ON {table}; ALTER TABLE {table} NO FORCE ROW LEVEL SECURITY; ALTER TABLE {table} DISABLE ROW LEVEL SECURITY; ALTER TABLE {table} OWNER TO \"{owner}\"")).await?;
    }
    raw(
        db,
        &format!("ALTER FUNCTION reject_session_effect_version_change() OWNER TO \"{owner}\""),
    )
    .await?;
    raw(
        db,
        &format!("REVOKE ALL ON SCHEMA public FROM {role}; DROP ROLE {role}"),
    )
    .await?;
    Ok(())
}

/// Upgrade an actual old catalog with unresolved consumed/unconsumed fences,
/// then reopen the connection pool and reconcile using the persisted identities.
#[tokio::test]
async fn test_session_supervision_effect_namespace_upgrade_preserves_legacy_effects() -> Result<()>
{
    let log =
        TestLog::new("test_session_supervision_effect_namespace_upgrade_preserves_legacy_effects");
    let result: Result<()> = async {
        let directory = tempfile::tempdir()?;
        let sqlite_path = directory.path().join("effects-upgrade.sqlite");
        let sqlite = Database::open_sqlite_path(&sqlite_path, &PoolConfig::default()).await?;
        let admin_url = std::env::var("DATABASE_URL").context("real PostgreSQL required")?;
        let admin = sqlx::any::AnyPoolOptions::new().max_connections(1).connect(&admin_url).await?;
        let database_name = format!("effects_{}", uuid::Uuid::new_v4().simple());
        sqlx::raw_sql(&format!("CREATE DATABASE {database_name}")).execute(&admin).await?;
        let pg_url = sqlx::postgres::PgConnectOptions::from_str(&admin_url)?.database(&database_name).to_url_lossy().to_string();
        let pg = Database::open_postgres(&pg_url, &PostgresConfig::default()).await?;
        for (backend, db) in [("sqlite", sqlite), ("postgres", pg)] {
            let migrator = if backend == "postgres" { sqlx::migrate!("./migrations/postgres") } else { sqlx::migrate!("./migrations") };
            migrator.undo(db.pool(), 20260903000001).await?;
            let mut launches = Vec::new();
            for (launching, consumed) in [(false, false), (false, true), (true, false), (true, true)] {
                let session = unique("legacy-unresolved");
                let launch = admission(&session, nonterminal_state(&session, 1, DesiredProgress::Progressing, ObservedExecution::Absent));
                insert_legacy_start(&db, &launch, None, DEFAULT_TENANT_ID).await?;
                let prefix = if launching { "launch" } else { "allocation" };
                let phase = if launching { "launching" } else { "allocating" };
                let consumed_sql = if consumed { "'2026-09-01T00:00:00.000Z'" } else { "NULL" };
                // The unique fixture ID is generated locally, never external input.
                raw(&db, &format!("UPDATE session_obligations SET start_phase = '{phase}', {prefix}_fence_nonce = 'legacy-{session}', {prefix}_fence_epoch = 1, {prefix}_fence_consumed_at = {consumed_sql}, execution_id = 'execution-{session}', executor_id = 'executor-a' WHERE session_id = '{session}'")).await?;
                launches.push((launch, launching, consumed));
            }
            let recovery_session = unique("legacy-recovery");
            let recovery_launch = admission(&recovery_session, nonterminal_state(&recovery_session, 0, DesiredProgress::Progressing, ObservedExecution::Absent));
            insert_legacy_start(&db, &recovery_launch, None, DEFAULT_TENANT_ID).await?;
            let recovery_root = unique("legacy-provider-key");
            let recovery_id = legacy_key(&recovery_root, "recovery-attempt");
            raw(&db, &format!("INSERT INTO session_recovery_attempts (recovery_attempt_id, org_id, session_id, execution_epoch, attempt_number, cause, state, effect_idempotency_key, instruction_id, created_at, updated_at) VALUES ('{recovery_id}', '{DEFAULT_TENANT_ID}', '{recovery_session}', 1, 1, 'agent_crash', 'planned', '{recovery_root}', 'resume', 'old', 'old')")).await?;

            let request = insert_legacy_continuation(&db).await?;
            let continuation_root = request.root_idempotency_key.clone();
            let operation_id = request.operation.operation_id().to_string();
            // Apply the additive migration to genuinely pre-versioned rows.
            migrator.run(db.pool()).await?;
            db.pool().close().await;
            let reopened = if backend == "postgres" { Database::open_postgres(&pg_url, &PostgresConfig::default()).await? } else { Database::open_sqlite_path(&sqlite_path, &PoolConfig::default()).await? };
            let store = SessionObligationStore::new(reopened.pool(), &TenantContext::default());
            for (launch, launching, consumed) in &launches {
                let row = store.get(&launch.session_id).await?.context("legacy row")?;
                assert_eq!(row.effect_identity_version, 1);
                if *launching {
                    let fence = row.launch_fence.context("legacy launch fence")?;
                    assert_eq!(fence.spawn_effect_id(), legacy_key(&launch.start_effect_root_id, "spawn"));
                    assert_eq!(fence.is_consumed(), *consumed);
                    assert_eq!(fence.nonce(), format!("legacy-{}", launch.session_id));
                    let consumed_now = store.consume_launch_fence(launch, &fence).await;
                    assert_eq!(consumed_now.is_ok(), !consumed);
                } else {
                    let fence = row.allocation_fence.context("legacy allocation fence")?;
                    assert_eq!(fence.allocation_effect_id(), legacy_key(&launch.start_effect_root_id, "allocate"));
                    assert_eq!(fence.is_consumed(), *consumed);
                    assert_eq!(fence.nonce(), format!("legacy-{}", launch.session_id));
                    let consumed_now = store.consume_allocation_fence(launch, &fence).await;
                    assert_eq!(consumed_now.is_ok(), !consumed);
                }
            }
            let authority = store.claim_recovery(&recovery_session, 0, "upgraded-owner", 60, RecoveryCause::AgentCrash).await?.authority.context("claim")?;
            let attempt = store.record_recovery_attempt(&recovery_session, &authority, RecoveryCause::AgentCrash, &recovery_root, Some("resume")).await?;
            assert_eq!(attempt.recovery_attempt_id, recovery_id);
            assert_eq!(attempt.provider_effect_id, recovery_root);
            assert_eq!(attempt.effect_identity_version, 1);
            let ids = store.continuation_effect_ids(&continuation_root, 1).await?;
            assert_eq!(ids.operation_id, operation_id);
            let replay = store.admit_continuation(&request).await?;
            assert!(replay.replayed);
            assert_eq!(replay.effect_ids, ids);
            assert_eq!(replay.assignment_ids, vec![ids.target_assignment_id.clone()]);
            assert_eq!(replay.resource_intent_ids, ids.resource_intent_ids);
            assert_eq!(store.get_assignment(&ids.target_assignment_id).await?, request.target_assignment);
            let mut changed = request.clone();
            changed.target_profile_generation += 1;
            assert!(store.admit_continuation(&changed).await.is_err());
            let mut changed = request.clone();
            changed.target_resource_plans[0].planned_name.push_str("-changed");
            assert!(store.admit_continuation(&changed).await.is_err());
            // A v1-only down/up does not change those same unresolved identities.
            migrator.undo(reopened.pool(), 20260903000001).await?;
            migrator.run(reopened.pool()).await?;
            reopened.pool().close().await;
            let reopened = if backend == "postgres" { Database::open_postgres(&pg_url, &PostgresConfig::default()).await? } else { Database::open_sqlite_path(&sqlite_path, &PoolConfig::default()).await? };
            let store = SessionObligationStore::new(reopened.pool(), &TenantContext::default());
            assert_eq!(store.continuation_effect_ids(&continuation_root, 1).await?, ids);
            assert!(store.admit_continuation(&request).await?.replayed);
            if backend == "postgres" { reject_namespace_catalog_drift(&reopened, &pg_url).await?; }
            assert!(store.admit_continuation(&request).await?.replayed);
            if backend == "postgres" { concurrent_pg_downgrade(&reopened).await?; }
            let new_session = unique("v2-downgrade-blocker");
            store.admit_start(&admission(&new_session, nonterminal_state(&new_session, 0, DesiredProgress::Progressing, ObservedExecution::Absent))).await?;
            let before = store.get(&new_session).await?.context("v2 row")?;
            let catalog_before = catalog(&reopened).await?;
            assert!(migrator.undo(reopened.pool(), 20260903000001).await.is_err());
            assert_eq!(catalog(&reopened).await?, catalog_before, "refused downgrade must leave the entire table/constraint/trigger catalog unchanged");
            assert_eq!(store.get(&new_session).await?.context("v2 preserved")?, before);
            assert_eq!(store.continuation_effect_ids(&continuation_root, 1).await?, ids);
            // Both identity fields are immutable; a provider key cannot be swapped.
            assert!(raw(&reopened, &format!("UPDATE session_recovery_attempts SET provider_effect_id='forged' WHERE recovery_attempt_id='{recovery_id}'")).await.is_err());
            assert!(raw(&reopened, &format!("UPDATE session_obligations SET effect_identity_version=1 WHERE session_id='{new_session}'")).await.is_err());
            // A future-version old writer is not permission to guess a derivation.
            let unknown_session = unique("unknown-version");
            let unknown_launch = admission(&unknown_session, nonterminal_state(&unknown_session, 0, DesiredProgress::Progressing, ObservedExecution::Absent));
            // Model a future writer without disabling any immutable guard.
            insert_legacy_start(&reopened, &unknown_launch, Some(99), DEFAULT_TENANT_ID).await?;
            assert!(store.get(&unknown_session).await.unwrap_err().to_string().contains("unsupported session effect identity version"));
            if backend == "postgres" {
                forced_rls_owner_downgrade(&reopened, &pg_url, &format!("effects_owner_{}", uuid::Uuid::new_v4().simple())).await?;
            }
            reopened.pool().close().await;
            log.record(format!("{backend}: actual old-catalog upgrade, reopened fences, old provider replay, full-binding continuation retry, down/up and v2 downgrade refusal verified"));
        }
        sqlx::raw_sql(&format!("DROP DATABASE {database_name} WITH (FORCE)")).execute(&admin).await?;
        admin.close().await;
        Ok(())
    }.await;
    result.with_context(|| log.hint())
}

#[tokio::test]
async fn test_session_supervision_effect_namespace_reopens_sqlite_legacy_tenant_aliases()
-> Result<()> {
    let log = TestLog::new(
        "test_session_supervision_effect_namespace_reopens_sqlite_legacy_tenant_aliases",
    );
    let result: Result<()> = async {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("legacy-alias.sqlite");
        for syntax in 0..4 {
            // Always include an alpha nibble: uppercase must be a distinct
            // alias even if every other random UUID digit is numeric.
            let mut bytes = *uuid::Uuid::new_v4().as_bytes();
            bytes[0] = (bytes[0] & 0x0f) | 0xa0;
            let uuid = uuid::Uuid::from_bytes(bytes);
            let canonical = uuid.to_string();
            let spelling = match syntax { 0 => canonical.to_uppercase(), 1 => uuid.simple().to_string(), 2 => uuid.braced().to_string(), _ => uuid.urn().to_string() };
            assert_ne!(spelling, canonical, "fixture requires a distinct UUID spelling");
            let tenant = TenantContext::new(ah_local_db::TenantId::new(&canonical)?);
            let db = Database::open_sqlite_path(&path, &PoolConfig::default()).await?;
            sqlx::query("INSERT INTO orgs (id, name, slug) VALUES (?, ?, ?)").bind(&spelling).bind(&canonical).bind(&canonical).execute(db.pool()).await?;
            // No supervision rows exist yet: the org FK still determines the
            // exact stored spelling for a first start and its resource writes.
            let first_store = SessionObligationStore::new(db.pool(), &tenant);
            let first_parent = unique("first-alias-parent");
            first_store.admit_start(&admission(&first_parent, nonterminal_state(&first_parent, 1, DesiredProgress::Progressing, ObservedExecution::Absent))).await?;
            let first_root = unique("first-alias-fork");
            let (first_ids, first_operation) = fork_operation_with_tenant(&tenant, &first_root, &first_parent, ExecutorSelector::Specific("executor-b".to_string()), "executor-b")?;
            let first_request = fork_admission(&first_root, &first_ids, first_operation.clone(), exact_fork_child(&first_ids, &first_operation), "executor-b")?;
            assert!(!first_store.admit_continuation(&first_request).await?.replayed);
            assert!(first_store.admit_continuation(&first_request).await?.replayed);
            assert_eq!(first_store.get(&first_parent).await?.context("first alias start")?.org_id, spelling);
            let first_resource_org: String = sqlx::query_scalar("SELECT owner_org_id FROM resource_intents WHERE id=?").bind(&first_ids.resource_intent_ids[0]).fetch_one(db.pool()).await?;
            assert_eq!(first_resource_org, spelling);
            let parent = unique("legacy-alias-parent");
            let launch = admission(&parent, nonterminal_state(&parent, 1, DesiredProgress::Progressing, ObservedExecution::Absent));
            insert_legacy_start(&db, &launch, None, &spelling).await?;
            db.pool().close().await;
            let reopened = Database::open_sqlite_path(&path, &PoolConfig::default()).await?;
            let store = SessionObligationStore::new(reopened.pool(), &tenant);
            assert_eq!(store.get(&parent).await?.context("reopened alias row")?.org_id, spelling);
            let root = unique("legacy-alias-fork");
            let (ids, operation) = fork_operation_with_tenant(&tenant, &root, &parent, ExecutorSelector::Specific("executor-b".to_string()), "executor-b")?;
            let request = fork_admission(&root, &ids, operation.clone(), exact_fork_child(&ids, &operation), "executor-b")?;
            assert!(!store.admit_continuation(&request).await?.replayed);
            assert!(store.admit_continuation(&request).await?.replayed);
            assert_eq!(store.get(&ids.child_session_id).await?.context("child")?.org_id, spelling);
            let assignment_org: String = sqlx::query_scalar("SELECT org_id FROM executor_session_assignments WHERE assignment_id = ?").bind(&ids.target_assignment_id).fetch_one(reopened.pool()).await?;
            let resource_org: String = sqlx::query_scalar("SELECT owner_org_id FROM resource_intents WHERE id = ?").bind(&ids.resource_intent_ids[0]).fetch_one(reopened.pool()).await?;
            assert_eq!(assignment_org, spelling);
            assert_eq!(resource_org, spelling);
            let conflict = unique("conflicting-alias");
            insert_legacy_start(&reopened, &admission(&conflict, nonterminal_state(&conflict, 0, DesiredProgress::Progressing, ObservedExecution::Absent)), None, &canonical).await?;
            assert!(store.get(&parent).await.unwrap_err().to_string().contains("conflicting"));
            assert!(store.admit_continuation(&request).await.unwrap_err().to_string().contains("conflicting"));
            reopened.pool().close().await;
            log.record(format!("syntax {syntax}: old spelling survived reopen and child/assignment/resource replay; conflicting aliases refused"));
        }
        Ok(())
    }.await;
    result.with_context(|| log.hint())
}
