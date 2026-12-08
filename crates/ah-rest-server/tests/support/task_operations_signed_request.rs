// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The durable task-operation store over the real hosted request login.
//!
//! `specs/Graph-Workflows.md` §"Shared operation API" keeps operations in the
//! database every replica shares, so the guarantees the operation API rests on
//! have to hold where hosted replicas meet: on PostgreSQL, through the
//! restricted request login, under the forced tenant floor `ah-migrate`
//! converges `task_operations` to. This proves, with no test double:
//!
//! - creation is exclusive per (task, scope, key) — two replicas racing one
//!   key produce one row, and the loser reads the winner back;
//! - a dispatch claim is a compare-and-swap — of replicas racing one revision
//!   exactly one wins, so no two act on one attempt;
//! - the task's operation limit is enforced by the insert itself, and holds
//!   when far more creates than the limit race under READ COMMITTED;
//! - a session is bound by at most one operation — racing adopting inserts
//!   under different keys record exactly one;
//! - another organization sees and changes nothing, enforced by the database
//!   (a signed transaction for the other org reads no row), not only by the
//!   store's `WHERE` clause.
use super::*;
use ah_local_db::{
    CreateTaskParams, Database, DispatchClaim, InsertOutcome, PoolConfig, SessionRecord,
    SessionStore, TaskId, TaskLaunchParamsRecord, TaskLaunchParamsStore, TaskOperationFilter,
    TaskOperationRow, TaskOperationStore, TaskStore, TenantContext, TenantId,
    TenantTransactionContext,
};
use ah_rest_api_contract::workflow::{
    OperationCaller, OperationEventKind, OperationKind, OperationRecord, OperationScope,
    OperationStatus, operation_id,
};
use ah_rest_api_contract::{SessionEvent, SessionStatus};
use ah_rest_server::task_operations::{STORE_VERSION, StoredOperation};
use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use std::sync::Arc;

#[derive(Debug)]
struct SignedContext(ah_platform_api::security::OrgContextSigner);

#[async_trait]
impl TenantTransactionContext for SignedContext {
    async fn establish(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Any>,
        org_id: &str,
    ) -> std::result::Result<(), sqlx::Error> {
        ah_platform_api::security::set_org_context(tx, &self.0, org_id).await
    }
}

fn operation(task_id: &str, operation_id: &str, key: &str) -> TaskOperationRow {
    TaskOperationRow {
        task_id: task_id.to_string(),
        operation_id: operation_id.to_string(),
        run_id: None,
        definition_revision: None,
        key: key.to_string(),
        status: "pending".to_string(),
        revision: 1,
        claim: None,
        session_id: None,
        document: format!("{{\"operation\":\"{operation_id}\"}}"),
        created_at: "2026-10-09T00:00:00Z".to_string(),
        updated_at: "2026-10-09T00:00:00Z".to_string(),
        wait: None,
    }
}

fn claimed(row: &TaskOperationRow, owner: &str) -> TaskOperationRow {
    let mut next = row.clone();
    next.revision = row.revision + 1;
    next.claim = Some(DispatchClaim {
        attempt: 1,
        owner: owner.to_string(),
        deadline: "2026-10-09T00:02:00Z".to_string(),
    });
    next
}

