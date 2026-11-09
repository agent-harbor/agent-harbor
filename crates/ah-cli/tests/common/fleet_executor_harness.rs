// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Enrolled executors of an `ah server start` hub, and the hub's own record of
//! where it placed a session and what state it is in (Self-Hosted-Fleet M14,
//! M15). Used by `fleet_launch_m14.rs` and `fleet_webui_m15.rs`, which include
//! it by path beside `oss_hub_harness.rs`.
//!
//! An executor is a real `ah server enrollment-agent` enrolled through
//! `ah login --bootstrap-token-file` with a freshly minted bootstrap token; the only stand-in
//! is the agent binary it finds on its `PATH`, a script named after the agent
//! that records where it ran and then runs the test's body.

#![allow(dead_code)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};

use crate::oss_hub_harness::{self, ChildGuard, ExecutorHost, Hub, TestLog, server_db};

/// The agent every launch asks for; each executor's stand-in is named so.
pub const AGENT: &str = "claude";

/// A placed session reaching its executor and running there on a loaded host.
pub const RUN_TIMEOUT: Duration = Duration::from_secs(240);

// =============================================================================
// Executors
// =============================================================================

/// One enrolled, connected executor of the hub.
pub struct Enrolled {
    pub executor_id: String,
    /// Where its stand-in agent records each run (one line per run).
    pub marker: PathBuf,
    /// Its enrollment daemon's own log.
    pub daemon_log: PathBuf,
    /// The directory its sessions' recorder sockets are bound in.
    pub socket_dir: PathBuf,
    /// The root its scratch workspaces are created under.
    pub scratch_root: PathBuf,
    pub _daemon: ChildGuard,
}

/// The stand-in agent script: record `<display id>\t<$PWD>\t<pwd -P>` in
/// `marker`, then run `body`. A `--version` probe (the hub's own launcher asks
/// before it runs the agent) is answered and not recorded.
pub fn stand_in_agent(display_id: &str, marker: &Path, body: &str) -> String {
    format!(
        "#!/bin/sh\ncase \"$1\" in --version) echo '1.0.0 (Claude Code)'; exit 0;; esac\nprintf '%s\\t%s\\t%s\\n' '{display_id}' \"$PWD\" \"$(pwd -P)\" >> '{}'\n{body}\n",
        marker.display()
    )
}

/// `PATH` with `bin_dir` first.
pub fn path_with(bin_dir: &Path) -> OsString {
    let mut path = OsString::from(bin_dir.as_os_str());
    if let Some(inherited) = std::env::var_os("PATH") {
        path.push(":");
        path.push(inherited);
    }
    path
}

/// Enroll an executor with a freshly minted token, start its enrollment
/// daemon with the stand-in agent running `body` (and `manifest`, when
/// given), and wait until the hub holds its gateway lease.
pub async fn enroll(
    hub: &Hub,
    root: &Path,
    display_id: &str,
    body: &str,
    manifest: Option<&str>,
    log: &mut TestLog,
) -> Result<Enrolled> {
    let host = ExecutorHost::under(root, display_id)?;
    let (token, executor_id) = hub.mint_token(display_id).await?;
    let token_file = root.join(format!("{display_id}.token"));
    std::fs::write(&token_file, format!("{token}\n"))?;
    host.enroll_install(hub, &token_file, log)?;

    let bin_dir = root.join(display_id).join("bin");
    std::fs::create_dir_all(&bin_dir)?;
    let marker = root.join(format!("{display_id}.ran"));
    ah_test_process_tree::write_executable(
        bin_dir.join(AGENT),
        stand_in_agent(display_id, &marker, body),
    )?;
    // Short and private: a Unix socket path is at most 108 bytes.
    let socket_dir = oss_hub_harness_socket_dir(display_id)?;
    let scratch_root = root.join(display_id).join("scratch");
    let manifest_path = root.join(format!("{display_id}.features.yaml"));
    if let Some(contents) = manifest {
        std::fs::write(&manifest_path, contents)?;
    }
    let label = format!("enrollment-agent-{display_id}");
    // The path `spawn_daemon` gives the daemon's `AH_LOG_FILE`.
    let daemon_log = log.process_log(&label);
    let daemon = host.spawn_daemon(
        log,
        &label,
        &[
            ("PATH", path_with(&bin_dir)),
            (
                "AH_EXECUTOR_FEATURES_MANIFEST",
                manifest_path.into_os_string(),
            ),
            // The operator's served roots (Executor-Enrollment.md §6.9): the
            // placed sessions' working directories are under the test root.
            ("AH_EXECUTOR_WORKSPACE_ROOTS", root.as_os_str().to_owned()),
            ("AH_SOCKET_DIR", socket_dir.clone().into_os_string()),
            (
                "AH_SCRATCH_WORKSPACES_DIR",
                scratch_root.clone().into_os_string(),
            ),
        ],
    )?;
    oss_hub_harness::wait_for_connection(&hub.db_path, &executor_id, None, 0, log).await?;
    Ok(Enrolled {
        executor_id,
        marker,
        daemon_log,
        socket_dir,
        scratch_root,
        _daemon: daemon,
    })
}

