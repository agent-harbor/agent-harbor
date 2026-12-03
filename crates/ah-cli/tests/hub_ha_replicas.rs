// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(unix)]

//! A hub served by two `ah server start` replicas on one PostgreSQL database
//! (`specs/Durable-Execution-State-and-HA.md` § 10, FHA-AREQ1, FHA-AREQ7,
//! FHA-AREQ8; milestone FHA-M8 of
//! `milestones/2026-12-01-Hub-HA-On-PostgreSQL.milestones.org`).
//!
//! * `restarting_one_replica_leaves_the_others_sessions_running` (G1): the
//!   replicas create sessions through their REST APIs and their executors
//!   run them; the replica that runs a session owns it.
//!   Restarting replica B leaves replica A's sessions running; B's own
//!   sessions are kept running through the reconnect grace B's restart grants
//!   them while their lease is live, and only then reconciled under the
//!   usual rules. When A is killed and its lease expires, B's next start
//!   adopts A's sessions.
//!
//! The replicas are real processes coordinating only through the database
//! (`common/hub_replicas.rs`), and the sessions are real sessions their
//! executors claim and start. One component stands in: the agent each session
//! runs is a script that only sleeps (`AH_CLAUDE_BINARY`). What is tested is
//! which replica's reconciliation may touch a session, not the agent; a real
//! agent needs a model and ends on its own within seconds, which would fail
//! the sessions for reasons unrelated to the replicas.

use std::time::Duration;

use anyhow::{Context, Result, ensure};
use serde_json::json;
use sqlx::Row;

#[path = "common/fleet_connect_harness.rs"]
mod fleet_connect_harness;
#[path = "common/hub_replicas.rs"]
mod hub_replicas;

use fleet_connect_harness::{TestLog, canonical_root};
use hub_replicas::{HubCluster, Replica, eventually};

const SUITE: &str = "hub-ha-replicas";

/// Long enough for a replica to restart within it on a loaded host; every
/// wait for an expiry below is this plus a margin.
const NODE_LEASE_TTL: Duration = Duration::from_secs(20);

/// Create a session on `replica` through its REST API and return its id. It
/// is queued until a replica's executor claims and starts it.
async fn create_session(replica: &Replica, log: &mut TestLog) -> Result<String> {
    let body = replica
        .post_json(
            "/api/v1/tasks",
            &json!({
                "prompt": format!("hub-ha session on {}", replica.node_id),
                "repo": {"mode": "none"},
                "runtime": {"type": "local"},
                "agents": [{"type": "claude", "version": "latest"}],
                "output": {"format": "text", "flavor": "native", "nonInteractive": true},
            }),
        )
        .await?;
    let id = body["session_ids"][0]
        .as_str()
        .with_context(|| format!("the task response names its session: {body}"))?
        .to_string();
    log.record(format!(
        "session {id} created on replica {}",
        replica.node_id
    ));
    Ok(id)
}

async fn status_of(pool: &sqlx::AnyPool, session_id: &str) -> Result<String> {
    Ok(sqlx::query("SELECT status FROM sessions WHERE id = $1")
        .bind(session_id)
        .fetch_one(pool)
        .await?
        .get::<String, _>("status"))
}

async fn owner_of(pool: &sqlx::AnyPool, session_id: &str) -> Result<Option<String>> {
    Ok(
        sqlx::query("SELECT owner_node FROM session_owners WHERE session_id = $1")
            .bind(session_id)
            .fetch_optional(pool)
            .await?
            .map(|row| row.get::<String, _>("owner_node")),
    )
}

async fn statuses(pool: &sqlx::AnyPool, ids: &[String]) -> Result<Vec<(String, String)>> {
    let mut out = Vec::new();
    for id in ids {
        out.push((id.clone(), status_of(pool, id).await?));
    }
    Ok(out)
}

async fn all_have_status(pool: &sqlx::AnyPool, ids: &[String], status: &str) -> Result<bool> {
    Ok(statuses(pool, ids).await?.iter().all(|(_, s)| s == status))
}

