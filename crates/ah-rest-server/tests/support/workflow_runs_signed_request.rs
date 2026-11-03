// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The durable workflow-run store over the real hosted request login.
//!
//! `specs/Graph-Workflows.md` §"Lowering and durable execution" keeps a run
//! and its node instances in the database every replica shares, so the
//! guarantees a run's controller rests on have to hold where hosted replicas
//! meet: on PostgreSQL, through the restricted request login, under the forced
//! tenant floor `ah-migrate` converges `workflow_runs` and
//! `workflow_node_instances` to. This proves, with no test double:
//!
//! - creation is exclusive per (task, key) — replicas racing one key produce
//!   one row, and each loser reads the winner back;
//! - a controller step is a compare-and-swap on the run TOGETHER with the
//!   instances it writes — of replicas committing one revision exactly one
//!   wins, and no loser leaves an instance behind;
//! - the task's run limit is enforced by the insert itself, and holds when
//!   far more starts than the limit race under READ COMMITTED;
//! - another organization reads, swaps, plants and lists nothing, enforced
//!   by the database (a signed transaction for the other org reads no row),
//!   not only by the store's `WHERE` clause;
//! - the progress driver's scan ([`WorkflowRunSweepReader`]), on the real
//!   product background login, lists the running and blocked runs of every
//!   organization and nothing else, and cannot read a run's document.
use super::*;
use ah_local_db::{
    CreateTaskParams, Database, NodeInstanceRow, PoolConfig, RunInsertOutcome, TaskId, TaskStore,
    TenantContext, TenantId, TenantTransactionContext, WorkflowRunRow, WorkflowRunStore,
    WorkflowRunSweepReader,
};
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

fn run(task_id: &str, run_id: &str, key: &str, status: &str) -> WorkflowRunRow {
    WorkflowRunRow {
        task_id: task_id.to_string(),
        run_id: run_id.to_string(),
        key: key.to_string(),
        definition_digest: "sha256:definition".to_string(),
        request_digest: "sha256:request".to_string(),
        status: status.to_string(),
        revision: 1,
        depth: 1,
        parent_run_id: None,
        definition: "{\"id\":\"w\"}".to_string(),
        assets: "{}".to_string(),
        document: format!("{{\"run\":\"{run_id}\"}}"),
        created_at: "2026-10-26T00:00:00Z".to_string(),
        updated_at: "2026-10-26T00:00:00Z".to_string(),
    }
}

fn instance(task_id: &str, run_id: &str, instance_id: &str) -> NodeInstanceRow {
    NodeInstanceRow {
        task_id: task_id.to_string(),
        run_id: run_id.to_string(),
        instance_id: instance_id.to_string(),
        node_id: "step".to_string(),
        kind: "script".to_string(),
        parent_instance_id: None,
        round: 0,
        status: "pending".to_string(),
        operation_id: None,
        revision: 1,
        document: "{}".to_string(),
        created_at: "2026-10-26T00:00:01Z".to_string(),
        updated_at: "2026-10-26T00:00:01Z".to_string(),
    }
}

async fn create_task(database: &Database, tenant: &TenantContext, task_id: &str) -> Result<()> {
    TaskStore::for_database(database, tenant)
        .create(&CreateTaskParams {
            id: Some(TaskId(task_id.to_string())),
            prompt: "a task that runs workflow graphs".to_string(),
            workspace_path: None,
            created_by_user_id: None,
        })
        .await
        .context("create the task through the signed request login")?;
    Ok(())
}

