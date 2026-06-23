// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable-Execution-State-and-HA **M8** fault-injection gate harness
//! (`ah-m8-faults-check`).
//!
//! Each subcommand is ONE M8 gate scenario, executed end to end against the
//! **REAL** durable-HA machinery — never a reimplementation:
//!
//! - the real `ah_local_db` stores (leases, operations outbox, shards, executor
//!   gateways, command queue, command journal, executor accepted-epoch fence,
//!   admission control, quarantine, session-event cursor);
//! - the real operations worker (`ah_cli::agent::operations_worker::drain_once`);
//! - the real reconciler (`ah_cli::agent::reconciler::Reconciler`, including its
//!   `quarantine_restore` / restore-runbook mode);
//!
//! against a shared PostgreSQL (the normative hosted backend; SQLite is
//! local-mode only, gate `ha_gates_run_on_postgres_not_sqlite`). A substrate
//! mock orchestrator (the in-process equivalent of `tests/mock-cloud/`) stands
//! in for the cloud API so provider create/delete/list/idempotency is exercised
//! without a real bill.
//!
//! The deterministic fault injectors are the NixOS test (kill -9 a worker /
//! gateway, nftables-partition a node from Postgres, promote a standby, restore
//! to a horizon, step the clock, saturate the connection budget, run mixed
//! schemas) PLUS the DB-time / epoch / claim-expiry primitives these stores
//! expose, so the property each gate names is a *demonstrated* property.
//!
//! Subcommands (one gate each):
//!   owner-dies-before-after
//!   gateway-dies-midcommand
//!   network-partition-split-owner
//!   db-failover-midflight
//!   db-restore-with-live-resources
//!   rolling-upgrade-mixed-schema
//!   capacity-envelope-slos
//!   cross-tenant-attack-matrix
//!   ha-gates-run-on-postgres
//!   all   (run every scenario in sequence against the same DB)

mod mock_cloud;
mod scenarios;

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

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => {
            say("OK");
            ExitCode::SUCCESS
        }
        Err(e) => {
            say_err(&format!("M8-FAULTS-CHECK FAILED: {e:#}"));
            ExitCode::FAILURE
        }
    }
}

async fn run() -> anyhow::Result<()> {
    let args: Vec<String> = env::args().collect();
    let cmd = args.get(1).map(String::as_str).unwrap_or("");
    let url = env::var("AH_DB_URL")
        .map_err(|_| anyhow::anyhow!("AH_DB_URL must be set to the shared Postgres URL"))?;

    match cmd {
        "owner-dies-before-after" => {
            scenarios::owner_dies_before_and_after_provider_create(&url).await
        }
        "gateway-dies-midcommand" => scenarios::gateway_dies_midcommand(&url).await,
        "network-partition-split-owner" => scenarios::network_partition_split_owner(&url).await,
        "db-failover-midflight" => scenarios::db_failover_midflight(&url).await,
        "db-restore-with-live-resources" => {
            scenarios::db_restore_with_live_cloud_resources(&url).await
        }
        "rolling-upgrade-mixed-schema" => {
            scenarios::rolling_upgrade_mixed_schema_replicas(&url).await
        }
        "capacity-envelope-slos" => {
            scenarios::capacity_envelope_slos_measured_under_load(&url).await
        }
        "cross-tenant-attack-matrix" => scenarios::cross_tenant_attack_matrix(&url).await,
        "ha-gates-run-on-postgres" => scenarios::ha_gates_run_on_postgres_not_sqlite(&url).await,
        "all" => {
            scenarios::ha_gates_run_on_postgres_not_sqlite(&url).await?;
            scenarios::owner_dies_before_and_after_provider_create(&url).await?;
            scenarios::gateway_dies_midcommand(&url).await?;
            scenarios::network_partition_split_owner(&url).await?;
            scenarios::db_failover_midflight(&url).await?;
            scenarios::db_restore_with_live_cloud_resources(&url).await?;
            scenarios::rolling_upgrade_mixed_schema_replicas(&url).await?;
            scenarios::capacity_envelope_slos_measured_under_load(&url).await?;
            scenarios::cross_tenant_attack_matrix(&url).await?;
            Ok(())
        }
        other => anyhow::bail!(
            "unknown subcommand {other:?}; expected one of: owner-dies-before-after | \
             gateway-dies-midcommand | network-partition-split-owner | db-failover-midflight | \
             db-restore-with-live-resources | rolling-upgrade-mixed-schema | capacity-envelope-slos | \
             cross-tenant-attack-matrix | ha-gates-run-on-postgres | all"
        ),
    }
}
