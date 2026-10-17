// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The wait-event buffer and the execution lease over the real hosted request
//! login.
//!
//! `specs/Graph-Workflows.md` §"Shared operation API" (GW2) keeps the events
//! `wait` operations consume, and the lease an executor holds on a running
//! execution, in the database every replica shares. The exactly-once claims
//! they rest on must therefore hold where hosted replicas meet: on PostgreSQL,
//! under READ COMMITTED, through the restricted request login, under the
//! forced tenant floor `ah-migrate` converges `task_wait_events` to. This
//! proves, with no test double:
//!
//! - delivery is exclusive per (task, event id) — racing redeliveries buffer
//!   one row and every loser reads it back;
//! - the per-task buffer quota holds when far more deliveries than the quota
//!   race (the per-task advisory lock serializes them);
//! - an event is consumed by exactly one of many racing waits, and a wait
//!   consumes at most one event even when replicas evaluating it race;
//! - an event goes to the earliest-registered wait that can take it, decided
//!   by the consuming statement, whichever wait asks first;
//! - the retention purge runs as the request login (its DELETE);
//! - an execution lease is renewed without moving the operation's revision,
//!   and a compare-and-swap from an older read leaves it in place;
//! - another organization sees, consumes and plants nothing, enforced by the
//!   database.
use super::*;
use ah_local_db::{
    CreateTaskParams, Database, DeliverOutcome, PoolConfig, TaskId, TaskOperationRow,
    TaskOperationStore, TaskStore, TaskWaitEventStore, TenantContext, TenantId,
    TenantTransactionContext, WaitEventMatch, WaitEventRow, WaitRegistration,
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

fn event(task_id: &str, event_id: &str, name: &str, at: &str) -> WaitEventRow {
    WaitEventRow {
        task_id: task_id.to_string(),
        event_id: event_id.to_string(),
        event_name: name.to_string(),
        correlation: None,
        payload: format!("{{\"event\":\"{event_id}\"}}"),
        received_at: at.to_string(),
        consumed_by: None,
        consumed_at: None,
    }
}

fn by_name(name: &str) -> WaitEventMatch<'_> {
    WaitEventMatch {
        event_name: name,
        correlation: None,
        received_before: None,
    }
}

const EPOCH: &str = "2000-01-01T00:00:00.000000Z";

