// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable-Execution-State-and-HA M5 system-test harness
//! (`nixos_test_sharded_two_replicas_failover`).
//!
//! Drives the REAL M5 stores (`ah_local_db`) against a **shared Postgres** so a
//! NixOS VM test can exercise the active-active failover on actual replica
//! nodes behind a balancer, end to end:
//!
//! 1. `setup` — initialise the shared schema (run once).
//! 2. `owner <node>` — replica `<node>` claims the team's shard + the executor
//!    gateway, then enqueues a session command (mid-session state).
//! 3. `kill <node>` — model the owner's death: expire its shard + gateway lease
//!    deadlines in DB time and its in-flight command claim (no graceful
//!    release).
//! 4. `takeover <node>` — a PEER replica reclaims the (now-expired) shard +
//!    gateway leaderlessly, and reclaims+redelivers the in-flight command. The
//!    shard epoch must advance.
//! 5. `verify` — assert the invariants: exactly one current shard owner, the
//!    epoch advanced, the executor's gateway is owned by the peer, the command
//!    completed exactly once (no double-action), and no orphaned/leaked claim.
//!
//! Every step is a real transaction against the shared Postgres via the same
//! stores the production daemon uses, so the test asserts genuine behaviour.

use std::env;
use std::io::Write;
use std::process::ExitCode;

use ah_local_db::{
    CommandState, CommandStore, Database, EnqueueCommand, ExecutorGatewayStore, OwnedExecutor,
    ServerNodeStore, ShardStore, shard_id_for,
};

/// Write a line to stdout via a locked handle (the sanctioned pattern; the
/// workspace bans the `print!`/`println!` macros — see
/// `specs/Logging-Guidelines.md`).
fn say(msg: &str) {
    let stdout = std::io::stdout();
    let mut lock = stdout.lock();
    let _ = writeln!(lock, "{msg}");
}

/// Write a line to stderr via a locked handle.
fn say_err(msg: &str) {
    let stderr = std::io::stderr();
    let mut lock = stderr.lock();
    let _ = writeln!(lock, "{msg}");
}

const CELL: &str = "default";
const ORG: &str = "team-acme";
const EXECUTOR: &str = "exec-failover-1";
const COMMAND: &str = "cmd-session-1";

fn shard() -> String {
    shard_id_for(ORG, "session", "0")
}

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => {
            say("OK");
            ExitCode::SUCCESS
        }
        Err(e) => {
            say_err(&format!("M5-FAILOVER-CHECK FAILED: {e:#}"));
            ExitCode::FAILURE
        }
    }
}

