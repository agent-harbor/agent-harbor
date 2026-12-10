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
        let mut claimed_across = 0;
        for (index, id) in created.iter().enumerate() {
            let started = format!("Starting task {id}: running");
            // The executor writes `running` to the database before it logs
            // this line (`ah_rest_server::executor`, the launch path), so the
            // status check above can see a session running a moment before
            // its replica's log says so: wait for the line, bounded.
            let logged = eventually(Duration::from_secs(15), || async {
                Ok(a.tracing_log().contains(&started) || b.tracing_log().contains(&started))
            })
            .await?;
            let (in_a, in_b) = (
                a.tracing_log().contains(&started),
                b.tracing_log().contains(&started),
            );
            let runner = match (logged, in_a, in_b) {
                (true, true, false) => "a",
                (true, false, true) => "b",
                other => anyhow::bail!(
                    "{id} started on (logged, a, b) = {other:?}; {}",
                    log.context()
                ),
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

// ---------------------------------------------------------------------------
// FHA-M9 (G2): requests reach the daemon wherever its stream is connected.
//
// The test plays a machine's daemon over the hub's real HTTP API: it registers
// a direct session and holds the reverse stream (`GET /api/v1/daemon-channel`)
// on replica B, and answers the requests that come down it. That is the
// daemon's real boundary, not a mock: the replicas, their PostgreSQL, the
// presence rows and the mutual TLS between them (certificates of a CA the
// harness generates) are all real.
// ---------------------------------------------------------------------------

/// The header a daemon names its machine with.
const DEVICE_HEADER: &str = "X-AH-Device-Id";

/// Register `session_id` as a direct session of `device` on `replica`.
async fn register_direct_session(replica: &Replica, session_id: &str, device: &str) -> Result<()> {
    let response = reqwest::Client::new()
        .put(format!(
            "{}/api/v1/sessions/{session_id}/direct",
            replica.rest_base
        ))
        .header(DEVICE_HEADER, device)
        .json(&json!({"status": "running"}))
        .send()
        .await?;
    ensure!(
        response.status().is_success(),
        "registering the direct session on {}: {}",
        replica.node_id,
        response.status()
    );
    Ok(())
}

/// A daemon's reverse stream, held by the test.
struct DaemonStream {
    response: reqwest::Response,
    buffer: String,
}

impl DaemonStream {
    async fn open(replica: &Replica, device: &str) -> Result<Self> {
        let response = reqwest::Client::new()
            .get(format!("{}/api/v1/daemon-channel", replica.rest_base))
            .header(DEVICE_HEADER, device)
            .send()
            .await?;
        ensure!(
            response.status().is_success(),
            "opening the reverse stream on {}: {}",
            replica.node_id,
            response.status()
        );
        Ok(Self {
            response,
            buffer: String::new(),
        })
    }

    /// The next `request` event's JSON data, within `within`.
    async fn next_request(&mut self, within: Duration) -> Result<serde_json::Value> {
        let deadline = tokio::time::Instant::now() + within;
        loop {
            while let Some(end) = self.buffer.find("\n\n") {
                let block: String = self.buffer.drain(..end + 2).collect();
                let mut event = None;
                let mut data = String::new();
                for line in block.lines() {
                    if let Some(name) = line.strip_prefix("event:") {
                        event = Some(name.trim().to_string());
                    } else if let Some(chunk) = line.strip_prefix("data:") {
                        data.push_str(chunk.trim_start());
                    }
                }
                if event.as_deref() == Some("request") {
                    return Ok(serde_json::from_str(&data)?);
                }
            }
            let chunk = tokio::time::timeout_at(deadline, self.response.chunk())
                .await
                .context("no request came down the reverse stream in time")??
                .context("the reverse stream ended")?;
            self.buffer.push_str(&String::from_utf8_lossy(&chunk).replace("\r\n", "\n"));
        }
    }
}

/// Post `answer` to `request_id` on `replica` as `device`; the status.
async fn post_answer(
    replica: &Replica,
    device: &str,
    request_id: &str,
    answer: &serde_json::Value,
) -> Result<reqwest::StatusCode> {
    Ok(reqwest::Client::new()
        .post(format!(
            "{}/api/v1/daemon-channel/{request_id}",
            replica.rest_base
        ))
        .header(DEVICE_HEADER, device)
        .json(answer)
        .send()
        .await?
        .status())
}

/// The replica `device`'s presence row names, if it has one.
async fn stream_holder(pool: &sqlx::AnyPool, device: &str) -> Result<Option<String>> {
    Ok(
        sqlx::query("SELECT owner_node FROM daemon_channels WHERE device_id = $1")
            .bind(device)
            .fetch_optional(pool)
            .await?
            .map(|row| row.get::<String, _>("owner_node")),
    )
}

/// Start replicas a and b, register a direct session of `device` and hold its
/// stream on b, and wait until b's presence row names it.
async fn daemon_on_b(
    cluster: &HubCluster,
    device: &str,
    log: &mut TestLog,
) -> Result<(Replica, Replica, String, DaemonStream)> {
    let pool = cluster.pool().await?;
    let a = cluster.start("a", log).await?;
    let b = cluster.start("b", log).await?;
    let session_id = format!("direct{}", uuid::Uuid::new_v4().simple());
    register_direct_session(&b, &session_id, device).await?;
    let stream = DaemonStream::open(&b, device).await?;
    let recorded = eventually(Duration::from_secs(10), || async {
        Ok(stream_holder(&pool, device).await?.as_deref() == Some("b"))
    })
    .await?;
    ensure!(
        recorded,
        "b records the stream it holds: {:?}; {}",
        stream_holder(&pool, device).await?,
        log.context()
    );
    Ok((a, b, session_id, stream))
}

/// FHA-M9 (G2): with a daemon connected to replica B, a REST request to
/// replica A that needs the daemon succeeds. A forwards it to B over mutual
/// TLS; the daemon answers on A, which forwards the answer to B; A's client
/// gets the daemon's answer. Fails with 503 origin_unreachable while A cannot
/// reach a stream it does not hold.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_on_a_reaches_a_daemon_connected_to_b() -> Result<()> {
    let mut log = TestLog::create(SUITE, "a_request_on_a_reaches_a_daemon_connected_to_b")?;
    let tmp = tempfile::Builder::new().prefix("ah-hubha-").tempdir_in("/tmp")?;
    let root = canonical_root(&tmp)?;
    let cluster = HubCluster::create(&root, &log, NODE_LEASE_TTL).await?;
    let outcome = async {
        let device = "device-on-b";
        let (mut a, mut b, session_id, mut stream) =
            daemon_on_b(&cluster, device, &mut log).await?;

        let diff_url = format!("{}/api/v1/sessions/{session_id}/diff", a.rest_base);
        let diff = tokio::spawn(async move {
            let response = reqwest::get(diff_url).await?;
            let status = response.status();
            let body = response.text().await?;
            anyhow::Ok((status, body))
        });
        let request = stream.next_request(Duration::from_secs(30)).await?;
        log.record(format!("request down b's stream: {request}"));
        ensure!(
            request["kind"] == "diff" && request["sessionId"] == session_id.as_str(),
            "the diff request reached the daemon through b: {request}; {}",
            log.context()
        );
        let request_id = request["id"].as_str().context("the request's id")?.to_string();

        // The daemon answers on A, which does not await it. It answers with a
        // refusal, which the hub relays status and body as they are, so A's
        // client seeing exactly it proves the daemon's own answer reached it.
        let body = json!({"type": "not_found", "detail": "answered by device-on-b"});
        let status = post_answer(
            &a,
            device,
            &request_id,
            &json!({"status": 404, "body": body}),
        )
        .await?;
        ensure!(
            status.is_success(),
            "the answer is taken on a: {status}; {}",
            log.context()
        );

        let (status, text) = diff.await??;
        log.record(format!("a answered {status}: {text}"));
        ensure!(
            status == reqwest::StatusCode::NOT_FOUND,
            "a's client gets the daemon's answer: {status} {text}; {}",
            log.context()
        );
        let got: serde_json::Value = serde_json::from_str(&text)?;
        ensure!(
            got == body,
            "a relays the daemon's body: {got}; {}",
            log.context()
        );

        a.stop(&mut log)?;
        b.stop(&mut log)?;
        log.record("passed");
        Ok(())
    }
    .await;
    cluster.shutdown().await;
    outcome
}

/// FHA-M9 (G2): a daemon's answer is accepted only from the device the request
/// was sent to. Another device of the same organization posts an answer to the
/// request's id (on the replica that does not hold the stream, so it is
/// forwarded): refused. The real device's answer then still reaches the
/// request. Fails if knowing a request id were enough to answer it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_from_another_device_is_refused_and_the_request_gets_the_real_one() -> Result<()>
{
    let mut log = TestLog::create(
        SUITE,
        "an_answer_from_another_device_is_refused_and_the_request_gets_the_real_one",
    )?;
    let tmp = tempfile::Builder::new().prefix("ah-hubha-").tempdir_in("/tmp")?;
    let root = canonical_root(&tmp)?;
    let cluster = HubCluster::create(&root, &log, NODE_LEASE_TTL).await?;
    let outcome = async {
        let device = "device-on-b";
        let (mut a, mut b, session_id, mut stream) =
            daemon_on_b(&cluster, device, &mut log).await?;

        let diff_url = format!("{}/api/v1/sessions/{session_id}/diff", a.rest_base);
        let diff = tokio::spawn(async move {
            let response = reqwest::get(diff_url).await?;
            let status = response.status();
            let body = response.text().await?;
            anyhow::Ok((status, body))
        });
        let request = stream.next_request(Duration::from_secs(30)).await?;
        let request_id = request["id"].as_str().context("the request's id")?.to_string();

        let forged = json!({"status": 404, "body": {"type": "not_found", "detail": "forged"}});
        for replica in [&a, &b] {
            let status = post_answer(replica, "another-device", &request_id, &forged).await?;
            log.record(format!(
                "another device's answer on {}: {status}",
                replica.node_id
            ));
            ensure!(
                status == reqwest::StatusCode::NOT_FOUND,
                "another device's answer is refused on {}: {status}; {}",
                replica.node_id,
                log.context()
            );
        }

        // An id naming a node that is not a live replica is refused: the
        // target is resolved only through `server_nodes`, never from the id.
        let ghost = format!(
            "{}.{}",
            uuid::Uuid::new_v4().simple(),
            hex::encode("ghost-node")
        );
        let status = post_answer(&a, device, &ghost, &forged).await?;
        ensure!(
            status == reqwest::StatusCode::NOT_FOUND,
            "an answer for an unknown node is refused: {status}; {}",
            log.context()
        );

        let body = json!({"type": "not_found", "detail": "the real device's answer"});
        let status = post_answer(
            &a,
            device,
            &request_id,
            &json!({"status": 404, "body": body}),
        )
        .await?;
        ensure!(
            status.is_success(),
            "the real answer is taken: {status}; {}",
            log.context()
        );
        let (status, text) = diff.await??;
        let got: serde_json::Value = serde_json::from_str(&text)?;
        ensure!(
            status == reqwest::StatusCode::NOT_FOUND && got == body,
            "the request got the real device's answer: {status} {text}; {}",
            log.context()
        );

        a.stop(&mut log)?;
        b.stop(&mut log)?;
        log.record("passed");
        Ok(())
    }
    .await;
    cluster.shutdown().await;
    outcome
}

/// FHA-M9 (G2): the internal routes are reached only over mutual TLS with a
/// certificate of the deployment's internal CA, and only on the internal
/// listener. A client presenting a certificate of the cluster's CA is served
/// (the request is refused on its merits: the session is no device's); one
/// presenting a certificate of another CA, or none, is refused in the
/// handshake; and the public listener serves no internal route at all. The
/// certificates come from the test harness, never from the product.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_internal_routes_need_the_deployment_ca_and_are_not_on_the_public_listener()
-> Result<()> {
    let mut log = TestLog::create(
        SUITE,
        "the_internal_routes_need_the_deployment_ca_and_are_not_on_the_public_listener",
    )?;
    let tmp = tempfile::Builder::new().prefix("ah-hubha-").tempdir_in("/tmp")?;
    let root = canonical_root(&tmp)?;
    let cluster = HubCluster::create(&root, &log, NODE_LEASE_TTL).await?;
    let outcome = async {
        let mut a = cluster.start("a", &mut log).await?;
        let internal = a.internal_url.clone().context("a replica has an internal endpoint")?;
        let route = "/internal/v1/daemon-channel/request";
        let forward = json!({
            "orgId": "org",
            "deviceId": "device",
            "request": {"kind": "diff", "id": "x", "sessionId": "no-such-session"},
        });
        let clients = root.join("clients");

        let trusted = cluster.internal_client(true, &clients)?;
        let response = trusted.post(format!("{internal}{route}")).json(&forward).send().await?;
        let status = response.status();
        let body: serde_json::Value = response.json().await?;
        log.record(format!("trusted client: {status} {body}"));
        ensure!(
            status.is_success() && body["outcome"] == "refused",
            "a peer of the deployment's CA is served: {status} {body}; {}",
            log.context()
        );

        let foreign = cluster.internal_client(false, &clients)?;
        let refused = foreign.post(format!("{internal}{route}")).json(&forward).send().await;
        log.record(format!("foreign CA client: {refused:?}"));
        ensure!(
            refused.is_err(),
            "a certificate of another CA is refused: {refused:?}; {}",
            log.context()
        );

        let anonymous = reqwest::Client::builder()
            .use_rustls_tls()
            .tls_built_in_root_certs(false)
            .add_root_certificate(reqwest::Certificate::from_pem(&std::fs::read(
                cluster.internal_ca_pem(),
            )?)?)
            .build()?;
        let refused = anonymous.post(format!("{internal}{route}")).json(&forward).send().await;
        log.record(format!("client without a certificate: {refused:?}"));
        ensure!(
            refused.is_err(),
            "a client without a certificate is refused: {refused:?}; {}",
            log.context()
        );

        let public = reqwest::Client::new()
            .post(format!("{}{route}", a.rest_base))
            .json(&forward)
            .send()
            .await?;
        let status = public.status();
        let body = public.text().await.unwrap_or_default();
        log.record(format!("public listener: {status} {body}"));
        let public = status;
        ensure!(
            status == reqwest::StatusCode::NOT_FOUND && !body.contains("outcome"),
            "the public listener serves no internal route: {public}; {}",
            log.context()
        );

        a.stop(&mut log)?;
        log.record("passed");
        Ok(())
    }
    .await;
    cluster.shutdown().await;
    outcome
}

/// Follower-protocol framing of a task-manager message: a little-endian u32
/// length, then its SSZ bytes.
fn tm_frame(message: &ah_core::task_manager_wire::TaskManagerMessage) -> Vec<u8> {
    use ssz::Encode;
    let body = message.as_ssz_bytes();
    let mut out = (body.len() as u32).to_le_bytes().to_vec();
    out.extend_from_slice(&body);
    out
}

fn tm_unframe(bytes: &[u8]) -> Option<ah_core::task_manager_wire::TaskManagerMessage> {
    use ssz::Decode;
    let len = u32::from_le_bytes(bytes.get(0..4)?.try_into().ok()?) as usize;
    ah_core::task_manager_wire::TaskManagerMessage::from_ssz_bytes(bytes.get(4..4 + len)?).ok()
}

/// FHA-M9 (G2): a client attaching on replica A to a session whose daemon's
/// stream replica B holds gets the session's terminal, and its typing reaches
/// the daemon. The attach goes to B over mutual TLS; the daemon posts its
/// streamed attach answer on A, which streams it on to B; the session bytes
/// come back from B to A's client; the client's input goes from A to B and
/// down B's stream; and the client leaving closes the attachment at the
/// daemon. Fails with the attach refused while A cannot reach B's stream.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_attachment_on_a_reaches_a_daemon_connected_to_b() -> Result<()> {
    use ah_core::task_manager_wire::TaskManagerMessage;
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message as WsMessage;

    let mut log = TestLog::create(SUITE, "an_attachment_on_a_reaches_a_daemon_connected_to_b")?;
    let tmp = tempfile::Builder::new().prefix("ah-hubha-").tempdir_in("/tmp")?;
    let root = canonical_root(&tmp)?;
    let cluster = HubCluster::create(&root, &log, NODE_LEASE_TTL).await?;
    let outcome = async {
        let device = "device-on-b";
        let (mut a, mut b, session_id, mut stream) =
            daemon_on_b(&cluster, device, &mut log).await?;

        // The client attaches on A.
        let url = format!(
            "{}/api/v1/sessions/{session_id}/terminal?framing=binary&mode=rw",
            a.rest_base.replacen("http://", "ws://", 1)
        );
        let connect = tokio::spawn(tokio_tungstenite::connect_async(url));
        let request = stream.next_request(Duration::from_secs(30)).await?;
        log.record(format!("down b's stream: {request}"));
        ensure!(
            request["kind"] == "attach" && request["sessionId"] == session_id.as_str(),
            "the attach reached the daemon through b: {request}; {}",
            log.context()
        );
        let attach_id = request["id"].as_str().context("the attach's id")?.to_string();

        // The daemon answers on A with a stream it keeps open: AttachOk, then
        // the session's first bytes.
        let ok = ah_connectivity::control_messages::ControlMessage::AttachOk(
            ah_connectivity::control_messages::AttachOk {
                execution_id: session_id.clone(),
                cols: 80,
                rows: 24,
                connection_epoch: None,
            },
        );
        let json = serde_json::to_vec(&ok)?;
        let mut first = (json.len() as u32).to_le_bytes().to_vec();
        first.extend_from_slice(&json);
        first.extend_from_slice(&tm_frame(&TaskManagerMessage::PtyData(
            b"painted-on-b".to_vec(),
        )));
        let (frames, frames_rx) =
            futures::channel::mpsc::unbounded::<std::result::Result<Vec<u8>, std::io::Error>>();
        frames.unbounded_send(Ok(first))?;
        let answer_url = format!("{}/api/v1/daemon-channel/{attach_id}", a.rest_base);
        let answer = tokio::spawn(async move {
            reqwest::Client::new()
                .post(answer_url)
                .header(DEVICE_HEADER, device)
                .header("Content-Type", "application/vnd.ah.attach-stream")
                .body(reqwest::Body::wrap_stream(frames_rx))
                .send()
                .await
                .map(|response| response.status())
        });

        let (mut socket, _) = connect.await??;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        let mut painted = Vec::new();
        while !String::from_utf8_lossy(&painted).contains("painted-on-b") {
            let next = tokio::time::timeout_at(deadline, socket.next())
                .await
                .context("the session's bytes never reached a's client")?;
            if let Some(Ok(WsMessage::Binary(bytes))) = next {
                if let Some(TaskManagerMessage::PtyData(data)) = tm_unframe(&bytes) {
                    painted.extend_from_slice(&data);
                }
            } else if next.is_none() {
                anyhow::bail!("a's terminal closed; {}", log.context());
            }
        }
        log.record("a's client sees the session painted on b's daemon");

        // The client types on A; the daemon gets it down B's stream.
        socket
            .send(WsMessage::Binary(tm_frame(
                &TaskManagerMessage::InjectInput(b"typed-on-a".to_vec()),
            )))
            .await?;
        let input = stream.next_request(Duration::from_secs(20)).await?;
        log.record(format!("down b's stream: {input}"));
        ensure!(
            input["kind"] == "attachInput" && input["id"] == attach_id.as_str(),
            "the client's input reached the daemon: {input}; {}",
            log.context()
        );
        let data = {
            use base64::Engine as _;
            base64::engine::general_purpose::STANDARD
                .decode(input["data"].as_str().context("the input's data")?)?
        };
        ensure!(
            String::from_utf8_lossy(&data).contains("typed-on-a"),
            "the daemon got the client's bytes; {}",
            log.context()
        );

        // The client leaves: the daemon is told the attachment closed.
        drop(socket);
        let close = stream.next_request(Duration::from_secs(20)).await?;
        ensure!(
            close["kind"] == "attachClose" && close["id"] == attach_id.as_str(),
            "the daemon is told the client left: {close}; {}",
            log.context()
        );
        drop(frames);
        let _ = tokio::time::timeout(Duration::from_secs(10), answer).await;

        a.stop(&mut log)?;
        b.stop(&mut log)?;
        log.record("passed");
        Ok(())
    }
    .await;
    cluster.shutdown().await;
    outcome
}