/// Gap G1. Fails if restarting replica B interrupts or fails a session
/// replica A owns (before this milestone, every start reconciled every
/// running session in the database as its own); if B interrupts its own
/// sessions while their lease is live; if a session ends up anything but
/// running or interrupted after B's grace; or if a replica does not adopt the
/// sessions of a peer whose lease expired.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restarting_one_replica_leaves_the_others_sessions_running() -> Result<()> {
    let mut log = TestLog::create(
        SUITE,
        "restarting_one_replica_leaves_the_others_sessions_running",
    )?;
    let tmp = tempfile::Builder::new().prefix("ah-hubha-").tempdir_in("/tmp")?;
    let root = canonical_root(&tmp)?;
    // The sessions run a stand-in agent that only sleeps, so each stays
    // running for as long as its runner lives; a real agent would need a
    // model and end on its own. The launcher takes the agent named by
    // `AH_CLAUDE_BINARY` over any installed one, and refuses a
    // non-interactive Claude session without a credential, which the
    // stand-in never presents to anyone.
    let agent = root.join("stand-in-claude");
    ah_test_process_tree::write_executable(&agent, "#!/bin/sh\nexec sleep 300\n")?;
    let cluster = HubCluster::create(&root, &log, NODE_LEASE_TTL)
        .await?
        .with_env("AH_CLAUDE_BINARY", agent.into_os_string())
        .with_env("ANTHROPIC_API_KEY", "sk-ant-hub-ha-stand-in-agent");
    let outcome = async {
        let pool = cluster.pool().await?;
        // A starts alone and creates two sessions, so its executor claims
        // and owns them; then B joins and creates two more, which either
        // replica's executor may claim. Ownership follows the claim.
        let mut a = cluster.start("a", &mut log).await?;
        let mut created = Vec::new();
        for _ in 0..2 {
            created.push(create_session(&a, &mut log).await?);
        }
        let a_claimed = eventually(Duration::from_secs(60), || async {
            for id in &created {
                if owner_of(&pool, id).await?.as_deref() != Some("a")
                    || status_of(&pool, id).await? != "running"
                {
                    return Ok(false);
                }
            }
            Ok(true)
        })
        .await?;
        ensure!(
            a_claimed,
            "A ran and owns the sessions it created alone: {:?}; {}",
            statuses(&pool, &created).await?,
            log.context()
        );
        let mut b = cluster.start("b", &mut log).await?;
        // Four on B, so that A's executor very likely claims one of them: the
        // case where the inserting replica is not the one that runs it.
        for _ in 0..4 {
            created.push(create_session(&b, &mut log).await?);
        }
        let all_running = eventually(Duration::from_secs(60), || {
            all_have_status(&pool, &created, "running")
        })
        .await?;
        ensure!(
            all_running,
            "every session runs: {:?}; {}",
            statuses(&pool, &created).await?,
            log.context()
        );
        let mut on_a = Vec::new();
        let mut on_b = Vec::new();
        for id in &created {
            match owner_of(&pool, id).await?.as_deref() {
                Some("a") => on_a.push(id.clone()),
                Some("b") => on_b.push(id.clone()),
                other => anyhow::bail!("{id} has owner {other:?}; {}", log.context()),
            }
        }
        log.record(format!("owned by a: {on_a:?}; owned by b: {on_b:?}"));
        // Ownership follows the claiming executor: each session is owned by
        // the replica whose executor started it, whichever replica inserted
        // it (B created the last four).
        let (a_log, b_log) = (a.tracing_log(), b.tracing_log());
        let mut claimed_across = 0;
        for (index, id) in created.iter().enumerate() {
            let started = format!("Starting task {id}: running");
            let runner = match (a_log.contains(&started), b_log.contains(&started)) {
                (true, false) => "a",
                (false, true) => "b",
                other => anyhow::bail!("{id} started on (a, b) = {other:?}; {}", log.context()),
            };
            ensure!(
                owner_of(&pool, id).await?.as_deref() == Some(runner),
                "{id} is owned by the replica that runs it, {runner}; {}",
                log.context()
            );
            if index >= 2 && runner == "a" {
                claimed_across += 1;
            }
        }
        log.record(format!(
            "sessions B inserted and A's executor claimed: {claimed_across}"
        ));
        // Without a cross-replica claim this run cannot tell whether
        // ownership follows the claim, so it must not pass.
        ensure!(
            claimed_across > 0,
            "no cross-replica claim happened; rerun: A's executor claimed none of the \
             sessions B inserted; {}",
            log.context()
        );

        // --- Restart B within its lease ------------------------------------
        cluster.restart(&mut b, &mut log).await?;
        let a_after = statuses(&pool, &on_a).await?;
        let b_after = statuses(&pool, &on_b).await?;
        log.record(format!("after B's restart: A {a_after:?} B {b_after:?}"));
        ensure!(
            a_after.iter().all(|(_, s)| s == "running"),
            "restarting B left A's sessions running: {a_after:?}; {}",
            log.context()
        );
        ensure!(
            b_after.iter().all(|(_, s)| s == "running"),
            "B's restart within its lease kept its own sessions running: {b_after:?}; {}",
            log.context()
        );
        for id in &on_b {
            ensure!(
                owner_of(&pool, id).await?.as_deref() == Some("b"),
                "B still owns {id}; {}",
                log.context()
            );
        }

        // After B's reconnect grace, A's sessions are still running: B's
        // restart reconciled only its own. B's own sessions either kept
        // their runner (re-adopted, still running) or were reconciled under
        // the usual rules once the grace ended; none ended inside it.
        tokio::time::sleep(NODE_LEASE_TTL + NODE_LEASE_TTL / 2).await;
        let a_later = statuses(&pool, &on_a).await?;
        let b_later = statuses(&pool, &on_b).await?;
        log.record(format!("after B's grace: A {a_later:?} B {b_later:?}"));
        ensure!(
            a_later.iter().all(|(_, s)| s == "running"),
            "A's sessions are still running after B's grace: {a_later:?}; {}",
            log.context()
        );
        ensure!(
            b_later.iter().all(|(_, s)| s == "running" || s == "interrupted"),
            "B's sessions were re-adopted or reconciled, nothing else: {b_later:?}; {}",
            log.context()
        );
        let b_log = b.tracing_log();
        let marked_by_b: Vec<&str> = b_log
            .lines()
            .filter(|line| {
                line.contains("daemon_startup_session_marked_stale")
                    && on_a.iter().any(|id| line.contains(id.as_str()))
            })
            .collect();
        ensure!(
            marked_by_b.is_empty(),
            "B's restart marked none of A's sessions: {marked_by_b:?}; {}",
            log.context()
        );

        // --- A dies; B adopts its sessions once A's lease expires -----------
        a.kill(&mut log)?;
        tokio::time::sleep(NODE_LEASE_TTL + Duration::from_secs(5)).await;
        cluster.restart(&mut b, &mut log).await?;
        for id in &on_a {
            ensure!(
                owner_of(&pool, id).await?.as_deref() == Some("b"),
                "B adopted {id} from the expired A; {}",
                log.context()
            );
        }
        let adoptions = b
            .tracing_log()
            .lines()
            .filter(|line| line.contains("hub_replica_session_adopted"))
            .count();
        ensure!(
            adoptions == on_a.len(),
            "B logged one adoption per session of A, got {adoptions}; {}",
            log.context()
        );

        b.stop(&mut log)?;
        log.record("passed");
        Ok(())
    }
    .await;
    cluster.shutdown().await;
    outcome
}