/// A fresh short directory under `/tmp` for one executor's recorder sockets.
pub fn oss_hub_harness_socket_dir(label: &str) -> Result<PathBuf> {
    let dir = tempfile::Builder::new()
        .prefix(&format!("shf-{}-", &label[..label.len().min(8)]))
        .tempdir_in("/tmp")?
        .keep();
    Ok(std::fs::canonicalize(&dir)?)
}

/// The runs an executor's stand-in recorded: `(display id, $PWD, pwd -P)`.
pub fn runs(marker: &Path) -> Vec<(String, String, String)> {
    std::fs::read_to_string(marker)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(3, '\t');
            Some((
                fields.next()?.to_string(),
                fields.next()?.to_string(),
                fields.next()?.to_string(),
            ))
        })
        .collect()
}

/// Wait until `executor`'s stand-in has run `expected` times.
pub async fn wait_for_runs(executor: &Enrolled, expected: usize, log: &TestLog) -> Result<()> {
    let deadline = Instant::now() + RUN_TIMEOUT;
    while runs(&executor.marker).len() < expected {
        ensure!(
            Instant::now() < deadline,
            "executor {} never ran its placed session (runs={:?}); {}",
            executor.executor_id,
            runs(&executor.marker),
            log.context()
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    Ok(())
}

// =============================================================================
// The hub's own record
// =============================================================================

/// The executor the hub placed `session_id` on.
pub async fn placed_executor(db_path: &Path, session_id: &str) -> Result<Option<String>> {
    let pool = server_db(db_path).await?;
    let row: Option<(String,)> =
        sqlx::query_as("SELECT executor_id FROM hosted_executor_assignments WHERE session_id = ?")
            .bind(session_id)
            .fetch_optional(&pool)
            .await
            .context("query hosted_executor_assignments")?;
    pool.close().await;
    Ok(row.map(|row| row.0))
}

/// The status the hub records for `session_id`.
pub async fn hub_status(db_path: &Path, session_id: &str) -> Result<Option<String>> {
    let pool = server_db(db_path).await?;
    let row: Option<(String,)> = sqlx::query_as("SELECT status FROM sessions WHERE id = ?")
        .bind(session_id)
        .fetch_optional(&pool)
        .await
        .context("query session status")?;
    pool.close().await;
    Ok(row.map(|row| row.0))
}

/// Wait until the hub records `session_id` in a status `accept` takes; fail
/// on a terminal status it does not take.
pub async fn wait_for_status(
    hub: &Hub,
    session_id: &str,
    accept: impl Fn(&str) -> bool,
    log: &mut TestLog,
) -> Result<String> {
    let deadline = Instant::now() + RUN_TIMEOUT;
    let mut last = None;
    while Instant::now() < deadline {
        match hub_status(&hub.db_path, session_id).await? {
            Some(status) if accept(&status) => {
                log.record(format!("session {session_id} is {status}"));
                return Ok(status);
            }
            Some(status) if matches!(status.as_str(), "failed" | "cancelled" | "stopped") => {
                bail!("session {session_id} ended {status}; {}", log.context())
            }
            other => last = other,
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    bail!(
        "session {session_id} never reached the expected status (last {last:?}); {}",
        log.context()
    )
}