/// @spec specs/Graph-Workflows.md#shared-operation-api
#[tokio::test]
async fn test_task_operations_signed_request_role_pg() {
    let mut log = FailureLog::new("task-operations-signed-request");
    let admin_url = admin_postgres_url().expect("canonical target must supply real PostgreSQL");
    let database_name = format!("task_ops_request_{}", uniq());
    let url = create_test_database(&admin_url, &database_name).await;
    let isolated_names = PgNames::with_suffix(&uniq());
    // RAII from here on, as in `session_effect_namespaces`: an abort must not
    // leave this fixture's owner in the cluster-global crypto executor.
    let mut fixture = guard_hosted_fixture(&admin_url, &database_name, &isolated_names);
    let mut names = isolated_names.clone();
    names.schema = "public".to_string();
    let result: Result<()> = async {
        run_migration(MigrationConfig {
            migration_database_url: url.clone(),
            org_context_key: test_support::org_context_key_for_tests(),
            hosted_migrator: test_support::hosted_migrator_for_tests(),
            phase: MigrationPhase::FullCurrent,
            platform_names: Some(names.clone()),
        })
        .await?;
        let owner = admin_pool(&url).await;
        let orgs = [
            uuid::Uuid::new_v4().to_string(),
            uuid::Uuid::new_v4().to_string(),
        ];
        for id in &orgs {
            sqlx::query(
                "INSERT INTO orgs (id, name, slug, status, plan) \
                 VALUES ($1::uuid, $2, $3, 'active', 'team')",
            )
            .bind(id)
            .bind(id)
            .bind(id)
            .execute(&owner)
            .await?;
        }
        let request_url = test_support::prepare_request_login(&owner, &url, &names).await;
        let database = Database::connect_existing_postgres(&request_url, &PoolConfig::default())
            .await?
            .with_tenant_transaction_context(Arc::new(SignedContext(
                test_support::org_context_signer_for_names(&names),
            )));
        let identity: String = sqlx::query_scalar("SELECT session_user::text")
            .fetch_one(database.pool())
            .await?;
        ensure!(
            identity == names.request && identity != names.owner,
            "must use the actual restricted request login"
        );
        let posture: Vec<(bool, bool)> = sqlx::query_as(
            "SELECT relrowsecurity, relforcerowsecurity FROM pg_class \
             WHERE relnamespace = 'public'::regnamespace AND relname = 'task_operations'",
        )
        .fetch_all(&owner)
        .await?;
        ensure!(
            posture == [(true, true)],
            "task_operations must be under forced RLS: {posture:?}"
        );

        let tenants = orgs
            .iter()
            .map(|id| Ok(TenantContext::new(TenantId::new(id)?)))
            .collect::<Result<Vec<_>>>()?;
        let task_ids = [
            uuid::Uuid::new_v4().to_string(),
            uuid::Uuid::new_v4().to_string(),
        ];
        for (tenant, task_id) in tenants.iter().zip(&task_ids) {
            TaskStore::for_database(&database, tenant)
                .create(&CreateTaskParams {
                    id: Some(TaskId(task_id.clone())),
                    prompt: "a program that starts durable operations".to_string(),
                    workspace_path: None,
                    created_by_user_id: None,
                })
                .await
                .context("create the task through the signed request login")?;
        }
        let store_a = TaskOperationStore::new(&database, &tenants[0]);
        let store_b = TaskOperationStore::new(&database, &tenants[1]);
        let task_a = task_ids[0].as_str();

        // Exclusive creation: racing replicas, one row.
        let first = operation(task_a, "op_shared", "impl/M2");
        let racers = (0..6)
            .map(|replica| {
                let mut row = first.clone();
                row.document = format!("{{\"replica\":{replica}}}");
                row
            })
            .collect::<Vec<_>>();
        let outcomes = futures::future::join_all(
            racers.iter().map(|row| async { store_a.insert(row, 16).await }),
        )
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
        let winners =
            outcomes.iter().filter(|outcome| **outcome == InsertOutcome::Inserted).count();
        ensure!(
            winners == 1,
            "exactly one replica records a key: {outcomes:?}"
        );
        let stored = store_a.get(task_a, "op_shared").await?.context("the winner is stored")?;
        for outcome in &outcomes {
            if let InsertOutcome::Exists(existing) = outcome {
                ensure!(**existing == stored, "a loser reads the winner back");
            }
        }
        log.record(format!("insert race: {} racers, 1 winner", outcomes.len()));

        // The same (task, scope, key) under another derived id is the same work.
        ensure!(matches!(
            store_a.insert(&operation(task_a, "op_respelled", "impl/M2"), 16).await?,
            InsertOutcome::Exists(existing) if existing.operation_id == "op_shared"
        ));

        // Dispatch claim: racing compare-and-swaps on one revision, one winner.
        let claims = (0..6)
            .map(|replica| claimed(&stored, &format!("replica-{replica}")))
            .collect::<Vec<_>>();
        let swaps = futures::future::join_all(
            claims
                .iter()
                .map(|row| async { store_a.compare_and_swap(row, stored.revision).await }),
        )
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
        ensure!(
            swaps.iter().filter(|won| **won).count() == 1,
            "exactly one replica claims the attempt: {swaps:?}"
        );
        let after = store_a.get(task_a, "op_shared").await?.context("claimed row")?;
        let owner_of_claim = after.claim.as_ref().context("the claim is stored")?.owner.clone();
        let winner = swaps.iter().position(|won| *won).context("a winner")?;
        ensure!(owner_of_claim == format!("replica-{winner}"));
        ensure!(after.revision == stored.revision + 1);
        log.record(format!("claim race: winner {owner_of_claim}"));

        // The limit is part of the insert.
        ensure!(
            store_a.insert(&operation(task_a, "op_second", "k2"), 2).await?
                == InsertOutcome::Inserted
        );
        ensure!(
            store_a.insert(&operation(task_a, "op_third", "k3"), 2).await?
                == InsertOutcome::LimitReached
        );

        // ... and it holds under concurrency. PostgreSQL runs these at READ
        // COMMITTED, where each insert's `COUNT(*)` would otherwise see none
        // of the other in-flight inserts and every one of them would pass the
        // limit; the per-task advisory lock serializes them. A fresh task, so
        // the count starts at zero, and far more racers than the limit.
        let burst_task = uuid::Uuid::new_v4().to_string();
        TaskStore::for_database(&database, &tenants[0])
            .create(&CreateTaskParams {
                id: Some(TaskId(burst_task.clone())),
                prompt: "a burst of operations".to_string(),
                workspace_path: None,
                created_by_user_id: None,
            })
            .await
            .context("create the burst task")?;
        const BURST_LIMIT: usize = 5;
        let burst = (0..32)
            .map(|index| {
                operation(
                    &burst_task,
                    &format!("op_burst_{index:02}"),
                    &format!("burst/{index}"),
                )
            })
            .collect::<Vec<_>>();
        let burst_outcomes = futures::future::join_all(
            burst.iter().map(|row| async { store_a.insert(row, BURST_LIMIT).await }),
        )
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
        let admitted = burst_outcomes
            .iter()
            .filter(|outcome| **outcome == InsertOutcome::Inserted)
            .count();
        let refused = burst_outcomes
            .iter()
            .filter(|outcome| **outcome == InsertOutcome::LimitReached)
            .count();
        let stored_burst = store_a.list(&burst_task, &TaskOperationFilter::default()).await?;
        log.record(format!(
            "limit burst: {admitted} admitted, {refused} refused, {} stored",
            stored_burst.len()
        ));
        ensure!(
            admitted == BURST_LIMIT && refused == burst.len() - BURST_LIMIT,
            "concurrent creates must stop exactly at the limit: {burst_outcomes:?}"
        );
        ensure!(
            stored_burst.len() == BURST_LIMIT,
            "the task holds exactly the limit: {}",
            stored_burst.len()
        );

        // A session is bound by at most one operation: racing adopting
        // inserts under different keys record one, and every other learns
        // which operation holds the binding.
        let adopters = (0..6)
            .map(|index| {
                let mut row = operation(
                    &burst_task,
                    &format!("op_adopt_{index}"),
                    &format!("adopt/{index}"),
                );
                row.status = "running".to_string();
                row.session_id = Some("session-adopted-once".to_string());
                row
            })
            .collect::<Vec<_>>();
        let adoptions = futures::future::join_all(
            adopters.iter().map(|row| async { store_a.insert(row, 64).await }),
        )
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
        let bound = adoptions.iter().filter(|outcome| **outcome == InsertOutcome::Inserted).count();
        ensure!(
            bound == 1,
            "exactly one adopter binds the session: {adoptions:?}"
        );
        let holder = adopters
            .iter()
            .zip(&adoptions)
            .find(|(_, outcome)| **outcome == InsertOutcome::Inserted)
            .map(|(row, _)| row.operation_id.clone())
            .context("the binding operation")?;
        for outcome in &adoptions {
            match outcome {
                InsertOutcome::Inserted => {}
                InsertOutcome::SessionBound(existing) => ensure!(
                    existing.operation_id == holder,
                    "a refused adopter names the binding operation: {existing:?}"
                ),
                other => anyhow::bail!("unexpected adoption outcome {other:?}"),
            }
        }
        log.record(format!("adoption race: {holder} binds the session"));

        // Another organization: nothing visible, nothing writable.
        ensure!(store_b.get(task_a, "op_shared").await?.is_none());
        ensure!(store_b.list(task_a, &TaskOperationFilter::default()).await?.is_empty());
        let mut foreign = after.clone();
        foreign.revision = after.revision + 1;
        foreign.status = "cancelled".to_string();
        ensure!(!store_b.compare_and_swap(&foreign, after.revision).await?);
        ensure!(
            store_b.insert(&operation(task_a, "op_planted", "planted"), 16).await.is_err(),
            "a row naming another org's task must be refused, not recorded"
        );
        let mut tx = database.begin_tenant_tx(tenants[1].org_id().as_str()).await?;
        let leaked: i64 = sqlx::query_scalar("SELECT count(*) FROM task_operations")
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        ensure!(
            leaked == 0,
            "database RLS, not just store predicates, must deny cross-tenant reads"
        );
        let unchanged = store_a.get(task_a, "op_shared").await?.context("row survives")?;
        ensure!(
            unchanged == after,
            "another org's compare-and-swap changed nothing"
        );
        let total: i64 = sqlx::query_scalar("SELECT count(*) FROM task_operations")
            .fetch_one(&owner)
            .await?;
        let expected_total = i64::try_from(2 + BURST_LIMIT + 1)?;
        ensure!(
            total == expected_total,
            "only org A's operations exist (two, the burst's limit, one adopter): {total}"
        );
        log.record("cross-org reads, swaps and plants refused by the database");

        database.pool().close().await;
        owner.close().await;
        Ok(())
    }
    .await;
    if let Err(error) = &result {
        log.record(format!(
            "task operation proof failed before cleanup: {error:#}"
        ));
    }
    fixture.release().await;
    if let Err(error) = result {
        panic!("signed request-role task operation store regression failed: {error:#}");
    }
}