/// @spec specs/Graph-Workflows.md#shared-operation-api
#[tokio::test]
async fn test_task_wait_events_signed_request_role_pg() {
    let mut log = FailureLog::new("task-wait-events-signed-request");
    let admin_url = admin_postgres_url().expect("canonical target must supply real PostgreSQL");
    let database_name = format!("task_waits_request_{}", uniq());
    let url = create_test_database(&admin_url, &database_name).await;
    let isolated_names = PgNames::with_suffix(&uniq());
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
             WHERE relnamespace = 'public'::regnamespace AND relname = 'task_wait_events'",
        )
        .fetch_all(&owner)
        .await?;
        ensure!(
            posture == [(true, true)],
            "task_wait_events must be under forced RLS: {posture:?}"
        );

        let tenants = orgs
            .iter()
            .map(|id| Ok(TenantContext::new(TenantId::new(id)?)))
            .collect::<Result<Vec<_>>>()?;
        let task_a = uuid::Uuid::new_v4().to_string();
        let burst_task = uuid::Uuid::new_v4().to_string();
        for task_id in [&task_a, &burst_task] {
            TaskStore::for_database(&database, &tenants[0])
                .create(&CreateTaskParams {
                    id: Some(TaskId(task_id.clone())),
                    prompt: "a program that waits for events".to_string(),
                    workspace_path: None,
                    created_by_user_id: None,
                })
                .await
                .context("create the task through the signed request login")?;
        }
        let store_a = TaskWaitEventStore::new(&database, &tenants[0]);
        let store_b = TaskWaitEventStore::new(&database, &tenants[1]);

        // Exclusive delivery: racing redeliveries of one event id, one row.
        let redeliveries = (0..8)
            .map(|_| {
                event(
                    &task_a,
                    "evt-shared",
                    "approval",
                    "2026-10-10T00:00:01.000000Z",
                )
            })
            .collect::<Vec<_>>();
        let outcomes = futures::future::join_all(
            redeliveries.iter().map(|row| async { store_a.deliver(row, 64, EPOCH).await }),
        )
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
        let accepted =
            outcomes.iter().filter(|outcome| **outcome == DeliverOutcome::Accepted).count();
        ensure!(
            accepted == 1,
            "exactly one delivery buffers an event id: {outcomes:?}"
        );
        ensure!(
            outcomes.iter().all(|outcome| matches!(
                outcome,
                DeliverOutcome::Accepted | DeliverOutcome::Duplicate(_)
            )),
            "every loser reads the held event back: {outcomes:?}"
        );
        log.record("redelivery race: one row");

        // The quota holds under concurrency.
        const BUFFER: usize = 5;
        let burst = (0..24)
            .map(|index| {
                event(
                    &burst_task,
                    &format!("burst-{index:02}"),
                    "burst",
                    &format!("2026-10-10T00:00:{index:02}.000000Z"),
                )
            })
            .collect::<Vec<_>>();
        let burst_outcomes = futures::future::join_all(
            burst.iter().map(|row| async { store_a.deliver(row, BUFFER, EPOCH).await }),
        )
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
        let buffered = burst_outcomes
            .iter()
            .filter(|outcome| **outcome == DeliverOutcome::Accepted)
            .count();
        let refused = burst_outcomes
            .iter()
            .filter(|outcome| **outcome == DeliverOutcome::BufferFull)
            .count();
        ensure!(
            buffered == BUFFER && refused == burst.len() - BUFFER,
            "concurrent deliveries must stop exactly at the quota: {burst_outcomes:?}"
        );
        ensure!(store_a.list(&burst_task).await?.len() == BUFFER);
        log.record(format!(
            "quota burst: {buffered} buffered, {refused} refused"
        ));

        // Many waits racing for the buffered events: each event goes to
        // exactly one wait, and the waits that find none get none.
        let waits = (0..12).map(|index| format!("op_wait_{index:02}")).collect::<Vec<_>>();
        let consumed = futures::future::join_all(waits.iter().map(|operation| async {
            store_a
                .consume(
                    &burst_task,
                    operation,
                    by_name("burst"),
                    "2026-10-10T00:01:00.000000Z",
                )
                .await
        }))
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
        let mut taken: Vec<String> =
            consumed.iter().flatten().map(|row| row.event_id.clone()).collect();
        taken.sort();
        let distinct: std::collections::BTreeSet<&String> = taken.iter().collect();
        ensure!(
            taken.len() == BUFFER && distinct.len() == BUFFER,
            "each of the {BUFFER} events consumed by exactly one wait: {taken:?}"
        );
        // Replicas evaluating ONE wait concurrently consume one event for it.
        let more = (0..4)
            .map(|index| {
                event(
                    &task_a,
                    &format!("more-{index}"),
                    "more",
                    "2026-10-10T00:00:05.000000Z",
                )
            })
            .collect::<Vec<_>>();
        for row in &more {
            store_a.deliver(row, 64, EPOCH).await?;
        }
        let same_wait = futures::future::join_all((0..6).map(|_| async {
            store_a
                .consume(
                    &task_a,
                    "op_single_wait",
                    by_name("more"),
                    "2026-10-10T00:01:00.000000Z",
                )
                .await
        }))
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
        let ids: std::collections::BTreeSet<String> =
            same_wait.iter().flatten().map(|row| row.event_id.clone()).collect();
        ensure!(
            ids.len() == 1,
            "one wait consumes one event, whoever evaluates it: {ids:?}"
        );
        let still_free = store_a
            .list(&task_a)
            .await?
            .into_iter()
            .filter(|row| row.event_name == "more" && row.consumed_by.is_none())
            .count();
        ensure!(
            still_free == 3,
            "the other events stay buffered: {still_free}"
        );
        log.record("consume races: one event per wait, one wait per event");

        // First registered, first served, decided by the database: of two
        // registered event waits, the later one asks first and takes nothing;
        // the earlier takes the event; the later takes the next one. Racing
        // asks of both resolve the same way.
        let operations = TaskOperationStore::new(&database, &tenants[0]);
        for (operation_id, registered_at) in [
            ("op_fifo_first", "2026-10-10T00:02:00.000000Z"),
            ("op_fifo_second", "2026-10-10T00:02:01.000000Z"),
        ] {
            operations
                .insert(
                    &TaskOperationRow {
                        task_id: task_a.clone(),
                        operation_id: operation_id.to_string(),
                        run_id: None,
                        definition_revision: None,
                        key: operation_id.to_string(),
                        status: "running".to_string(),
                        revision: 1,
                        claim: None,
                        session_id: None,
                        document: "{}".to_string(),
                        created_at: registered_at.to_string(),
                        updated_at: registered_at.to_string(),
                        wait: Some(WaitRegistration {
                            event_name: "fifo".to_string(),
                            correlation: None,
                            registered_at: registered_at.to_string(),
                            received_before: None,
                        }),
                    },
                    64,
                )
                .await?;
        }
        store_a
            .deliver(
                &event(&task_a, "fifo-1", "fifo", "2026-10-10T00:02:02.000000Z"),
                64,
                EPOCH,
            )
            .await?;
        ensure!(
            store_a
                .consume(
                    &task_a,
                    "op_fifo_second",
                    by_name("fifo"),
                    "2026-10-10T00:02:03.000000Z"
                )
                .await?
                .is_none(),
            "the later registration may not take the earlier one's event"
        );
        let (first, second) = tokio::join!(
            store_a.consume(
                &task_a,
                "op_fifo_first",
                by_name("fifo"),
                "2026-10-10T00:02:04.000000Z"
            ),
            store_a.consume(
                &task_a,
                "op_fifo_second",
                by_name("fifo"),
                "2026-10-10T00:02:04.000000Z"
            ),
        );
        ensure!(
            first?.map(|row| row.event_id).as_deref() == Some("fifo-1") && second?.is_none(),
            "racing asks: the event is the earlier registration's"
        );
        store_a
            .deliver(
                &event(&task_a, "fifo-2", "fifo", "2026-10-10T00:02:05.000000Z"),
                64,
                EPOCH,
            )
            .await?;
        ensure!(
            store_a
                .consume(
                    &task_a,
                    "op_fifo_second",
                    by_name("fifo"),
                    "2026-10-10T00:02:06.000000Z"
                )
                .await?
                .map(|row| row.event_id)
                .as_deref()
                == Some("fifo-2"),
            "the next event is the later registration's"
        );
        log.record("first registered, first served");

        // Retention: the purge inside delivery deletes as the request login.
        store_a
            .deliver(
                &event(&task_a, "fresh", "approval", "2026-10-11T00:00:00.000000Z"),
                64,
                "2026-10-10T12:00:00.000000Z",
            )
            .await?;
        ensure!(
            store_a.get(&task_a, "evt-shared").await?.is_none(),
            "an event older than the horizon is purged"
        );

        // The execution lease, renewed by the request login without moving
        // the operation's revision, and immune to an older compare-and-swap.
        let operations = TaskOperationStore::new(&database, &tenants[0]);
        let row = TaskOperationRow {
            task_id: task_a.clone(),
            operation_id: "op_exec".to_string(),
            run_id: None,
            definition_revision: None,
            key: "exec".to_string(),
            status: "running".to_string(),
            revision: 1,
            claim: None,
            session_id: Some("session-exec".to_string()),
            document: "{}".to_string(),
            created_at: "2026-10-10T00:00:00Z".to_string(),
            updated_at: "2026-10-10T00:00:00Z".to_string(),
            wait: None,
        };
        operations.insert(&row, 16).await?;
        ensure!(
            operations
                .renew_execution_lease(
                    &task_a,
                    "op_exec",
                    "session-exec",
                    "executor-a",
                    "2026-10-10T00:05:00Z",
                    Some("2026-10-10T00:00:01Z"),
                )
                .await?
        );
        let mut later = row.clone();
        later.revision = 2;
        later.document = "{\"later\":true}".to_string();
        ensure!(operations.compare_and_swap(&later, 1).await?);
        let lease = operations
            .execution_lease(&task_a, "op_exec")
            .await?
            .context("the lease survives the swap")?;
        ensure!(lease.deadline == "2026-10-10T00:05:00Z" && lease.started_at.is_some());
        let other_org_ops = TaskOperationStore::new(&database, &tenants[1]);
        ensure!(
            !other_org_ops
                .renew_execution_lease(
                    &task_a,
                    "op_exec",
                    "session-exec",
                    "executor-b",
                    "2099-01-01T00:00:00Z",
                    None,
                )
                .await?,
            "another organization renews nothing"
        );

        // Another organization: nothing visible, consumable or plantable.
        ensure!(store_b.list(&task_a).await?.is_empty());
        ensure!(store_b.get(&task_a, "fresh").await?.is_none());
        ensure!(
            store_b
                .consume(
                    &task_a,
                    "op_foreign",
                    by_name("approval"),
                    "2026-10-11T00:00:00.000000Z"
                )
                .await?
                .is_none()
        );
        // The store writes its own organization, so planting into org A's
        // task from org B names a (task, org) pair that does not exist: the
        // composite foreign key refuses it.
        let planted = store_b
            .deliver(
                &event(
                    &task_a,
                    "planted",
                    "approval",
                    "2026-10-11T00:00:00.000000Z",
                ),
                64,
                EPOCH,
            )
            .await;
        log.record(format!("store plant from org B: {planted:?}"));
        ensure!(
            matches!(&planted, Err(error)
                if error.to_string().contains("task_wait_events_task_id_org_id_fkey")),
            "an event naming another org's task must be refused by the foreign key: {planted:?}"
        );
        // A raw insert in org B's signed transaction that names org A itself
        // is refused by the forced tenant policy's WITH CHECK.
        let mut tx = database.begin_tenant_tx(tenants[1].org_id().as_str()).await?;
        let raw_plant = sqlx::query(
            "INSERT INTO task_wait_events (org_id, task_id, event_id, event_name, payload, \
               received_at) VALUES (CAST($1 AS uuid), $2, 'planted-raw', 'approval', '{}', \
               '2026-10-11T00:00:00.000000Z')",
        )
        .bind(tenants[0].org_id().as_str())
        .bind(&task_a)
        .execute(&mut *tx)
        .await;
        let _ = tx.rollback().await;
        log.record(format!("raw plant from org B naming org A: {raw_plant:?}"));
        ensure!(
            matches!(&raw_plant, Err(error)
                if error.to_string().contains("violates row-level security policy")),
            "a row naming another org must be refused by row-level security: {raw_plant:?}"
        );
        let planted_rows: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM task_wait_events WHERE event_id IN ('planted', 'planted-raw')",
        )
        .fetch_one(&owner)
        .await?;
        ensure!(planted_rows == 0, "no planted row exists: {planted_rows}");
        let mut tx = database.begin_tenant_tx(tenants[1].org_id().as_str()).await?;
        let leaked: i64 = sqlx::query_scalar("SELECT count(*) FROM task_wait_events")
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        ensure!(leaked == 0, "database RLS must deny cross-tenant reads");
        ensure!(
            store_a
                .get(&task_a, "fresh")
                .await?
                .context("still held")?
                .consumed_by
                .is_none(),
            "another org's consume changed nothing"
        );
        log.record("cross-org reads, consumes and plants refused by the database");

        database.pool().close().await;
        owner.close().await;
        Ok(())
    }
    .await;
    if let Err(error) = &result {
        log.record(format!("wait event proof failed before cleanup: {error:#}"));
    }
    fixture.release().await;
    if let Err(error) = result {
        panic!("signed request-role wait event store regression failed: {error:#}");
    }
}
