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
//! * `each_singleton_runs_once_across_two_replicas` (G5): each singleton
//!   job is held by one replica at a time and moves when its holder dies.
//! * `a_cutover_hubs_running_sessions_are_adopted_and_reconciled_after_the_grace`
//!   and `two_replicas_starting_together_adopt_each_unowned_session_once`
//!   (G1 after an FHA-M5 cutover): a single-node hub on the same database
//!   runs sessions and stops, leaving them running with no owner (a single
//!   node records none); the replicas that start next adopt each exactly
//!   once and reconcile it after the reconnect grace.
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

/// `line` without its terminal colour codes (`ESC [ ... letter`), as the
/// tracing file log writes them.
fn strip_ansi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' && chars.peek() == Some(&'[') {
            for next in chars.by_ref() {
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// The timestamp a tracing log line starts with.
fn line_time(line: &str) -> Option<chrono::DateTime<chrono::FixedOffset>> {
    chrono::DateTime::parse_from_rfc3339(line.split_whitespace().next()?).ok()
}

/// The reconnect grace, checked from what `replica` itself logged rather
/// than from when the test happens to look: no stale-session mark `replica`
/// logged for `ids` comes from the start's immediate pass (`persisted_rows`),
/// and each comes no sooner than `grace` after the start logged its
/// reconciliation scope, whichever deferred pass wrote it (the database
/// pass after the grace, or the recording aggregator's). A session with no
/// mark was not reconciled, which also keeps the grace.
fn ensure_reconciled_only_after_the_grace(
    replica: &Replica,
    ids: &[String],
    grace: Duration,
) -> Result<()> {
    let lines: Vec<String> = replica.tracing_log().lines().map(strip_ansi).collect();
    let scope_at = lines
        .iter()
        .find(|line| {
            line.contains("the startup reconciliation is limited to this replica's sessions")
        })
        .and_then(|line| line_time(line))
        .context("the start logged its reconciliation scope")?;
    let grace = chrono::Duration::from_std(grace)? - chrono::Duration::seconds(1);
    for id in ids {
        for line in lines.iter().filter(|line| {
            line.contains("daemon_startup_session_marked_stale") && line.contains(id.as_str())
        }) {
            ensure!(
                !line.contains("persisted_rows"),
                "{id} was reconciled by the start's immediate pass: {line}"
            );
            let at = line_time(line).context("the mark has a timestamp")?;
            ensure!(
                at - scope_at >= grace,
                "{id} was reconciled {} s into the grace: {line}",
                (at - scope_at).num_seconds()
            );
        }
    }
    Ok(())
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
    let cluster = cluster_with_stand_in_agent(&root, &log).await?;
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
        // A `running` row may still be launching; the restarts below are of
        // replicas whose sessions run.
        ensure!(
            wait_for_stand_in_agents(&log, &created).await?,
            "every session's agent runs; {}",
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
        // B's restart within its lease held its own sessions for the grace.
        ensure_reconciled_only_after_the_grace(&b, &on_b, NODE_LEASE_TTL)
            .with_context(|| log.context())?;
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

/// The sessions whose stand-in agent `agent` runs now: each running copy of
/// the stand-in script (its command line names `agent`) and the session its
/// environment names (`AH_SESSION_ID`, which every session's agent is given).
/// Read from `/proc`, so it holds wherever the runner was placed and whatever
/// sandbox the agent runs in.
fn sessions_whose_stand_in_runs(agent: &std::path::Path) -> std::collections::HashSet<String> {
    let agent = agent.to_string_lossy().into_owned();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Default::default();
    };
    entries
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().bytes().all(|b| b.is_ascii_digit()))
        .filter_map(|entry| {
            let cmdline = std::fs::read(entry.path().join("cmdline")).ok()?;
            let cmdline = String::from_utf8_lossy(&cmdline);
            if !cmdline.split('\0').any(|arg| arg == agent) {
                return None;
            }
            let environ = std::fs::read(entry.path().join("environ")).ok()?;
            String::from_utf8_lossy(&environ)
                .split('\0')
                .find_map(|var| var.strip_prefix("AH_SESSION_ID=").map(str::to_string))
        })
        .collect()
}

/// Wait until the stand-in agent of every session in `ids` runs. A session's
/// row is `running` before its launch has probed its agent and started its
/// runner and agent, and a replica stopped in between stops a launch in
/// flight, not a running session; this suite restarts replicas whose
/// sessions run.
async fn wait_for_stand_in_agents(log: &TestLog, ids: &[String]) -> Result<bool> {
    let agent = stand_in_agent_path(log)?;
    eventually(Duration::from_secs(120), || {
        let running = sessions_whose_stand_in_runs(&agent);
        let ids = ids.to_vec();
        async move { Ok(ids.iter().all(|id| running.contains(id))) }
    })
    .await
}

/// Where the test's stand-in agent lives: next to its log, outside `/tmp`
/// ([`cluster_with_stand_in_agent`]).
fn stand_in_agent_path(log: &TestLog) -> Result<std::path::PathBuf> {
    let log_dir =
        std::fs::canonicalize(log.path.parent().context("the test log is in a directory")?)
            .context("resolve the test log directory")?;
    let stem = log.path.file_stem().and_then(|s| s.to_str()).unwrap_or("hub");
    Ok(log_dir.join(format!("{stem}.stand-in-claude")))
}

/// A cluster whose sessions run the sleep-only stand-in agent (see the
/// header).
///
/// The stand-in sleeps, so each session stays running for as long as its
/// agent lives; a real agent would need a model and end on its own. The
/// launcher takes the agent named by `AH_CLAUDE_BINARY` over any installed
/// one, and refuses a non-interactive Claude session without a credential,
/// which the stand-in never presents to anyone.
///
/// It runs as the session's agent, inside the sandbox `ah claude` starts it
/// in, so it lives outside `/tmp`, next to the test's log: that sandbox does
/// not see the test's `/tmp` root. It answers `--version` at once, by
/// failing: `ah claude` and the launch's recovery-capability probe
/// (`managed_launch::probe_admission_capability`) both ask for it first. A
/// stand-in that slept through that question held each launch until the
/// question timed out, so what ran in the session was `ah claude` waiting,
/// and the session failed when it gave up (about 95 s in). A failed probe
/// refuses the capability selection at once, so supervision is not
/// promised.
async fn cluster_with_stand_in_agent(root: &std::path::Path, log: &TestLog) -> Result<HubCluster> {
    let agent = stand_in_agent_path(log)?;
    // Not `exec`: the script stays the process whose command line names it,
    // which is how [`sessions_whose_stand_in_runs`] finds it.
    ah_test_process_tree::write_executable(
        &agent,
        "#!/bin/sh\nif [ \"$1\" = --version ]; then exit 1; fi\nsleep 300\n",
    )?;
    Ok(HubCluster::create(root, log, NODE_LEASE_TTL)
        .await?
        .with_env("AH_CLAUDE_BINARY", agent.into_os_string())
        .with_env("ANTHROPIC_API_KEY", "sk-ant-hub-ha-stand-in-agent"))
}

/// The cutover's starting point: a single-node hub on the database runs
/// `count` sessions and stops. A single-node hub records no session owners,
/// so the sessions it leaves `running` have none.
async fn sessions_left_by_a_single_node_hub(
    cluster: &HubCluster,
    pool: &sqlx::AnyPool,
    count: usize,
    log: &mut TestLog,
) -> Result<Vec<String>> {
    let mut old = cluster.start_single_node("old", log).await?;
    let mut ids = Vec::new();
    for _ in 0..count {
        ids.push(create_session(&old, log).await?);
    }
    let running = eventually(Duration::from_secs(60), || {
        all_have_status(pool, &ids, "running")
    })
    .await?;
    ensure!(
        running,
        "the single-node hub runs its sessions: {:?}; {}",
        statuses(pool, &ids).await?,
        log.context()
    );
    for id in &ids {
        ensure!(
            owner_of(pool, id).await?.is_none(),
            "a single-node hub records no owner for {id}; {}",
            log.context()
        );
    }
    old.stop(log)?;
    Ok(ids)
}

/// Gap G1 after an FHA-M5 cutover. A single-node hub leaves running sessions
/// with no owner; the first db-claimed replica to start adopts every one,
/// keeps it running through the reconnect grace (its runner may have
/// survived the cutover), and reconciles it once the grace ends.
///
/// Fails if the sessions stay unowned (adoption limited to owner rows that
/// exist), if one is reconciled before the grace ends, or if one is never
/// reconciled.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cutover_hubs_running_sessions_are_adopted_and_reconciled_after_the_grace() -> Result<()>
{
    let mut log = TestLog::create(
        SUITE,
        "a_cutover_hubs_running_sessions_are_adopted_and_reconciled_after_the_grace",
    )?;
    let tmp = tempfile::Builder::new().prefix("ah-hubha-").tempdir_in("/tmp")?;
    let root = canonical_root(&tmp)?;
    let cluster = cluster_with_stand_in_agent(&root, &log).await?;
    let outcome = async {
        let pool = cluster.pool().await?;
        let ids = sessions_left_by_a_single_node_hub(&cluster, &pool, 2, &mut log).await?;

        let mut a = cluster.start("a", &mut log).await?;
        for id in &ids {
            ensure!(
                owner_of(&pool, id).await?.as_deref() == Some("a"),
                "the first replica adopted {id}; {}",
                log.context()
            );
        }
        let adoptions = a
            .tracing_log()
            .lines()
            .filter(|line| line.contains("hub_replica_session_adopted"))
            .count();
        ensure!(
            adoptions == ids.len(),
            "one adoption per session, got {adoptions}"
        );

        // No runner reattaches (the single-node hub took its runners with
        // it), so the grace ends in the usual reconciliation.
        let reconciled = eventually(NODE_LEASE_TTL * 3, || {
            all_have_status(&pool, &ids, "interrupted")
        })
        .await?;
        ensure!(
            reconciled,
            "the adopted sessions are reconciled after the grace: {:?}; {}",
            statuses(&pool, &ids).await?,
            log.context()
        );
        // ... and not before it: the adopted sessions kept running through
        // the reconnect grace.
        ensure_reconciled_only_after_the_grace(&a, &ids, NODE_LEASE_TTL)
            .with_context(|| log.context())?;
        a.stop(&mut log)?;
        log.record("passed");
        Ok(())
    }
    .await;
    cluster.shutdown().await;
    outcome
}

/// Gap G1 after an FHA-M5 cutover, with replicas starting at once: each
/// session the single-node hub left is adopted by exactly one of them (one
/// owner row per session, one adoption logged per session across both) and
/// reconciled once.
///
/// Fails if two replicas both adopt or both reconcile one session.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_replicas_starting_together_adopt_each_unowned_session_once() -> Result<()> {
    let mut log = TestLog::create(
        SUITE,
        "two_replicas_starting_together_adopt_each_unowned_session_once",
    )?;
    let tmp = tempfile::Builder::new().prefix("ah-hubha-").tempdir_in("/tmp")?;
    let root = canonical_root(&tmp)?;
    let cluster = cluster_with_stand_in_agent(&root, &log).await?;
    let outcome = async {
        let pool = cluster.pool().await?;
        let ids = sessions_left_by_a_single_node_hub(&cluster, &pool, 3, &mut log).await?;

        let mut replicas = cluster.start_together(&["a", "b"], &mut log).await?;
        let owner_rows: i64 = sqlx::query("SELECT COUNT(*) AS n FROM session_owners")
            .fetch_one(&pool)
            .await?
            .get("n");
        ensure!(
            owner_rows == ids.len() as i64,
            "one owner row per session: {owner_rows} rows for {} sessions; {}",
            ids.len(),
            log.context()
        );
        for id in &ids {
            ensure!(
                matches!(owner_of(&pool, id).await?.as_deref(), Some("a" | "b")),
                "{id} is owned by a replica; {}",
                log.context()
            );
        }

        let reconciled = eventually(NODE_LEASE_TTL * 3, || {
            all_have_status(&pool, &ids, "interrupted")
        })
        .await?;
        ensure!(
            reconciled,
            "every adopted session is reconciled: {:?}; {}",
            statuses(&pool, &ids).await?,
            log.context()
        );
        let logs: String = replicas.iter().map(Replica::tracing_log).collect();
        for id in &ids {
            let count = |event: &str| {
                logs.lines()
                    .filter(|line| line.contains(event) && line.contains(id.as_str()))
                    .count()
            };
            ensure!(
                count("hub_replica_session_adopted") == 1,
                "{id} was adopted once across both replicas, got {}; {}",
                count("hub_replica_session_adopted"),
                log.context()
            );
            ensure!(
                count("daemon_startup_session_marked_stale") == 1,
                "{id} was reconciled once across both replicas, got {}; {}",
                count("daemon_startup_session_marked_stale"),
                log.context()
            );
        }
        for replica in &mut replicas {
            replica.stop(&mut log)?;
        }
        log.record("passed");
        Ok(())
    }
    .await;
    cluster.shutdown().await;
    outcome
}