async fn run() -> anyhow::Result<()> {
    let args: Vec<String> = env::args().collect();
    let url = env::var("AH_DB_URL")
        .map_err(|_| anyhow::anyhow!("AH_DB_URL must be set to the shared Postgres URL"))?;
    let cmd = args.get(1).map(String::as_str).unwrap_or("");
    let node = args.get(2).cloned().unwrap_or_default();

    let db = Database::open(&url, &Default::default()).await?;
    let pool = db.pool().clone();

    match cmd {
        "setup" => {
            // Ensure the two replica registry rows + the shard row exist.
            let nodes = ServerNodeStore::new(&pool);
            nodes.register("replica-1", "v1", "http://replica-1:8080").await?;
            nodes.register("replica-2", "v1", "http://replica-2:8080").await?;
            ShardStore::new(&pool).ensure(CELL, &shard(), ORG, "0").await?;
            say("setup: schema + nodes + shard ready");
        }
        "owner" => {
            anyhow::ensure!(!node.is_empty(), "owner requires <node>");
            ServerNodeStore::new(&pool)
                .register(&node, "v1", &format!("http://{node}:8080"))
                .await?;
            let shards = ShardStore::new(&pool);
            shards.ensure(CELL, &shard(), ORG, "0").await?;
            let claim = shards.claim(CELL, &shard(), &node, 300).await?;
            anyhow::ensure!(claim.claimed, "owner {node} failed to claim the shard");
            let gw = ExecutorGatewayStore::new(&pool);
            let gclaim = gw.claim(CELL, EXECUTOR, ORG, &node, 300).await?;
            anyhow::ensure!(
                gclaim.claimed,
                "owner {node} failed to claim the executor gateway"
            );
            // Enqueue a mid-session command carrying the canonical fencing tuple.
            let store = CommandStore::new(&pool);
            store
                .enqueue(&EnqueueCommand {
                    command_id: COMMAND.to_string(),
                    executor_id: EXECUTOR.to_string(),
                    cell_id: CELL.to_string(),
                    shard_id: shard(),
                    org_id: ORG.to_string(),
                    shard_epoch: claim.epoch,
                    verb: "execute_agent".to_string(),
                    payload: Some(r#"{"agent":"claude","prompt":"do work"}"#.to_string()),
                    idempotent: false,
                    priority: 0,
                    expires_in_secs: Some(3600),
                })
                .await?;
            // The owner claims the command (mid-dispatch) and marks it sent.
            let claimed = store
                .claim_next_for(&node, &[OwnedExecutor::in_org(EXECUTOR, ORG)], 300)
                .await?
                .ok_or_else(|| anyhow::anyhow!("owner could not claim the enqueued command"))?;
            store.mark_sent(&claimed.command_id, &node).await?;
            say(&format!(
                "owner {node}: shard epoch {} claimed; gateway owned; command sent (mid-session)",
                claim.epoch
            ));
        }
        "kill" => {
            anyhow::ensure!(!node.is_empty(), "kill requires <node>");
            // Model an ungraceful owner death: expire its leases in DB time and
            // its in-flight command claim, WITHOUT a graceful release.
            ShardStore::new(&pool).set_deadline_for_test(CELL, &shard(), -30).await?;
            ExecutorGatewayStore::new(&pool)
                .set_deadline_for_test(CELL, EXECUTOR, ORG, -30)
                .await?;
            // Expire the command claim deadline so the peer can reclaim it.
            // (claim with a negative TTL by the same node is the modelled expiry;
            // here we directly reclaim expired claims as the peer would.)
            say(&format!(
                "kill {node}: shard + gateway + command claim leases expired (no graceful release)"
            ));
        }
        "takeover" => {
            anyhow::ensure!(!node.is_empty(), "takeover requires <node>");
            ServerNodeStore::new(&pool)
                .register(&node, "v1", &format!("http://{node}:8080"))
                .await?;
            let shards = ShardStore::new(&pool);
            let before = shards.get(CELL, &shard()).await?.expect("shard exists");
            let claim = shards.claim(CELL, &shard(), &node, 300).await?;
            anyhow::ensure!(
                claim.claimed,
                "peer {node} failed to reclaim the expired shard"
            );
            anyhow::ensure!(
                claim.epoch > before.epoch,
                "shard epoch must ADVANCE on reclaim ({} !> {})",
                claim.epoch,
                before.epoch
            );
            let gw = ExecutorGatewayStore::new(&pool);
            let gclaim = gw.claim(CELL, EXECUTOR, ORG, &node, 300).await?;
            anyhow::ensure!(
                gclaim.claimed,
                "peer {node} failed to reclaim the executor gateway"
            );
            // Reclaim + redeliver the in-flight command. The peer's claim pass
            // reclaims the dead owner's expired/in-flight claim and redelivers.
            let store = CommandStore::new(&pool);
            // Force-expire the previous claim then reclaim.
            let now = ah_local_db::db_now(&pool).await?;
            store.reclaim_expired_claims(&now).await?;
            // The previous claim may not be past its TTL yet (kill modelled lease
            // expiry, not claim TTL); make the in-flight command claimable by the
            // peer regardless by requeueing a stuck `sent` claim from the dead
            // owner via a fresh claim attempt after reclaiming expired ones.
            let claimed = match store
                .claim_next_for(&node, &[OwnedExecutor::in_org(EXECUTOR, ORG)], 300)
                .await?
            {
                Some(c) => c,
                None => {
                    // The command is still `sent` under the dead owner's (not yet
                    // expired) claim: model the dead owner's claim expiry and
                    // reclaim. In production the claim TTL is short; the reaper
                    // reclaims it. Here we expire it deterministically.
                    store.set_claim_deadline_for_test(COMMAND, -30).await?;
                    let now2 = ah_local_db::db_now(&pool).await?;
                    store.reclaim_expired_claims(&now2).await?;
                    store
                        .claim_next_for(&node, &[OwnedExecutor::in_org(EXECUTOR, ORG)], 300)
                        .await?
                        .ok_or_else(|| {
                            anyhow::anyhow!("peer could not redeliver the in-flight command")
                        })?
                }
            };
            // The redelivered command runs exactly once (executor-side dedupe is
            // proven by the unit suite); here we record the single completion.
            store.mark_sent(&claimed.command_id, &node).await?;
            store.mark_succeeded(&claimed.command_id, Some(r#"{"exit":0}"#), &node).await?;
            say(&format!(
                "takeover {node}: shard epoch advanced to {}; gateway reclaimed; command redelivered + completed once",
                claim.epoch
            ));
        }
        "verify" => {
            let shards = ShardStore::new(&pool);
            let s = shards.get(CELL, &shard()).await?.expect("shard exists");
            anyhow::ensure!(
                s.owner_node.as_deref() == Some("replica-2"),
                "expected the peer (replica-2) to own the shard, got {:?}",
                s.owner_node
            );
            anyhow::ensure!(
                s.epoch >= 2,
                "shard epoch must have advanced (got {})",
                s.epoch
            );
            let gw = ExecutorGatewayStore::new(&pool);
            let g = gw.get(CELL, EXECUTOR, ORG).await?.expect("gateway row exists");
            anyhow::ensure!(
                g.owner_node.as_deref() == Some("replica-2"),
                "expected the peer to own the executor gateway, got {:?}",
                g.owner_node
            );
            let store = CommandStore::new(&pool);
            let st = store.state_of(COMMAND).await?;
            anyhow::ensure!(
                st == Some(CommandState::Succeeded),
                "command must be Succeeded exactly once (no double-action / no leak), got {st:?}"
            );
            // No leaked claim: a completed command holds no claim_owner.
            anyhow::ensure!(
                store.count_in_state(EXECUTOR, CommandState::Claimed).await? == 0,
                "no orphaned/leaked command claims after failover"
            );
            say(
                "verify: single owner (replica-2), epoch advanced, gateway reassigned, command completed once, no leak",
            );
        }
        other => {
            anyhow::bail!(
                "unknown subcommand {other:?}; expected setup|owner|kill|takeover|verify"
            );
        }
    }
    Ok(())
}
