// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Real-database regressions for tenant/session effect namespaces and upgrades.
use super::*;
use std::collections::BTreeSet;

async fn tenant(db: &Database, backend: &str) -> Result<TenantContext> {
    let id = uuid::Uuid::new_v4().to_string();
    let sql = if backend == "postgres" {
        "INSERT INTO orgs (id, name, slug) VALUES ($1::uuid, $2, $3)"
    } else {
        "INSERT INTO orgs (id, name, slug) VALUES (?, ?, ?)"
    };
    sqlx::query(sql).bind(&id).bind(&id).bind(&id).execute(db.pool()).await?;
    Ok(TenantContext::new(ah_local_db::TenantId::new(id)?))
}

struct CaptureStart {
    session: String,
    keys: Vec<String>,
}

/// A competing SQLite WAL writer must delay admission, not make the newly
/// added v1/v2 lookup turn into a SQLITE_BUSY_SNAPSHOT read-to-write upgrade.
#[tokio::test]
async fn test_session_supervision_effect_namespace_concurrent_sqlite_wal_replay() -> Result<()> {
    let log =
        TestLog::new("test_session_supervision_effect_namespace_concurrent_sqlite_wal_replay");
    let result: Result<()> = async {
        let directory = tempfile::tempdir()?;
        let db = Database::open_sqlite_path(&directory.path().join("namespace-wal.sqlite"), &PoolConfig::default()).await?;
        let mode: String = sqlx::query_scalar("PRAGMA journal_mode").fetch_one(db.pool()).await?;
        assert_eq!(mode.to_lowercase(), "wal");
        // Finish opening three physical connections before the lock schedule;
        // connection setup latency must not masquerade as serialization.
        let mut connections = Vec::new();
        for _ in 0..3 { connections.push(db.pool().acquire().await?); }
        drop(connections);
        let store = SessionObligationStore::new(db.pool(), &TenantContext::default());
        let parent = unique("wal-parent");
        store.admit_start(&admission(&parent, nonterminal_state(&parent, 1, DesiredProgress::Progressing, ObservedExecution::Absent))).await?;
        let root = unique("wal-fork");
        let (ids, operation) = fork_operation_with_provenance(&root, &parent, ExecutorSelector::Specific("executor-b".to_string()), "executor-b")?;
        let request = fork_admission(&root, &ids, operation.clone(), exact_fork_child(&ids, &operation), "executor-b")?;
        let mut writer = db.pool().begin().await?;
        sqlx::query("UPDATE session_obligations SET updated_at=updated_at WHERE session_id=?").bind(&parent).execute(&mut *writer).await?;
        // Each task uses its own actual connection while the third connection
        // retains the WAL writer lock. Neither may return an early BUSY error.
        let barrier = Arc::new(tokio::sync::Barrier::new(3));
        let mut tasks = Vec::new();
        for _ in 0..2 {
            let pool = db.pool().clone();
            let request = request.clone();
            let barrier = Arc::clone(&barrier);
            tasks.push(tokio::spawn(async move {
                let store = SessionObligationStore::new(&pool, &TenantContext::default());
                barrier.wait().await;
                store.admit_continuation(&request).await
            }));
        }
        barrier.wait().await;
        for task in &mut tasks {
            assert!(tokio::time::timeout(std::time::Duration::from_millis(100), task).await.is_err(), "admission must wait for the existing WAL writer, not fail its snapshot upgrade");
        }
        writer.commit().await?;
        let mut replayed = Vec::new();
        for task in tasks {
            let admitted = task.await??;
            assert_eq!(admitted.effect_ids, ids);
            replayed.push(admitted.replayed);
        }
        replayed.sort();
        assert_eq!(replayed, [false, true]);
        assert!(store.admit_continuation(&request).await?.replayed);
        assert_eq!(store.continuation_effect_ids(&root, 1).await?, ids);
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM session_continuation_operations WHERE root_idempotency_key=?").bind(&root).fetch_one(db.pool()).await?;
        assert_eq!(count, 1);
        db.pool().close().await;
        log.record("file-backed WAL: competing writer serialized two real-connection admissions into one insert and one stable replay");
        Ok(())
    }.await;
    result.with_context(|| log.hint())
}

#[async_trait]
impl StartEffects for CaptureStart {
    async fn allocate(&mut self, key: &str) -> ah_local_db::Result<AllocatedStart> {
        self.keys.push(key.to_string());
        Ok(AllocatedStart {
            execution_id: key.to_string(),
            executor_id: "executor-a".to_string(),
            vm_id: None,
            container_id: Some(format!("container:{key}")),
        })
    }

    async fn spawn(
        &mut self,
        key: &str,
        allocation: &AllocatedStart,
        _capsule: &RedactedLaunchCapsule,
    ) -> ah_local_db::Result<ExecutionIdentity> {
        self.keys.push(key.to_string());
        Ok(base_execution_identity(&self.session, allocation))
    }

    async fn acknowledge(
        &mut self,
        key: &str,
        _execution: &ExecutionIdentity,
    ) -> ah_local_db::Result<()> {
        self.keys.push(key.to_string());
        Ok(())
    }
}