// ---------------------------------------------------------------------------
// The orphan sweep on the real hosted plane
// ---------------------------------------------------------------------------

/// The `task_operations` row of an unscoped session operation of `task_id`
/// under `key`, written exactly as the server writes one
/// ([`StoredOperation::to_row`]), so the sweep decodes it like any other.
fn operation_row(
    task_id: &str,
    key: &str,
    status: OperationStatus,
    session_id: Option<&str>,
) -> Result<TaskOperationRow> {
    let at = "2026-10-10T00:00:00+00:00";
    let mut stored = StoredOperation {
        store_version: STORE_VERSION,
        record: OperationRecord {
            contract_version: 1,
            id: operation_id(task_id, &OperationScope::default(), key),
            task_id: task_id.to_string(),
            key: key.to_string(),
            scope: OperationScope::default(),
            kind: OperationKind::Session,
            status: OperationStatus::Pending,
            input_digest: "sha256:00".to_string(),
            request: serde_json::json!({}),
            revision: 0,
            attempts: 0,
            session_id: None,
            execution_contract: None,
            result: None,
            error: None,
            receipts: Vec::new(),
            pinned: None,
            created_by: OperationCaller {
                role: "manager".to_string(),
                subject: format!("manager:{task_id}"),
            },
            created_at: at.to_string(),
            updated_at: at.to_string(),
            settled_at: None,
        },
        events: Vec::new(),
        dispatch_claim: None,
        next_event_seq: 0,
        stored_revision: None,
        execution_report: None,
        effect_nonce: None,
        nesting: Vec::new(),
    };
    stored.push_event(OperationEventKind::IntentRecorded, at, None, None, None);
    stored.record.status = status;
    if let Some(session_id) = session_id {
        stored.record.attempts = 1;
        stored.record.session_id = Some(session_id.to_string());
    }
    if status == OperationStatus::Pending {
        // A claimed attempt, as a replica mid-dispatch leaves it.
        stored.dispatch_claim = Some(DispatchClaim {
            attempt: 1,
            owner: "replica-mid-dispatch".to_string(),
            deadline: "2999-01-01T00:00:00+00:00".to_string(),
        });
    }
    stored.to_row().map_err(anyhow::Error::msg)
}

