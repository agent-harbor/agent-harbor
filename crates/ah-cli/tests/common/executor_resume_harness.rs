// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The world of the Fleet-Session-Archive suites that resume a session on an
//! enrolled executor (`archived_resume_on_executor.rs`, FSA7;
//! `native_resume_on_executor.rs`, FSA7b): a temporary root with the
//! session's working directory, the real `ah` client run with an isolated
//! home, and real executors enrolled in a real hub (`oss_hub_harness.rs`).
//!
//! Including suites declare `mod oss_hub_harness;` and
//! `mod archived_session_fixture;` beside this module.

#![allow(dead_code)]

use ah_process_output::ReliableOutput;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, ensure};
use serde_json::Value;

use crate::archived_session_fixture::{BlockingProxy, ScenarioMockLlm};
use crate::oss_hub_harness::{self, ChildGuard, ExecutorHost, Hub, TestLog, ah_bin, server_db};

/// One test's world: a temporary root and the session's working directory (a
/// git repository, as the agents expect).
pub struct World {
    _tmp: tempfile::TempDir,
    pub root: PathBuf,
    pub work: PathBuf,
}

impl World {
    pub fn new() -> Result<Self> {
        let tmp = tempfile::tempdir()?;
        let root = std::fs::canonicalize(tmp.path())?;
        let work = root.join("work");
        std::fs::create_dir_all(&work)?;
        let git = Command::new("git")
            .args(["init", "-q", "--initial-branch=main"])
            .current_dir(&work)
            .reliable_output()?;
        ensure!(git.status.success(), "git init: {git:?}");
        Ok(Self {
            _tmp: tmp,
            root,
            work,
        })
    }