/// FHA-M9 (G2): after a replica dies, its daemons reconnect to the survivor
/// and their presence rows move with them. A daemon holds its stream on B;
/// B is killed; the daemon (the test's stand-in) reopens its stream on A; the
/// `daemon_channels` row then names A, by A's newer stream; and a request on
/// A for that daemon is served by A's own stream, with no peer to forward to.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_daemon_whose_replica_died_is_reached_through_the_survivor() -> Result<()> {
    let mut log = TestLog::create(
        SUITE,
        "a_daemon_whose_replica_died_is_reached_through_the_survivor",
    )?;
    let tmp = tempfile::Builder::new().prefix("ah-hubha-").tempdir_in("/tmp")?;
    let root = canonical_root(&tmp)?;
    let cluster = HubCluster::create(&root, &log, NODE_LEASE_TTL).await?;
    let outcome = async {
        let pool = cluster.pool().await?;
        let device = "device-moves";
        let (mut a, mut b, session_id, stream_on_b) =
            daemon_on_b(&cluster, device, &mut log).await?;
        let on_b: (String, i64) =
            sqlx::query("SELECT owner_node, generation FROM daemon_channels WHERE device_id = $1")
                .bind(device)
                .fetch_one(&pool)
                .await
                .map(|row| (row.get("owner_node"), row.get("generation")))?;
        log.record(format!("row before b died: {on_b:?}"));

        // B dies without closing anything; the daemon's stream to it breaks.
        b.kill(&mut log)?;
        drop(stream_on_b);

        // The daemon reconnects through the hub's address and lands on A.
        let mut stream_on_a = DaemonStream::open(&a, device).await?;
        let moved = eventually(Duration::from_secs(10), || async {
            Ok(stream_holder(&pool, device).await?.as_deref() == Some("a"))
        })
        .await?;
        let on_a: (String, i64) =
            sqlx::query("SELECT owner_node, generation FROM daemon_channels WHERE device_id = $1")
                .bind(device)
                .fetch_one(&pool)
                .await
                .map(|row| (row.get("owner_node"), row.get("generation")))?;
        log.record(format!("row after the daemon reconnected: {on_a:?}"));
        ensure!(
            moved && on_a.0 == "a",
            "the row moved to the survivor with the daemon's new stream: {on_b:?} -> {on_a:?}; {}",
            log.context()
        );

        // A request on A is served by A's own stream of the daemon.
        let diff_url = format!("{}/api/v1/sessions/{session_id}/diff", a.rest_base);
        let diff = tokio::spawn(async move {
            let response = reqwest::get(diff_url).await?;
            let status = response.status();
            let body = response.text().await?;
            anyhow::Ok((status, body))
        });
        let request = stream_on_a.next_request(Duration::from_secs(30)).await?;
        ensure!(
            request["kind"] == "diff" && request["sessionId"] == session_id.as_str(),
            "the diff request reached the daemon through a: {request}; {}",
            log.context()
        );
        let request_id = request["id"].as_str().context("the request's id")?.to_string();
        let body = json!({"type": "not_found", "detail": "answered through the survivor"});
        let status = post_answer(
            &a,
            device,
            &request_id,
            &json!({"status": 404, "body": body}),
        )
        .await?;
        ensure!(
            status.is_success(),
            "the answer is taken on a: {status}; {}",
            log.context()
        );
        let (status, text) = diff.await??;
        let got: serde_json::Value = serde_json::from_str(&text)?;
        ensure!(
            status == reqwest::StatusCode::NOT_FOUND && got == body,
            "a's client gets the daemon's answer through the survivor: {status} {text}; {}",
            log.context()
        );

        a.stop(&mut log)?;
        log.record("passed");
        Ok(())
    }
    .await;
    cluster.shutdown().await;
    outcome
}

