// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared utilities for integration tests

use crate::AgentBinary;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

/// Resolve the `llm-api-proxy` binary path for tests.
///
/// SC23 B1 follow-up: Cargo's `cargo nextest run -p <crate>` does *not*
/// automatically build sibling-package binaries that the crate-under-
/// test shells out to.  Tests can either:
///
/// 1. Find an existing build at the workspace `target/<profile>/`
///    directory (the common case during interactive iteration).
/// 2. Honour `AH_LLM_API_PROXY_BIN` / `LLM_API_PROXY` env overrides for
///    CI runners that publish a pre-built artifact.
/// 3. Fall back to a hermetic on-demand `cargo build -p llm-api-proxy
///    --bin llm-api-proxy` (same pattern as
///    `tests/e2e-tests/acp-client-runs-scenario/src/workspace_binaries.
///    rs`).
///
/// The result is memoised in a `OnceLock` so concurrent tests don't
/// race on the cargo build step.
pub fn llm_api_proxy_bin() -> PathBuf {
    static CACHED: OnceLock<PathBuf> = OnceLock::new();
    CACHED
        .get_or_init(|| {
            if let Some(p) = env_override() {
                return p;
            }
            if let Some(p) = find_in_target_dir() {
                return p;
            }
            build_via_cargo()
                .expect("failed to build llm-api-proxy on-demand for ah-agents integration tests")
        })
        .clone()
}

fn env_override() -> Option<PathBuf> {
    for var in ["AH_LLM_API_PROXY_BIN", "LLM_API_PROXY"] {
        if let Ok(v) = std::env::var(var) {
            let trimmed = v.trim();
            if !trimmed.is_empty() && Path::new(trimmed).is_file() {
                return Some(PathBuf::from(trimmed));
            }
        }
    }
    None
}

fn workspace_target_dir() -> PathBuf {
    if let Some(p) = std::env::var_os("CARGO_TARGET_DIR") {
        let p = PathBuf::from(p);
        if p.is_absolute() {
            return p;
        }
    }
    // The crate lives at <workspace>/crates/ah-agents; the workspace
    // target dir is at <workspace>/target.
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target")
}

fn executable_name() -> &'static str {
    if cfg!(windows) {
        "llm-api-proxy.exe"
    } else {
        "llm-api-proxy"
    }
}

fn find_in_target_dir() -> Option<PathBuf> {
    let base = workspace_target_dir();
    for profile in ["debug", "release"] {
        let candidate = base.join(profile).join(executable_name());
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn build_via_cargo() -> Result<PathBuf, String> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let status = Command::new(&cargo)
        .args(["build", "-p", "llm-api-proxy", "--bin", "llm-api-proxy"])
        .current_dir(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .status()
        .map_err(|e| format!("spawning cargo build for llm-api-proxy: {e}"))?;
    if !status.success() {
        return Err(format!("cargo build for llm-api-proxy failed: {status}"));
    }
    find_in_target_dir().ok_or_else(|| {
        format!(
            "cargo build succeeded but {} not found at any known target path",
            executable_name()
        )
    })
}

/// Start the Rust mock LLM API server for testing
/// Note: scenario_path is required - the mock server always uses scenario files for deterministic testing
pub fn start_mock_llm_api_server(
    port: u16,
    agent_binary: &AgentBinary,
    scenario_path: &str,
) -> Result<std::process::Child, std::io::Error> {
    Command::new(llm_api_proxy_bin())
        .arg("test-server")
        .arg("--port")
        .arg(port.to_string())
        .arg("--scenario-file")
        .arg(scenario_path)
        .arg("--agent-type")
        .arg(agent_binary.tools_profile())
        .arg("--agent-version")
        .arg(&agent_binary.version)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
}

/// Start the Rust mock LLM API server for testing (async version)
/// Note: scenario_path is required - the mock server always uses scenario files for deterministic testing
pub async fn start_mock_llm_api_server_async(
    port: u16,
    agent_binary: &AgentBinary,
    scenario_path: &str,
) -> Result<tokio::process::Child, std::io::Error> {
    tokio::process::Command::new(llm_api_proxy_bin())
        .arg("test-server")
        .arg("--port")
        .arg(port.to_string())
        .arg("--scenario-file")
        .arg(scenario_path)
        .arg("--agent-type")
        .arg(agent_binary.tools_profile())
        .arg("--agent-version")
        .arg(&agent_binary.version)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
}

/// Wait for the mock server to be ready by checking the health endpoint
pub fn wait_for_mock_server(port: u16, timeout_secs: u64) -> bool {
    let start = std::time::Instant::now();
    while start.elapsed().as_secs() < timeout_secs {
        if let Ok(resp) = ureq::get(&format!("http://127.0.0.1:{}/health", port)).call() {
            if resp.status() == 200 {
                return true;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    false
}
