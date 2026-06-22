// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Platform **M0** minimal-hosted-cell multi-node harness
//! (`ah-m0-hosted-cell-check`).
//!
//! This binary is the in-VM driver for the `ah-m0-hosted-cell-test` NixOS VM
//! test (the verification entry `minimal_hosted_cell_incus_harness`). It stands
//! up the FOUR runtime components of a *minimal hosted cell* — one per
//! subcommand — against the REAL production code, on the same multi-node
//! NixOS-in-Incus topology the durable-HA M5/M8 harnesses use (an HA Postgres
//! pair behind a balancer + replica nodes). The NixOS test composes the
//! components across nodes and injects the Postgres failover.
//!
//! Each subcommand exercises real production paths, never a reimplementation:
//!
//! - `api-replica` — boots ONE API replica through the PRODUCTION hosted-cell
//!   boot path [`ah_platform_api::hosted_cell::boot_hosted_cell_in`] against the
//!   forced-RLS PostgreSQL. That path applies the single authoritative platform
//!   schema (tables + forced-RLS + the four-role layer), runs the boot assertion
//!   [`ah_platform_api::security::assert_hosted_db_safe_in`] (fail-closed unless
//!   tenant isolation is real), then composes the API replica. The replica then
//!   serves the public catalog route through its own non-superuser `ah_request`
//!   pool — RLS genuinely enforced against the serving role. This is the SAME
//!   path the in-process `minimal_hosted_cell_composes_early` system test uses,
//!   here run on a real multi-node Postgres reached THROUGH the balancer.
//!
//! - `exec-ingress` — stands up the executor gateway on the SEPARATE L4 (UDP,
//!   QUIC / TCP-fallback) exec ingress. It binds the REAL fenced executor
//!   serving path [`ah_cli::server::pull_rpc_dispatcher::serve_connection_fenced`]
//!   on a QUIC endpoint (the production fleet-ingress transport — see
//!   `ah_cli::agent::access_point`'s fleet QUIC service), connects an executor
//!   over that L4 channel, registers the connection in the production
//!   [`ah_rest_server::executor_presence::ExecutorPresenceRegistry`], then runs
//!   the REAL command-dispatch worker
//!   [`ah_cli::agent::command_dispatch_worker::drain_once`] to deliver one
//!   session command over the connection. It asserts the command was delivered
//!   over the L4 ingress AND that the HTTP route carries NO executor traffic
//!   (the gateway holds the connection; a peer with no L4 connection delivers
//!   nothing). This mirrors the durable-HA verification "executors connect over
//!   exec ingress via L4 UDP/TCP-fallback; HTTP Worker route does not carry
//!   executor QUIC traffic".
//!
//! - `per-session-vm` — launches ONE genuine per-session microVM. It first runs
//!   the PRODUCTION per-session isolation decision
//!   [`ah_cli::agent::session_isolation::decide_isolation`] (the conservative
//!   default MUST yield a fresh per-session boundary), then gates on the
//!   PRODUCTION KVM-availability check
//!   [`ah_vm::backends::qemu_kvm::QemuKvmOrchestrator::is_available`], and boots
//!   a REAL QEMU/KVM microVM (its own kernel, its own PID/network namespace = a
//!   genuine isolation boundary). The session's workload runs inside that VM and
//!   writes a per-session marker to a host-shared channel; the harness asserts
//!   the workload ran inside its own VM (separate from the executor node's
//!   kernel). When nested KVM is genuinely unavailable the subcommand reports
//!   that precisely (it does NOT fake isolation).
//!
//! - `failover-recheck` — the Postgres failover smoke. After the NixOS test
//!   promotes the standby + re-points the balancer, this re-proves forced RLS
//!   still holds on the recovered DB
//!   [`ah_platform_api::hosted_cell::recheck_hosted_db_safe_in`] and the API
//!   replica keeps serving the public catalog route — the same
//!   "survives a Postgres failover smoke" property the in-process M0d system
//!   test asserts, here against the promoted multi-node primary.
//!
//! The shared Postgres URL is provided in `AH_DB_URL` (forced-RLS platform DB,
//! reached through the balancer) exactly as the M5/M8 harnesses pass it. The
//! per-run-unique PostgreSQL schema + role suffix lets the harness run several
//! times against the same DB without colliding (the M8 convention).

mod components;

use std::env;
use std::io::Write;
use std::process::ExitCode;

/// Write a line to stdout via a locked handle (the workspace bans the
/// `print!`/`println!` macros — see `specs/Public/Logging-Guidelines.md`).
pub(crate) fn say(msg: &str) {
    let stdout = std::io::stdout();
    let mut lock = stdout.lock();
    let _ = writeln!(lock, "{msg}");
}

fn say_err(msg: &str) {
    let stderr = std::io::stderr();
    let mut lock = stderr.lock();
    let _ = writeln!(lock, "{msg}");
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => {
            say("OK");
            ExitCode::SUCCESS
        }
        Err(e) => {
            say_err(&format!("M0-HOSTED-CELL-CHECK FAILED: {e:#}"));
            ExitCode::FAILURE
        }
    }
}

async fn run() -> anyhow::Result<()> {
    let args: Vec<String> = env::args().collect();
    let cmd = args.get(1).map(String::as_str).unwrap_or("");

    match cmd {
        "api-replica" => components::api_replica::boot_and_serve(&db_url()?).await,
        "exec-ingress" => components::exec_ingress::serve_over_l4(&db_url()?).await,
        "per-session-vm" => components::per_session_vm::launch_per_session_microvm().await,
        "failover-recheck" => components::api_replica::failover_recheck(&db_url()?).await,
        "all" => {
            // A single-node convenience pass: API replica boot + serve, exec
            // ingress over L4, and the per-session microVM. The Postgres
            // failover (`failover-recheck`) is driven separately by the NixOS
            // test AFTER it promotes the standby, so it is not part of `all`.
            components::api_replica::boot_and_serve(&db_url()?).await?;
            components::exec_ingress::serve_over_l4(&db_url()?).await?;
            components::per_session_vm::launch_per_session_microvm().await?;
            Ok(())
        }
        other => anyhow::bail!(
            "unknown subcommand {other:?}; expected one of: \
             api-replica | exec-ingress | per-session-vm | failover-recheck | all"
        ),
    }
}

/// The shared forced-RLS Postgres URL (reached through the balancer), provided
/// by the NixOS test as `AH_DB_URL` — the same env var the M5/M8 harnesses use.
fn db_url() -> anyhow::Result<String> {
    env::var("AH_DB_URL")
        .map_err(|_| anyhow::anyhow!("AH_DB_URL must be set to the shared forced-RLS Postgres URL"))
}