/// Run `ah server restore-barrier <args>` against `cluster`'s database, with
/// an isolated home; returns the exit status and stderr. The environment is
/// the restore hook's: no `AH_LOG_FILE` (the test suite exports one) and the
/// XDG data directory under `home`, where the standard log path lies.
fn restore_barrier(
    cluster: &HubCluster,
    home: &std::path::Path,
    args: &[&str],
) -> Result<(i32, String)> {
    let output = std::process::Command::new(fleet_connect_harness::ah_bin())
        .args(["server", "restore-barrier"])
        .args(args)
        .env("HOME", home)
        .env("AH_HOME", home)
        .env("XDG_STATE_HOME", home.join("state"))
        .env("XDG_DATA_HOME", home.join(".local").join("share"))
        .env_remove("AH_LOG_FILE")
        .env("AH_HUB_POSTGRES_URL", cluster.database_url())
        .env_remove("AH_COORDINATION_MODE")
        .env_remove("DATABASE_URL")
        .env_remove("RUST_LOG")
        .stdin(std::process::Stdio::null())
        .output()
        .context("run ah server restore-barrier")?;
    // stdout (what `status` prints) and stderr (refusals, errors) together.
    Ok((
        output.status.code().unwrap_or(-1),
        format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    ))
}

/// M20: the restore hook's `raise` works on a backup taken before the barrier
/// table existed: it applies the hub's migrations first, then writes the row
/// closed. The database is migrated, then the barrier's migration is undone
/// (table dropped, its tracking row deleted) to stand for such a backup. The
/// hook's reruns are idempotent at the same horizon and refused at another;
/// another restore is refused while one is closed; `status` reports a closed
/// barrier with exit 4; and approval is refused before reconciliation.
///
/// Exclusion: with an account deferred, `status` shows the deferral's reason
/// and the `exclude` command; `exclude` is refused for another restore id, an
/// account the reconciler never recorded and an approved row, is a no-op for
/// an inventoried account, and once it lands the restore can be reconciled
/// and approved.
///
/// The hook runs as the database manager's service user, whose home is not
/// writable: `raise` and `status` run here with a read-only home, and must
/// neither need nor create a log directory in it.
///
/// The horizon is given as the module's hook passes it, the restore target in
/// PostgreSQL's form with a non-UTC offset; the row records the instant in UTC,
/// a rerun spelling it in RFC 3339 is the same horizon, and a value
/// PostgreSQL cannot read writes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn raise_works_on_a_backup_from_before_the_barrier_table() -> Result<()> {
    let log = TestLog::create(
        SUITE,
        "raise_works_on_a_backup_from_before_the_barrier_table",
    )?;
    let tmp = tempfile::Builder::new().prefix("ah-hubha-").tempdir_in("/tmp")?;
    let root = canonical_root(&tmp)?;
    let cluster = HubCluster::create(&root, &log, NODE_LEASE_TTL).await?;
    let outcome = async {
        // A read-only home, as the database manager's service user has.
        let home = root.join("hook-home");
        std::fs::create_dir_all(&home)?;
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o555))?;
        }
        let pool = cluster.pool().await?;
        // Migrate fully (any command opens the database migrated).
        let (code, stderr) = restore_barrier(&cluster, &home, &["status"])?;
        ensure!(code == 0, "status on a fresh hub: {code} {stderr}");
        // Stand for a backup from before migration 20261210100600.
        sqlx::query("DROP TABLE restore_barriers").execute(&pool).await?;
        sqlx::query("DELETE FROM ah_schema_migrations WHERE version = 20261210100600")
            .execute(&pool)
            .await?;

        let (code, stderr) = restore_barrier(
            &cluster,
            &home,
            &[
                "raise",
                "--restore-id",
                "restore-0",
                "--horizon",
                "not-a-time",
            ],
        )?;
        ensure!(
            code == 1 && stderr.contains("not-a-time"),
            "an unreadable horizon fails the hook: {code} {stderr}"
        );
        let raise = [
            "raise",
            "--restore-id",
            "restore-1",
            "--horizon",
            "2026-12-01 02:00:00+02",
        ];
        let (code, stderr) = restore_barrier(&cluster, &home, &raise)?;
        ensure!(code == 0, "raise on a pre-table backup: {code} {stderr}");
        let horizons: Vec<String> =
            sqlx::query_scalar("SELECT restored_horizon FROM restore_barriers")
                .fetch_all(&pool)
                .await?;
        ensure!(
            horizons == ["2026-12-01T00:00:00.000000Z"],
            "one row, written after the migration, at the instant in UTC: {horizons:?}"
        );

        let (code, stderr) = restore_barrier(&cluster, &home, &["status"])?;
        ensure!(code == 4, "status while closed exits 4: {code} {stderr}");
        let (code, stderr) = restore_barrier(&cluster, &home, &raise)?;
        ensure!(code == 0, "the hook's rerun is a no-op: {code} {stderr}");
        let (code, stderr) = restore_barrier(
            &cluster,
            &home,
            &[
                "raise",
                "--restore-id",
                "restore-1",
                "--horizon",
                "2026-12-01T00:00:00Z",
            ],
        )?;
        ensure!(
            code == 0,
            "the same instant in RFC 3339 is the same horizon: {code} {stderr}"
        );
        // The module's documented example, exactly as written, on its own
        // restore (emptying the table stands for another restored database).
        sqlx::query("DELETE FROM restore_barriers").execute(&pool).await?;
        let (code, stderr) = restore_barrier(
            &cluster,
            &home,
            &[
                "raise",
                "--restore-id",
                "restore-m",
                "--horizon",
                "2026-12-01 10:15:00+00",
            ],
        )?;
        ensure!(code == 0, "the module's example horizon: {code} {stderr}");
        let horizons: Vec<String> =
            sqlx::query_scalar("SELECT restored_horizon FROM restore_barriers")
                .fetch_all(&pool)
                .await?;
        ensure!(
            horizons == ["2026-12-01T10:15:00.000000Z"],
            "the module's example, in UTC: {horizons:?}"
        );
        sqlx::query("DELETE FROM restore_barriers").execute(&pool).await?;
        let (code, stderr) = restore_barrier(&cluster, &home, &raise)?;
        ensure!(code == 0, "restore-1 raised again: {code} {stderr}");
        let (code, stderr) = restore_barrier(
            &cluster,
            &home,
            &["raise", "--restore-id", "restore-1", "--horizon", "latest"],
        )?;
        ensure!(
            code == 3
                && stderr.contains("2026-12-01T00:00:00.000000Z")
                && stderr.contains("latest"),
            "a rerun at another horizon is refused naming both: {code} {stderr}"
        );
        let (code, stderr) = restore_barrier(
            &cluster,
            &home,
            &["raise", "--restore-id", "restore-2", "--horizon", "latest"],
        )?;
        ensure!(
            code == 3 && stderr.contains("restore-1"),
            "another restore is refused while one is closed: {code} {stderr}"
        );
        let (code, stderr) = restore_barrier(
            &cluster,
            &home,
            &["approve", "--restore-id", "restore-1", "--operator", "ops"],
        )?;
        ensure!(
            code == 3,
            "approval before reconciliation is refused: {code} {stderr}"
        );

        // The reconciler's records, as a pass writes them: one account
        // inventoried, Nomad on its default endpoint deferred.
        use ah_local_db::restore_barriers::InventoryOutcome;
        let barrier = ah_local_db::RestoreBarrierStore::new(&pool);
        let refused = "inventory failed: connection refused at http://127.0.0.1:4646";
        barrier.record_inventory("aws-ec2", InventoryOutcome::Inventoried).await?;
        barrier
            .record_inventory("nomad-job", InventoryOutcome::Deferred { reason: refused })
            .await?;
        let accounts = ["aws-ec2".to_string(), "nomad-job".to_string()];
        ensure!(
            barrier.mark_reconciled(&accounts).await?.is_empty(),
            "deferred: unreconciled"
        );
        let (code, out) = restore_barrier(&cluster, &home, &["status"])?;
        ensure!(
            code == 4
                && out.contains(refused)
                && out.contains(
                    "ah server restore-barrier exclude --restore-id restore-1 --account nomad-job"
                ),
            "status shows the deferral's reason and the remedy: {code} {out}"
        );
        let exclude = |restore: &'static str, account: &'static str| {
            [
                "exclude",
                "--restore-id",
                restore,
                "--account",
                account,
                "--operator",
                "ops",
                "--note",
                "no Nomad in this deployment",
            ]
        };
        let (code, out) = restore_barrier(&cluster, &home, &exclude("restore-9", "nomad-job"))?;
        ensure!(code == 3, "another restore id is refused: {code} {out}");
        let (code, out) = restore_barrier(&cluster, &home, &exclude("restore-1", "gcp-compute"))?;
        ensure!(
            code == 3 && out.contains("gcp-compute"),
            "an account the reconciler never recorded is refused: {code} {out}"
        );
        let (code, out) = restore_barrier(&cluster, &home, &exclude("restore-1", "aws-ec2"))?;
        ensure!(
            code == 0 && out.contains("already-inventoried"),
            "an inventoried account is a no-op: {code} {out}"
        );
        let (code, out) = restore_barrier(&cluster, &home, &exclude("restore-1", "nomad-job"))?;
        ensure!(
            code == 0 && out.contains("excluded"),
            "the exclusion lands: {code} {out}"
        );
        let (code, out) = restore_barrier(&cluster, &home, &["status"])?;
        ensure!(
            code == 4 && out.contains("nomad-job: excluded by ops"),
            "status shows the exclusion: {code} {out}"
        );
        // The reconciler's next pass: the exclusion counts.
        ensure!(
            barrier.mark_reconciled(&accounts).await? == ["restore-1".to_string()],
            "the excluded account counts toward reconciled"
        );
        let (code, out) = restore_barrier(
            &cluster,
            &home,
            &["approve", "--restore-id", "restore-1", "--operator", "ops"],
        )?;
        ensure!(
            code == 0,
            "the reconciled restore is approved: {code} {out}"
        );
        let (code, out) = restore_barrier(&cluster, &home, &exclude("restore-1", "nomad-job"))?;
        ensure!(code == 3, "an approved row is refused: {code} {out}");
        Ok(())
    }
    .await;
    cluster.shutdown().await;
    outcome
}