    /// `ah` with an isolated home and nothing but the system `PATH`.
    pub fn ah(
        &self,
        label: &str,
        args: &[&str],
        log: &mut TestLog,
    ) -> Result<std::process::Output> {
        let output = run_ah(&self.root, label, args, &log.process_log(label))?;
        log.record(format!(
            "ah {args:?}: {}\nstdout: {}\nstderr: {}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
        Ok(output)
    }

    /// The real client `ah <args>` from a machine with no agent, bounded by
    /// `timeout`, its outcome recorded in `log` under `what`.
    pub async fn client(
        &self,
        args: Vec<String>,
        timeout: std::time::Duration,
        what: &str,
        log: &mut TestLog,
    ) -> Result<std::process::Output> {
        let root = self.root.clone();
        let client_log = log.process_log("client");
        let output = tokio::time::timeout(
            timeout,
            tokio::task::spawn_blocking(move || {
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                run_ah(&root, "client", &args, &client_log)
            }),
        )
        .await
        .with_context(|| format!("{what} did not finish; {}", log.context()))???;
        log.record(format!(
            "{what}: {}\nstdout: {}\nstderr: {}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
        Ok(output)
    }
}

/// `ah <args>` with a home of its own under `root`, nothing but the system
/// `PATH`, and its log at `log_file`.
pub fn run_ah(
    root: &Path,
    label: &str,
    args: &[&str],
    log_file: &Path,
) -> Result<std::process::Output> {
    let home = root.join(format!("{label}-home"));
    std::fs::create_dir_all(&home)?;
    Command::new(ah_bin())
        .args(args)
        .current_dir(&home)
        .env_clear()
        .env("PATH", system_path())
        .env("HOME", &home)
        .env("AH_HOME", home.join(".ah"))
        .env("TMPDIR", &home)
        .env("AH_LOG_FILE", log_file)
        .env("RUST_LOG", "warn")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .reliable_output()
        .with_context(|| format!("run ah {args:?}"))
}

/// The system `PATH` with git, and no agent.
pub fn system_path() -> String {
    let mut parts = Vec::new();
    if let Ok(git) = which::which("git") {
        parts.push(git.parent().expect("git dir").display().to_string());
    }
    parts.extend(["/usr/bin".to_string(), "/bin".to_string()]);
    parts.join(":")
}

/// The environment of an executor that runs the real `claude` (at
/// `claude`) against the scenario mock LLM, with every proxy variable at the
/// refusing proxy.
pub fn claude_executor_env(
    claude: &Path,
    mock: &ScenarioMockLlm,
    proxy: &BlockingProxy,
) -> Result<Vec<(&'static str, OsString)>> {
    let mut env: Vec<(&str, OsString)> = proxy
        .env()
        .into_iter()
        .map(|(name, value)| (name, OsString::from(value)))
        .collect();
    env.extend([
        (
            "PATH",
            OsString::from(format!(
                "{}:{}",
                claude.parent().context("claude dir")?.display(),
                system_path()
            )),
        ),
        ("ANTHROPIC_BASE_URL", OsString::from(&mock.url)),
        (
            "ANTHROPIC_API_KEY",
            OsString::from("sk-ant-test-dummy-not-a-real-key"),
        ),
        (
            "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC",
            OsString::from("1"),
        ),
        ("DISABLE_AUTOUPDATER", OsString::from("1")),
        ("DISABLE_TELEMETRY", OsString::from("1")),
        ("DISABLE_ERROR_REPORTING", OsString::from("1")),
    ]);
    Ok(env)
}

/// The environment of an executor that runs the real `codex` (at `codex`)
/// against the scenario mock LLM, with its store at `codex_home` and every
/// proxy variable at the refusing proxy. Codex reaches the mock through a
/// model provider of its own, written to `codex_home/config.toml` (as
/// `session_resume_archived.rs` does).
pub fn codex_executor_env(
    codex: &Path,
    mock: &ScenarioMockLlm,
    proxy: &BlockingProxy,
    codex_home: &Path,
) -> Result<Vec<(&'static str, OsString)>> {
    std::fs::create_dir_all(codex_home)?;
    std::fs::write(
        codex_home.join("config.toml"),
        format!(
            "model = \"test-model\"\nmodel_provider = \"agent_harbor\"\n\
             [model_providers.agent_harbor]\nname = \"agent_harbor\"\n\
             base_url = \"{}/v1\"\nenv_key = \"OPENAI_API_KEY\"\nwire_api = \"responses\"\n\
             [features]\nresponses_websockets = false\nresponses_websockets_v2 = false\n",
            mock.url
        ),
    )?;
    let mut env: Vec<(&str, OsString)> = proxy
        .env()
        .into_iter()
        .map(|(name, value)| (name, OsString::from(value)))
        .collect();
    env.extend([
        (
            "PATH",
            OsString::from(format!(
                "{}:{}",
                codex.parent().context("codex dir")?.display(),
                system_path()
            )),
        ),
        ("CODEX_HOME", codex_home.as_os_str().to_owned()),
        ("OPENAI_API_KEY", OsString::from("test-fsa7b-key")),
    ]);
    Ok(env)
}

/// One enrolled, connected executor.
pub struct Enrolled {
    pub executor_id: String,
    /// Its Claude Code store (`CLAUDE_CONFIG_DIR`).
    pub claude_config: PathBuf,
    pub daemon: ChildGuard,
}

/// Enroll an executor with `env` (its `PATH`, its model endpoint) and wait
/// until the hub holds its gateway lease.
pub async fn enroll_executor(
    hub: &Hub,
    world: &World,
    display_id: &str,
    env: Vec<(&str, OsString)>,
    log: &mut TestLog,
) -> Result<Enrolled> {
    let host = ExecutorHost::under(&world.root, display_id)?;
    let (token, executor_id) = hub.mint_token(display_id).await?;
    let token_file = world.root.join(format!("{display_id}.token"));
    std::fs::write(&token_file, format!("{token}\n"))?;
    host.enroll_install(hub, &token_file, log)?;
    let claude_config = world.root.join(display_id).join("claude-config");
    std::fs::create_dir_all(&claude_config)?;
    let mut env = env;
    env.push(("CLAUDE_CONFIG_DIR", claude_config.clone().into_os_string()));
    // The operator's served roots (Executor-Enrollment.md §6.9): the
    // session's working directory is under the test's root, not under the
    // executor's home, and an executor refuses a cwd it does not serve.
    env.push((
        "AH_EXECUTOR_WORKSPACE_ROOTS",
        world.root.clone().into_os_string(),
    ));
    env.push((
        "TMPDIR",
        world.root.join(display_id).join("home").into_os_string(),
    ));
    let daemon = host.spawn_daemon(log, &format!("executor-{display_id}"), &env)?;
    oss_hub_harness::wait_for_connection(&hub.db_path, &executor_id, None, 0, log).await?;
    Ok(Enrolled {
        executor_id,
        claude_config,
        daemon,
    })
}

/// An authenticated `GET` of the hub's REST API.
pub async fn hub_get(hub: &Hub, path: &str) -> Result<reqwest::Response> {
    reqwest::Client::new()
        .get(format!("{}{path}", hub.rest_base()))
        .header("Authorization", format!("ApiKey {}", hub.api_key))
        .send()
        .await
        .with_context(|| format!("GET {path}"))
}

/// `(health, attributes)` of each `executor_features` row the hub recorded
/// for `executor_id` under `feature`.
pub async fn recorded_feature(
    db_path: &Path,
    executor_id: &str,
    feature: &str,
) -> Result<Vec<(String, Value)>> {
    let pool = server_db(db_path).await?;
    let rows: Vec<(String, Vec<u8>)> = sqlx::query_as(
        "SELECT health, attributes FROM executor_features WHERE executor_id = ? AND feature_name = ?",
    )
    .bind(executor_id)
    .bind(feature)
    .fetch_all(&pool)
    .await
    .context("query executor_features")?;
    pool.close().await;
    rows.into_iter()
        .map(|(health, attributes)| {
            Ok((
                health,
                serde_json::from_slice(&attributes).context("decode the feature's attributes")?,
            ))
        })
        .collect()
}

/// How many sessions the hub holds.
pub async fn session_count(db_path: &Path) -> Result<i64> {
    let pool = server_db(db_path).await?;
    let (count,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM sessions").fetch_one(&pool).await?;
    pool.close().await;
    Ok(count)
}

/// The executor the hub placed `session_id` on.
pub async fn placed_executor(db_path: &Path, session_id: &str) -> Result<String> {
    let pool = server_db(db_path).await?;
    let (placed,): (String,) =
        sqlx::query_as("SELECT executor_id FROM hosted_executor_assignments WHERE session_id = ?")
            .bind(session_id)
            .fetch_one(&pool)
            .await?;
    pool.close().await;
    Ok(placed)
}

/// Every `*.jsonl` below `dir`.
pub fn walkdir_jsonl(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.map_while(Result::ok) {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if path.extension().is_some_and(|ext| ext == "jsonl") {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}