/// @spec specs/Graph-Workflows.md#lowering-and-durable-execution
#[tokio::test]
async fn test_workflow_runs_signed_request_role_pg() {
    let mut log = FailureLog::new("workflow-runs-signed-request");
    let admin_url = admin_postgres_url().expect("canonical target must supply real PostgreSQL");
    let database_name = format!("workflow_runs_request_{}", uniq());
    let url = create_test_database(&admin_url, &database_name).await;
    let isolated_names = PgNames::with_suffix(&uniq());
    // RAII from here on, as in `session_effect_namespaces`.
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
        let posture: Vec<(String, bool, bool)> = sqlx::query_as(
            "SELECT relname::text, relrowsecurity, relforcerowsecurity FROM pg_class \
             WHERE relnamespace = 'public'::regnamespace \
               AND relname IN ('workflow_runs', 'workflow_node_instances') ORDER BY relname",
        )
        .fetch_all(&owner)
        .await?;
        ensure!(
            posture
                == [
                    ("workflow_node_instances".to_string(), true, true),
                    ("workflow_runs".to_string(), true, true),
                ],
            "both relations must be under forced RLS: {posture:?}"
        );

        let tenants = orgs
            .iter()
            .map(|id| Ok(TenantContext::new(TenantId::new(id)?)))
            .collect::<Result<Vec<_>>>()?;
        let task_a = uuid::Uuid::new_v4().to_string();
        let task_b = uuid::Uuid::new_v4().to_string();
        create_task(&database, &tenants[0], &task_a).await?;
        create_task(&database, &tenants[1], &task_b).await?;
        let store_a = WorkflowRunStore::new(&database, &tenants[0]);
        let store_b = WorkflowRunStore::new(&database, &tenants[1]);

        // Exclusive creation: racing replicas, one row per key.
        let racers = (0..6)
            .map(|replica| {
                let mut row = run(&task_a, "run_shared", "nightly", "running");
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
        ensure!(
            outcomes
                .iter()
                .filter(|outcome| **outcome == RunInsertOutcome::Inserted)
                .count()
                == 1,
            "exactly one replica records a key: {outcomes:?}"
        );
        let stored = store_a.get(&task_a, "run_shared").await?.context("the winner is stored")?;
        for outcome in &outcomes {
            if let RunInsertOutcome::Exists(existing) = outcome {
                ensure!(**existing == stored, "a loser reads the winner back");
            }
        }
        // The same key under another derived id is the same run.
        ensure!(matches!(
            store_a.insert(&run(&task_a, "run_respelled", "nightly", "running"), 16).await?,
            RunInsertOutcome::Exists(existing) if existing.run_id == "run_shared"
        ));
        log.record(format!("insert race: {} racers, 1 winner", outcomes.len()));

        // A step: racing commits of one revision, each with its own instance.
        let steps = (0..6)
            .map(|replica| {
                let mut next = stored.clone();
                next.revision = stored.revision + 1;
                next.document = format!("{{\"step\":{replica}}}");
                (
                    next,
                    instance(&task_a, "run_shared", &format!("ni_replica_{replica}")),
                )
            })
            .collect::<Vec<_>>();
        let commits = futures::future::join_all(steps.iter().map(|(next, instance)| async {
            store_a
                .commit_step(next, stored.revision, std::slice::from_ref(instance), &[])
                .await
        }))
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
        ensure!(
            commits.iter().filter(|won| **won).count() == 1,
            "exactly one replica commits the step: {commits:?}"
        );
        let winner = commits.iter().position(|won| *won).context("a winner")?;
        let instances = store_a.instances(&task_a, "run_shared").await?;
        ensure!(
            instances.iter().map(|row| row.instance_id.as_str()).collect::<Vec<_>>()
                == [format!("ni_replica_{winner}")],
            "only the winning step's instance exists: {instances:?}"
        );
        let after = store_a.get(&task_a, "run_shared").await?.context("committed run")?;
        ensure!(after.revision == stored.revision + 1);
        ensure!(after.document == format!("{{\"step\":{winner}}}"));
        log.record(format!("step race: replica {winner} committed"));

        // The limit is part of the insert, and holds under concurrency (READ
        // COMMITTED, serialized by the per-task advisory lock).
        let burst_task = uuid::Uuid::new_v4().to_string();
        create_task(&database, &tenants[0], &burst_task).await?;
        const BURST_LIMIT: usize = 5;
        let burst = (0..16)
            .map(|index| {
                run(
                    &burst_task,
                    &format!("run_burst_{index:02}"),
                    &format!("burst-{index}"),
                    "running",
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
            .filter(|outcome| **outcome == RunInsertOutcome::Inserted)
            .count();
        let refused = burst_outcomes
            .iter()
            .filter(|outcome| **outcome == RunInsertOutcome::LimitReached)
            .count();
        let stored_burst = store_a.list(&burst_task).await?;
        log.record(format!(
            "limit burst: {admitted} admitted, {refused} refused, {} stored",
            stored_burst.len()
        ));
        ensure!(
            admitted == BURST_LIMIT && refused == burst.len() - BURST_LIMIT,
            "concurrent starts must stop exactly at the limit: {burst_outcomes:?}"
        );
        ensure!(stored_burst.len() == BURST_LIMIT);

        // Org B's own runs: one running, one settled.
        store_b.insert(&run(&task_b, "run_b", "b", "blocked"), 16).await?;
        store_b.insert(&run(&task_b, "run_b_done", "b-done", "succeeded"), 16).await?;

        // Another organization: nothing visible, nothing writable.
        ensure!(store_b.get(&task_a, "run_shared").await?.is_none());
        ensure!(store_b.list(&task_a).await?.is_empty());
        ensure!(store_b.instances(&task_a, "run_shared").await?.is_empty());
        let mut foreign = after.clone();
        foreign.revision = after.revision + 1;
        foreign.status = "cancelled".to_string();
        ensure!(
            !store_b
                .commit_step(
                    &foreign,
                    after.revision,
                    &[instance(&task_a, "run_shared", "ni_planted")],
                    &[]
                )
                .await?,
            "another org's step commits nothing"
        );
        ensure!(
            store_b
                .insert(&run(&task_a, "run_planted", "planted", "running"), 16)
                .await
                .is_err(),
            "a run naming another org's task must be refused, not recorded"
        );
        let mut tx = database.begin_tenant_tx(tenants[1].org_id().as_str()).await?;
        let planted = sqlx::query(
            "INSERT INTO workflow_node_instances (org_id, task_id, run_id, instance_id, node_id, \
               kind, round, status, revision, document, created_at, updated_at) \
             VALUES (CAST($1 AS UUID), $2, 'run_shared', 'ni_planted', 'n', 'script', 0, \
                     'pending', 1, '{}', 't0', 't0')",
        )
        .bind(tenants[0].org_id().as_str())
        .bind(&task_a)
        .execute(&mut *tx)
        .await;
        drop(tx);
        ensure!(
            planted.is_err(),
            "a signed transaction for org B cannot plant an instance in org A's run"
        );
        let mut tx = database.begin_tenant_tx(tenants[1].org_id().as_str()).await?;
        let leaked: (i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM workflow_runs WHERE task_id <> $1), \
                    (SELECT count(*) FROM workflow_node_instances)",
        )
        .bind(&task_b)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        ensure!(
            leaked == (0, 0),
            "database RLS, not just store predicates, must deny cross-tenant reads: {leaked:?}"
        );
        ensure!(store_a.get(&task_a, "run_shared").await? == Some(after.clone()));
        let instances_total: i64 =
            sqlx::query_scalar("SELECT count(*) FROM workflow_node_instances")
                .fetch_one(&owner)
                .await?;
        ensure!(
            instances_total == 1,
            "nothing was planted: {instances_total}"
        );
        log.record("cross-org reads, steps and plants refused by the database");

        // The progress driver's scan, on the real product background login.
        let delivery_worker = ah_local_db::hosted_session_delivery_worker_role(&names.worker)?;
        sqlx::raw_sql(&format!(
            "ALTER ROLE {delivery_worker} LOGIN PASSWORD '{TEST_WORKER_PASSWORD}'; \
             ALTER ROLE {delivery_worker} SET search_path = public"
        ))
        .execute(&owner)
        .await?;
        let background = Database::connect_existing_postgres(
            &url_with_login(&url, &delivery_worker, TEST_WORKER_PASSWORD),
            &PoolConfig::default(),
        )
        .await?;
        let unsettled = WorkflowRunSweepReader::new(&background).unsettled_after(None, 64).await?;
        let mut listed: Vec<(String, String)> = unsettled
            .iter()
            .map(|entry| (entry.org_id.clone(), entry.run_id.clone()))
            .collect();
        listed.sort();
        let mut expected = vec![(orgs[0].clone(), "run_shared".to_string())];
        for row in &stored_burst {
            expected.push((orgs[0].clone(), row.run_id.clone()));
        }
        expected.push((orgs[1].clone(), "run_b".to_string()));
        expected.sort();
        ensure!(
            listed == expected,
            "the scan lists every org's running and blocked runs and nothing settled: {listed:?}"
        );
        let document = sqlx::query("SELECT document FROM workflow_runs")
            .fetch_all(background.pool())
            .await;
        ensure!(
            document.is_err(),
            "the background login cannot read a run's document"
        );
        let write = sqlx::query("UPDATE workflow_runs SET status = 'cancelled'")
            .execute(background.pool())
            .await;
        ensure!(write.is_err(), "the background login writes no run");
        let instances_read = sqlx::query("SELECT instance_id FROM workflow_node_instances")
            .fetch_all(background.pool())
            .await;
        ensure!(
            instances_read.is_err(),
            "the background login reads no instance"
        );
        log.record(format!("background scan listed {} runs", listed.len()));

        background.pool().close().await;
        database.pool().close().await;
        owner.close().await;
        Ok(())
    }
    .await;
    if let Err(error) = &result {
        log.record(format!(
            "workflow run proof failed before cleanup: {error:#}"
        ));
    }
    fixture.release().await;
    if let Err(error) = result {
        panic!("signed request-role workflow run store regression failed: {error:#}");
    }
}
