// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Long-lived Agent Harbor REST server for the CodeTracer M7 GUI integration.
//!
//! This binary intentionally uses Agent Harbor's existing real-agent REST test
//! dependencies instead of implementing a test-only HTTP facade. CodeTracer
//! receives the printed base URL and creates tasks through the normal Agent
//! Harbor REST API; the server then spawns the scenario-backed ACP agent for
//! those GUI-created tasks and records normal session history.

use ah_rest_server::{Server, config::ServerConfig, mock_dependencies::RealAgentDependencies};
use anyhow::{Context, Result};
use std::io::Write;
use std::path::PathBuf;
use tempfile::TempDir;
use tokio::signal;

#[tokio::main]
async fn main() -> Result<()> {
    // Logs go to stderr, filtered by `RUST_LOG` (default `info`). Without a
    // subscriber the bridge's per-session diagnostics -- agent spawn, ACP
    // requests, terminal commands -- are silently dropped.
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        .try_init();

    let mut args = std::env::args().skip(1);
    let scenario_path = args
        .next()
        .map(PathBuf::from)
        .context("usage: codetracer_m7_rest_server <scenario-yaml> [log-dir]")?;
    let log_dir = args.next().map(PathBuf::from);
    if !scenario_path.exists() {
        anyhow::bail!(
            "CodeTracer M7 scenario file does not exist: {}",
            scenario_path.display()
        );
    }

    if let Some(log_dir) = log_dir {
        std::fs::create_dir_all(&log_dir)
            .with_context(|| format!("create log dir {}", log_dir.display()))?;
    }

    let working_dir = TempDir::new().context("create M7 REST server working directory")?;
    let mut config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("valid bind address"),
        enable_cors: true,
        ..Default::default()
    };
    config.database_path = ":memory:".to_string();

    let deps = RealAgentDependencies::new(config.clone(), working_dir.path().to_path_buf())
        .await
        .context("create real-agent REST dependencies for CodeTracer M7")?;
    let server = Server::with_state(config, deps.into_state())
        .await
        .context("create CodeTracer M7 REST server")?;
    let bound = server.bind().await.context("bind CodeTracer M7 REST server")?;
    let addr = bound.local_addr();
    let server_handle = tokio::spawn(async move {
        if let Err(error) = bound.serve().await {
            // Test binary: stderr write is the intended logging channel
            // (no structured logger is wired up; the orchestrator reads
            // stderr directly).
            #[allow(clippy::disallowed_methods)]
            {
                eprintln!("CodeTracer M7 Agent Harbor REST server error: {error}");
            }
        }
    });

    let base_url = format!("http://{addr}");
    #[allow(clippy::disallowed_methods)]
    {
        println!("AGENT_HARBOR_M7_BASE_URL={base_url}");
    }
    std::io::stdout().flush().context("flush Agent Harbor M7 base URL")?;
    #[allow(clippy::disallowed_methods)]
    {
        eprintln!(
            "CodeTracer M7 Agent Harbor REST server listening at {base_url}; scenario={}",
            scenario_path.display()
        );
    }

    signal::ctrl_c().await.context("waiting for shutdown signal")?;
    server_handle.abort();
    Ok(())
}