/// The singleton jobs every replica starts (pre-warm is off in the harness).
const SINGLETONS: [&str; 2] = ["reconciler", "crash-recovery"];

/// `(owner, term, deadline still in the future)` of each singleton's lease.
async fn singleton_rows(pool: &sqlx::AnyPool) -> Result<Vec<(String, Option<String>, i64)>> {
    let rows = sqlx::query(
        "SELECT job, owner_node, term FROM singleton_leases \
         WHERE lease_deadline >= to_char(now() AT TIME ZONE 'UTC', \
                                          'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') \
         ORDER BY job",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .iter()
        .map(|row| (row.get("job"), row.get("owner_node"), row.get("term")))
        .collect())
}

/// Gap G5, FHA-AREQ8. Fails if a singleton job runs on both replicas at once
/// (two replicas log a claim of it under one term, or both hold a live lease
/// on it), or if killing the holder does not move every job it held to the
/// other replica, at a higher term, within one lease period plus a renewal.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_singleton_runs_once_across_two_replicas() -> Result<()> {
    let mut log = TestLog::create(SUITE, "each_singleton_runs_once_across_two_replicas")?;
    let tmp = tempfile::Builder::new().prefix("ah-hubha-").tempdir_in("/tmp")?;
    let root = canonical_root(&tmp)?;
    let cluster = HubCluster::create(&root, &log, Duration::from_secs(6)).await?;
    let outcome = async {
        let pool = cluster.pool().await?;
        let mut a = cluster.start("a", &mut log).await?;
        let mut b = cluster.start("b", &mut log).await?;

        // Every singleton is held, live, by exactly one replica.
        let held = eventually(Duration::from_secs(30), || async {
            Ok(singleton_rows(&pool).await?.len() == SINGLETONS.len())
        })
        .await?;
        let before = singleton_rows(&pool).await?;
        log.record(format!("leases: {before:?}"));
        ensure!(
            held,
            "each singleton has a live holder: {before:?}; {}",
            log.context()
        );

        // Over several lease periods, no job is claimed by both replicas.
        tokio::time::sleep(cluster.node_lease_ttl() * 3).await;
        for job in SINGLETONS {
            let claims = |replica: &Replica| {
                replica
                    .tracing_log()
                    .lines()
                    .filter(|line| {
                        // The job names do not contain one another.
                        line.contains("hub_replica_singleton_claimed") && line.contains(job)
                    })
                    .count()
            };
            let (on_a, on_b) = (claims(&a), claims(&b));
            ensure!(
                on_a + on_b == 1,
                "{job} was claimed once, by one replica, while both lived: a={on_a} b={on_b}; {}",
                log.context()
            );
        }
        ensure!(
            singleton_rows(&pool).await? == before,
            "no lease changed hands while both replicas lived; {}",
            log.context()
        );

        // Kill whichever holds the reconciler; its jobs move to the survivor.
        let holder = before
            .iter()
            .find(|(job, _, _)| job == "reconciler")
            .and_then(|(_, owner, _)| owner.clone())
            .context("the reconciler has a holder")?;
        let (dead, survivor) = if holder == "a" {
            (&mut a, "b")
        } else {
            (&mut b, "a")
        };
        dead.kill(&mut log)?;
        let moved = eventually(
            cluster.node_lease_ttl() + cluster.node_lease_ttl() / 3 + Duration::from_secs(3),
            || async {
                Ok(singleton_rows(&pool)
                    .await?
                    .iter()
                    .all(|(_, owner, _)| owner.as_deref() == Some(survivor)))
            },
        )
        .await?;
        let after = singleton_rows(&pool).await?;
        log.record(format!("after killing {holder}: {after:?}"));
        ensure!(
            moved,
            "every singleton moved to {survivor} within one lease period: {after:?}; {}",
            log.context()
        );
        for ((job, before_owner, before_term), (_, _, after_term)) in before.iter().zip(&after) {
            if before_owner.as_deref() == Some(holder.as_str()) {
                ensure!(
                    after_term > before_term,
                    "{job} moved at a higher term: {before_term} -> {after_term}; {}",
                    log.context()
                );
            }
        }

        a.stop(&mut log)?;
        b.stop(&mut log)?;
        log.record("passed");
        Ok(())
    }
    .await;
    cluster.shutdown().await;
    outcome
}