fn effect_set(ids: &ContinuationEffectIds) -> BTreeSet<String> {
    [
        ids.operation_id.clone(),
        ids.child_session_id.clone(),
        ids.child_obligation_id.clone(),
        ids.child_start_effect_root_id.clone(),
        ids.branch_intent_id.clone(),
        ids.target_assignment_id.clone(),
    ]
    .into_iter()
    .chain(ids.resource_intent_ids.iter().cloned())
    .collect()
}

/// @spec specs/Public/Agent-Session-Supervision.md#11-security-and-isolation
#[tokio::test]
async fn test_session_supervision_effect_namespaces_isolate_tenants_and_sessions() -> Result<()> {
    let log =
        TestLog::new("test_session_supervision_effect_namespaces_isolate_tenants_and_sessions");
    let result: Result<()> = async {
        for (backend, db) in databases(&log).await? {
            let tenants = [tenant(&db, backend).await?, tenant(&db, backend).await?];
            let stores = tenants.iter().map(|tenant| SessionObligationStore::new(db.pool(), tenant)).collect::<Vec<_>>();
            let root = unique("same-caller-root");
            let activation = TestActivation::new()?;
            let mut all_ids = BTreeSet::new();
            for (index, (tenant, store)) in tenants.iter().zip(&stores).enumerate() {
                let mut parents = Vec::new();
                // Start roots are session-scoped, not merely tenant-scoped.
                for _ in 0..2 {
                    let session = unique("namespaced-parent");
                    let mut launch = activation.bind(admission(&session, nonterminal_state(&session, 1, DesiredProgress::Progressing, ObservedExecution::Absent)));
                    launch.start_effect_root_id = root.clone();
                    let receipt = pin_start_payloads(store, &activation, &launch).await?;
                    let mut effects = CaptureStart { session: session.clone(), keys: Vec::new() };
                    let parent = store.start_managed(&launch, Some(&receipt), &mut effects).await?;
                    assert_eq!(effects.keys.len(), 3);
                    for key in &effects.keys { assert!(all_ids.insert(key.clone()), "start key collided: {key}"); }
                    let mut retry = CaptureStart { session: session.clone(), keys: Vec::new() };
                    assert_eq!(store.start_managed(&launch, Some(&receipt), &mut retry).await?, parent);
                    assert!(retry.keys.is_empty(), "live replay must not allocate/spawn/acknowledge again");
                    assert!(stores[1-index].get(&session).await?.is_none());
                    parents.push(parent);
                }
                let fork_root = format!("fork:{root}");
                let (ids, operation) = fork_operation_with_tenant(tenant, &fork_root, &parents[0].session_id, ExecutorSelector::Specific("executor-b".to_string()), "executor-b")?;
                let request = fork_admission(&fork_root, &ids, operation.clone(), exact_fork_child(&ids, &operation), "executor-b")?;
                let admitted = store.admit_continuation(&request).await?;
                assert!(!admitted.replayed);
                assert_eq!(admitted.effect_ids, ids);
                for key in effect_set(&ids) { assert!(all_ids.insert(key), "fork identity collided across tenants"); }
                let replay = store.admit_continuation(&request).await?;
                assert!(replay.replayed);
                assert_eq!(replay.effect_ids, ids);
                assert_eq!(store.continuation_effect_ids(&fork_root, 1).await?, ids);
                assert!(stores[1-index].get_continuation(&ids.operation_id).await?.is_none());
                assert!(stores[1-index].get_assignment(&ids.target_assignment_id).await?.is_none());
                assert!(stores[1-index].get(&ids.child_session_id).await?.is_none());
                let (changed_ids, changed_operation) = fork_operation_with_tenant(tenant, &fork_root, &parents[1].session_id, ExecutorSelector::Specific("executor-b".to_string()), "executor-b")?;
                let changed = fork_admission(&fork_root, &changed_ids, changed_operation.clone(), exact_fork_child(&changed_ids, &changed_operation), "executor-b")?;
                assert!(store.admit_continuation(&changed).await.is_err(), "same tenant root must retain source binding");
                let transition_root = format!("transition:{root}");
                let transition = same_executor_profile_transition_admission(&transition_root, &parents[1], profile(ExecutorSelector::Current))?;
                let result = store.admit_continuation(&transition).await?;
                for key in effect_set(&result.effect_ids) { assert!(all_ids.insert(key)); }
                assert!(store.admit_continuation(&transition).await?.replayed);
                let mut changed_profile = profile(ExecutorSelector::Current);
                changed_profile.model = "different-model".to_string();
                let changed = same_executor_profile_transition_admission(&transition_root, &parents[1], changed_profile)?;
                assert!(store.admit_continuation(&changed).await.is_err());

                let mut first_attempt = None;
                for second in [false, true] {
                    let session = unique("recovery-namespace");
                    store.admit_start(&admission(&session, nonterminal_state(&session, 0, DesiredProgress::Progressing, ObservedExecution::Absent))).await?;
                    let authority = store.claim_recovery(&session, 0, "namespaced-owner", 60, RecoveryCause::AgentCrash).await?.authority.context("recovery authority")?;
                    let recovery_root = format!("recovery:{root}");
                    let instruction = crash_instruction(&session, authority.recovery_attempt, None);
                    record_crash_evidence(store, &session).await?;
                    let attempt = store.record_recovery_attempt(&session, &authority, RecoveryCause::AgentCrash, &recovery_root, Some(&instruction)).await;
                    if second {
                        assert!(attempt.is_err(), "same tenant recovery root must not bind another session");
                    } else {
                        let attempt = attempt?;
                        assert_ne!(attempt.provider_effect_id, recovery_root);
                        assert_eq!(attempt.effect_idempotency_key, recovery_root);
                        assert!(all_ids.insert(attempt.recovery_attempt_id.clone()));
                        assert!(all_ids.insert(attempt.provider_effect_id.clone()));
                        assert_eq!(store.record_recovery_attempt(&session, &authority, RecoveryCause::AgentCrash, &recovery_root, Some(&instruction)).await?, attempt);
                        let different = crash_instruction(&session, authority.recovery_attempt, Some("a background shell ran `cargo watch`"));
                        assert!(store.record_recovery_attempt(&session, &authority, RecoveryCause::AgentCrash, &recovery_root, Some(&different)).await.is_err());
                        first_attempt = Some(attempt);
                    }
                }
                assert!(first_attempt.is_some());
                // Equivalent UUID spellings address the same SQLite rows too.
                let uppercase = TenantContext::new(ah_local_db::TenantId::new(tenant.org_id().as_str().to_uppercase())?);
                let equivalent = SessionObligationStore::new(db.pool(), &uppercase);
                assert_eq!(equivalent.get(&parents[0].session_id).await?, store.get(&parents[0].session_id).await?);
                assert_eq!(equivalent.continuation_effect_ids(&fork_root, 1).await?, ids);
            }
            log.record(format!("{backend}: {} distinct start, fork, transition, recovery/provider identities; replay/binding/isolation verified", all_ids.len()));
        }
        Ok(())
    }.await;
    result.with_context(|| log.hint())
}

