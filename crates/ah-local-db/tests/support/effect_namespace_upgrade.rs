// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Legacy-row compatibility: rows written by the original session-supervision
//! writer contract (no `effect_identity_version` column value, arbitrary org-id
//! spellings) must stay readable and replayable through the current store.
use super::*;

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