/// A live session of `task_id` whose launch parameters carry `labels`,
/// persisted through the session stores the REST server persists a spawned
/// sub-session with.
async fn seed_session(
    database: &Database,
    tenant: &TenantContext,
    task_id: &str,
    labels: &[(&str, &str)],
) -> Result<String> {
    let session_id = uuid::Uuid::new_v4().to_string();
    SessionStore::for_database(database, tenant)
        .insert(&SessionRecord {
            id: session_id.clone(),
            task_id: Some(task_id.to_string()),
            role: Some("reviewer".to_string()),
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
            started_at: chrono::Utc::now().to_rfc3339(),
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
        })
        .await
        .context("persist the session")?;
    let labels: std::collections::HashMap<&str, &str> = labels.iter().copied().collect();
    TaskLaunchParamsStore::for_database(database, tenant)
        .insert(&TaskLaunchParamsRecord {
            id: 0,
            session_id: session_id.clone(),
            prompt: "Review it, once.".to_string(),
            repo_url: None,
            branch: None,
            commit: None,
            delivery: None,
            instances: Some(1),
            labels: Some(serde_json::to_string(&labels)?),
            browser_automation: 1,
            browser_profile: None,
            chatgpt_username: None,
            codex_workspace: None,
        })
        .await
        .context("persist the session's launch parameters")?;
    Ok(session_id)
}