#[tokio::test]
async fn test_session_supervision_effect_namespace_validates_tenant_identity() -> Result<()> {
    let log = TestLog::new("test_session_supervision_effect_namespace_validates_tenant_identity");
    let result: Result<()> = async {
        let canonical = "abcd1234-5678-4321-8765-abcdef123456";
        let a = TenantContext::new(ah_local_db::TenantId::new(canonical)?);
        let b = TenantContext::new(ah_local_db::TenantId::new(canonical.to_uppercase())?);
        assert_eq!(ContinuationEffectIds::derive(&a, "root", 2)?, ContinuationEffectIds::derive(&b, "root", 2)?);
        assert_ne!(ContinuationEffectIds::derive(&a, "root\0operation", 2)?, ContinuationEffectIds::derive(&a, "root", 2)?);
        let malformed: ah_local_db::TenantId = serde_json::from_str("\"not-a-uuid\"")?;
        let malformed = TenantContext::new(malformed);
        assert!(ContinuationEffectIds::derive(&malformed, "root", 2).is_err());
        for (backend, db) in databases(&log).await? {
            let store = SessionObligationStore::new(db.pool(), &malformed);
            let session = unique("invalid-tenant");
            assert!(store.admit_start(&admission(&session, nonterminal_state(&session, 0, DesiredProgress::Progressing, ObservedExecution::Absent))).await.unwrap_err().to_string().contains("tenant UUID"));
            assert!(store.get(&session).await.is_err());
            let valid = SessionObligationStore::new(db.pool(), &TenantContext::default());
            let activation = TestActivation::new()?;
            let prefix = unique("delimiter-framing");
            let tuples = [(format!("{prefix}\0b"), "c"), (prefix, "b\0c")];
            let mut allocation_keys = Vec::new();
            for (session, root) in tuples {
                let mut launch = activation.bind(admission(&session, nonterminal_state(&session, 0, DesiredProgress::Progressing, ObservedExecution::Absent)));
                launch.start_effect_root_id = root.to_string();
                if backend == "postgres" {
                    assert!(valid.admit_start(&launch).await.is_err(), "PostgreSQL TEXT must reject embedded NUL");
                } else {
                    let receipt = pin_start_payloads(&valid, &activation, &launch).await?;
                    let (_, fence) = valid.issue_allocation_fence(&launch, Some(&receipt)).await?;
                    allocation_keys.push(fence.context("framed allocation fence")?.allocation_effect_id().to_string());
                }
            }
            if backend == "sqlite" {
                assert_eq!(allocation_keys.len(), 2);
                assert_ne!(allocation_keys[0], allocation_keys[1], "length-framed fields must distinguish separator-adversarial session/root tuples");
            }
            log.record(format!("{backend}: malformed tenant rejected before database use"));
        }
        Ok(())
    }.await;
    result.with_context(|| log.hint())
}