/// Whether the durable event log of `session_id` holds a `cancelled` status
/// event — what stopping a session writes, and what every observer reads.
async fn was_stopped(owner: &sqlx::AnyPool, session_id: &str) -> Result<bool> {
    let payloads: Vec<Option<String>> =
        sqlx::query_scalar("SELECT payload FROM session_events WHERE session_id = $1 ORDER BY seq")
            .bind(session_id)
            .fetch_all(owner)
            .await?;
    Ok(payloads.into_iter().flatten().any(|payload| {
        matches!(
            serde_json::from_str::<SessionEvent>(&payload),
            Ok(SessionEvent::Status(event)) if event.status == SessionStatus::Cancelled
        )
    }))
}

/// The operation orphan sweep runs on the REAL hosted plane, as the product
/// background login, and stops an orphan there — `specs/Graph-Workflows.md`
/// §"Shared operation API": a labelled session that is not its operation's
/// execution is stopped whichever replicas survive, and nobody reading the
/// operation again.
///
/// The operations are written through the signed request login, as hosted
/// request handlers write them. The server is the production real-hosted boot
/// (`Server::new` over the request, worker and maintenance logins), and its
/// startup sweep pass is the one under test: no request reaches the operation
/// API. It must stop exactly the orphan — the labelled session of a settled
/// operation that is not bound to it — and leave alone the operation's own
/// execution, the labelled session of a `pending` operation (the background
/// login cannot even see that operation) and a session of ANOTHER
/// organization that carries the first organization's operation id (the
/// lookup is per organization, so it resolves to nothing). The operations
/// themselves are untouched.
///
/// @spec specs/Graph-Workflows.md#shared-operation-api
#[tokio::test]
async fn test_task_operations_orphan_sweep_hosted_pg() {
    let mut log = FailureLog::new("task-operations-orphan-sweep-hosted");
    let admin_url = admin_postgres_url().expect("canonical target must supply real PostgreSQL");
    let database_name = format!("task_ops_sweep_{}", uniq());
    let url = create_test_database(&admin_url, &database_name).await;
    let names = PgNames::with_suffix(&uniq());
    // RAII from here on; see `guard_hosted_fixture`.
    let mut fixture = guard_hosted_fixture(&admin_url, &database_name, &names);
    let result: Result<()> = async {
        let (serving_url, worker_url, maintenance_url) =
            prepare_hosted_database(&url, &names).await;
        let owner = admin_pool(&url).await;
        let orgs = [
            uuid::Uuid::new_v4().to_string(),
            uuid::Uuid::new_v4().to_string(),
        ];
        for id in &orgs {
            sqlx::query(
                "INSERT INTO public.orgs (id, name, slug, status, plan) \
                 VALUES ($1::uuid, $2, $3, 'active', 'team')",
            )
            .bind(id)
            .bind(id)
            .bind(id)
            .execute(&owner)
            .await?;
        }
        // The boot fixture (`prepare_hosted_database`) models the platform
        // WORKER's authority on the product `public` tables the sweep reads
        // (`WORKER_RLS_TABLES`), not the platform request grants on `tasks`
        // and `sessions`, which land in its isolated catalog schema. So tasks,
        // sessions and launch parameters are seeded by the owner, and the
        // operations — the relation under test, which ah-migrate converges on
        // `public` — through the restricted request login, as hosted request
        // handlers write them.
        let seeder = Database::connect_existing_postgres(&url, &PoolConfig::default())
            .await?
            .with_tenant_transaction_context(Arc::new(SignedContext(
                test_support::org_context_signer_for_names(&names),
            )));
        let database = Database::connect_existing_postgres(&serving_url, &PoolConfig::default())
            .await?
            .with_tenant_transaction_context(Arc::new(SignedContext(
                test_support::org_context_signer_for_names(&names),
            )));
        let tenants = orgs
            .iter()
            .map(|id| Ok(TenantContext::new(TenantId::new(id)?)))
            .collect::<Result<Vec<_>>>()?;
        let task_ids = [
            uuid::Uuid::new_v4().to_string(),
            uuid::Uuid::new_v4().to_string(),
        ];
        for (tenant, task_id) in tenants.iter().zip(&task_ids) {
            TaskStore::for_database(&seeder, tenant)
                .create(&CreateTaskParams {
                    id: Some(TaskId(task_id.clone())),
                    prompt: "a program that starts durable operations".to_string(),
                    workspace_path: None,
                    created_by_user_id: None,
                })
                .await
                .context("seed the task")?;
        }
        let (task_a, task_b) = (task_ids[0].as_str(), task_ids[1].as_str());
        let done_id = operation_id(task_a, &OperationScope::default(), "review/done");
        let pending_id = operation_id(task_a, &OperationScope::default(), "review/pending");
        // The server-owned labels a dispatch of `operation` gives its session.
        let labels = |operation: &str| {
            [
                ("sdk.role", "reviewer".to_string()),
                ("sdk.operation", operation.to_string()),
                ("sdk.operationAttempt", "1".to_string()),
            ]
        };
        let mut seeded = Vec::new();
        for (tenant, task, operation) in [
            (&tenants[0], task_a, &done_id),
            (&tenants[0], task_a, &done_id),
            (&tenants[0], task_a, &pending_id),
            (&tenants[1], task_b, &done_id),
        ] {
            let labels = labels(operation);
            let pairs: Vec<(&str, &str)> =
                labels.iter().map(|(name, value)| (*name, value.as_str())).collect();
            seeded.push(seed_session(&seeder, tenant, task, &pairs).await?);
        }
        let [execution, orphan, pending_session, foreign]: [String; 4] =
            seeded.try_into().map_err(|_| anyhow::anyhow!("four sessions were seeded"))?;
        let store_a = TaskOperationStore::new(&database, &tenants[0]);
        let done = operation_row(
            task_a,
            "review/done",
            OperationStatus::Succeeded,
            Some(&execution),
        )?;
        let pending = operation_row(task_a, "review/pending", OperationStatus::Pending, None)?;
        for row in [&done, &pending] {
            ensure!(
                store_a.insert(row, 16).await? == InsertOutcome::Inserted,
                "seed operation {}",
                row.operation_id
            );
        }
        log.record(format!(
            "execution={execution} orphan={orphan} pending_session={pending_session} \
             foreign={foreign} done={done_id} pending={pending_id}"
        ));
        for session_id in [&execution, &orphan, &pending_session, &foreign] {
            ensure!(
                !was_stopped(&owner, session_id).await?,
                "{session_id} starts live"
            );
        }

        // The production real-hosted boot, with a short sweep interval so the
        // passes after the startup one follow quickly.
        let sweep_interval = std::time::Duration::from_millis(200);
        let mut config = hosted_config(&serving_url, &worker_url, &maintenance_url, &names);
        config.operation_orphan_sweep_interval = sweep_interval;
        let server = Server::new(config).await.context("boot the real hosted server")?;

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
        while !was_stopped(&owner, &orphan).await? {
            ensure!(
                tokio::time::Instant::now() < deadline,
                "the hosted sweep never stopped the orphan {orphan}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        // Each pass decides every candidate; let a few complete after the one
        // that stopped the orphan before checking what it left alone.
        tokio::time::sleep(sweep_interval * 5).await;
        drop(server);
        let survivors = [
            ("execution", &execution),
            ("pending operation's session", &pending_session),
            ("other organization's session", &foreign),
        ];
        for (what, session_id) in survivors {
            ensure!(
                !was_stopped(&owner, session_id).await?,
                "the sweep must not stop the {what} ({session_id})"
            );
        }
        let after: Vec<(String, String, i64)> = sqlx::query_as(
            "SELECT operation_id, status, revision FROM task_operations ORDER BY operation_id",
        )
        .fetch_all(&owner)
        .await?;
        let mut expected = vec![
            (
                done.operation_id.clone(),
                done.status.clone(),
                done.revision,
            ),
            (
                pending.operation_id.clone(),
                pending.status.clone(),
                pending.revision,
            ),
        ];
        expected.sort();
        ensure!(
            after == expected,
            "the sweep changes sessions only: {after:?}"
        );
        log.record("hosted sweep stopped exactly the orphan");

        database.pool().close().await;
        seeder.pool().close().await;
        owner.close().await;
        Ok(())
    }
    .await;
    if let Err(error) = &result {
        log.record(format!(
            "hosted orphan sweep proof failed before cleanup: {error:#}"
        ));
    }
    fixture.release().await;
    if let Err(error) = result {
        panic!("hosted orphan sweep regression failed: {error:#}");
    }
}
