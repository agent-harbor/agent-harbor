// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(unix)]

//! Self-Hosted-Fleet M4: feature advertisement and placement on a SingleUser
//! server (`specs/Self-Hosted-Fleet.md` §3.4).
//!
//! * `test_daemon_enrollment_advertises_os_feature` — an executor enrolled
//!   through the enrollment daemon advertises the executor-feature catalog at
//!   `Hello`, and the hub records it: the `executor_features` row for its
//!   `os.*` feature exists, the capability inventory (`?features=os.<os>`)
//!   returns it, and `GET /api/v1/executors` projects its operating system
//!   from that feature instead of reporting `unknown`.
//! * `test_single_user_executor_placement` — with two enrolled executors on a
//!   single-user hub, the real `ah agent start --api-base-url` client places a
//!   session on the executor `--executor` names (each one in turn), and
//!   `--requires os.linux` places it on the one executor whose `os.linux` is
//!   usable. An unsatisfiable request — an executor that is not connected, a
//!   feature nobody advertises — fails before any session exists, and the
//!   refusal lists the connected executors.
//!
//! Nothing is faked (see `common/oss_hub_harness.rs`): a real hub process, real
//! enrollment-daemon processes, the real CLI. The only stand-in is the agent
//! binary: each executor finds a script named after the agent on its `PATH`,
//! which records which executor ran it and exits. That marker is the proof
//! that the session ran on the chosen machine, not merely that a row says so.
//! Each placed session must also end `completed` on the hub. The executors
//! hold no REST credential for the hub, exactly as a daemon enrolled through
//! `ah login --bootstrap-token-file` does. This hub is API-key authenticated with no
//! `AH_JWT_SECRET` and no `--server-token-key`, so it provisions its default
//! token-signing key (Self-Hosted-Fleet.md §3.3) and its in-process gateway
//! signs the executor's recording-upload token with the session secret derived
//! from it. The first placed session's recording must reach the hub.
//! * `test_placed_session_recording_reaches_oss_hub` (Self-Hosted-Fleet M5) —
//!   a hub with a token key issues the executor a recording-upload token over
//!   its SVID-authenticated fleet connection, and the placed session's
//!   recording reaches the hub: its recordings index acknowledges and
//!   finalizes the final sequence. The client places that session with
//!   `ah agent start --server <name>`, authenticated by the catalog entry's
//!   API key alone.
//!
//! The second executor's operator manifest
//! (`AH_EXECUTOR_FEATURES_MANIFEST`, Executor-Enrollment.md §6.8
//! "Executor-side manifest") marks its probed `os.linux` unavailable — the
//! production mechanism by which an operator withdraws a capability — so the
//! two executors differ in what `--requires os.linux` matches although both
//! run on this one Linux host. The executor that matches sorts LAST by id, so
//! a placement that ignored the requirement and took the first candidate would
//! pick the wrong one.

use ah_process_output::ReliableOutput;
#[path = "common/oss_hub_harness.rs"]
mod oss_hub_harness;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use oss_hub_harness::{ChildGuard, ExecutorHost, Hub, TestLog, ah_bin, server_db};

const SUITE: &str = "single-user-executor-placement-m4";

/// How long a placed session may take to reach its executor and run the
/// stand-in agent on a loaded host.
const RUN_TIMEOUT: Duration = Duration::from_secs(240);

/// The agent `ah agent start` is asked for; each executor's stand-in binary
/// is named after it.
const AGENT: &str = "claude";

/// One enrolled, connected executor of the hub.
struct Enrolled {
    executor_id: String,
    marker: PathBuf,
    /// What the stand-in agent saw of the per-session variables, one
    /// `KEY=value` (or `KEY=<unset>`) line each, appended per run.
    agent_env: PathBuf,
    _daemon: ChildGuard,
}

/// The per-session variables the stand-in agent records.
const RECORDED_AGENT_ENV: &[&str] = &[
    "AH_SESSION_ID",
    "AH_SESSION_FORK_SOCKET",
    "AH_SUPERVISOR_NOTIFY_SOCKET",
    "AH_TASK_MANAGER_SOCKET",
];

/// Enroll `host` with a freshly minted token, start its daemon with a
/// stand-in agent on `PATH` (and `manifest`, when given, and `extra_env` in
/// the daemon's environment), and wait until the hub holds its gateway lease.
async fn enroll_executor(
    hub: &Hub,
    root: &Path,
    display_id: &str,
    manifest: Option<&str>,
    extra_env: &[(&str, OsString)],
    log: &mut TestLog,
) -> Result<Enrolled> {
    let host = ExecutorHost::under(root, display_id)?;
    let (token, executor_id) = hub.mint_token(display_id).await?;
    let token_file = root.join(format!("{display_id}.token"));
    std::fs::write(&token_file, format!("{token}\n"))?;
    host.enroll_install(hub, &token_file, log)?;

    // The stand-in agent: records the per-session variables it got, then the
    // executor that ran it (the marker last, so a run is counted only once its
    // environment is on disk), then exits 0.
    let bin_dir = root.join(display_id).join("bin");
    std::fs::create_dir_all(&bin_dir)?;
    let marker = root.join(format!("{display_id}.ran"));
    let agent_env = root.join(format!("{display_id}.env"));
    let record_env: String = RECORDED_AGENT_ENV
        .iter()
        .map(|key| {
            format!(
                "echo \"{key}=${{{key}-<unset>}}\" >> '{}'\n",
                agent_env.display()
            )
        })
        .collect();
    let agent = bin_dir.join(AGENT);
    ah_test_process_tree::write_executable(
        &agent,
        format!(
            "#!/bin/sh\n{record_env}echo \"{display_id}\" >> '{}'\nexit 0\n",
            marker.display()
        ),
    )?;
    let mut path = OsString::from(bin_dir.as_os_str());
    if let Some(inherited) = std::env::var_os("PATH") {
        path.push(":");
        path.push(inherited);
    }
    // Every executor reads ITS OWN manifest path, so a manifest installed on
    // this machine at the platform default never leaks into the test.
    let manifest_path = root.join(format!("{display_id}.features.yaml"));
    if let Some(contents) = manifest {
        std::fs::write(&manifest_path, contents)?;
    }
    let mut env: Vec<(&str, OsString)> = vec![
        ("PATH", path),
        (
            "AH_EXECUTOR_FEATURES_MANIFEST",
            manifest_path.into_os_string(),
        ),
        // The operator's served roots (Executor-Enrollment.md §6.9): the
        // placed session's working directory is under the test's root,
        // not under the executor's home (its default served root), and
        // an executor refuses a cwd it does not serve.
        ("AH_EXECUTOR_WORKSPACE_ROOTS", root.as_os_str().to_owned()),
    ];
    env.extend(extra_env.iter().map(|(key, value)| (*key, value.clone())));
    let daemon = host.spawn_daemon(log, &format!("enrollment-agent-{display_id}"), &env)?;
    oss_hub_harness::wait_for_connection(&hub.db_path, &executor_id, None, 0, log).await?;
    Ok(Enrolled {
        executor_id,
        marker,
        agent_env,
        _daemon: daemon,
    })
}

/// The `os.*` feature this host's probe reports.
fn host_os_feature() -> String {
    format!("os.{}", std::env::consts::OS)
}

/// `(health, attributes)` of each recorded `executor_features` row named
/// `feature` for `executor_id`.
async fn recorded_feature(
    db_path: &Path,
    executor_id: &str,
    feature: &str,
) -> Result<Vec<(String, Vec<u8>)>> {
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
    Ok(rows)
}

/// The output of one `ah agent start` run against the hub.
struct StartOutcome {
    success: bool,
    stdout: String,
    stderr: String,
}

/// Run the real `ah agent start` as a Direct-API client of `hub`.
fn agent_start(hub: &Hub, root: &Path, extra: &[&str], log: &mut TestLog) -> Result<StartOutcome> {
    let client_home = root.join("client-home");
    let workspace = root.join("workspace");
    std::fs::create_dir_all(&client_home)?;
    std::fs::create_dir_all(&workspace)?;
    let mut command = Command::new(ah_bin());
    command
        .args([
            "agent",
            "start",
            "--no-sandbox",
            "--agent",
            AGENT,
            "--non-interactive",
        ])
        .args(["--prompt", "Self-Hosted-Fleet M4 placement probe"])
        .args(["--output-format", "json"])
        .arg("--cwd")
        .arg(&workspace)
        .args(extra)
        .env("HOME", &client_home)
        .env("AH_HOME", client_home.join(".ah"))
        .env("AH_API_BASE_URL", hub.rest_base())
        .env("AH_API_KEY", &hub.api_key)
        .env("AH_LOG_FILE", log.process_log("agent-start"))
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_REST_BASE_URL")
        .stdin(Stdio::null());
    let output = command.reliable_output().context("run ah agent start")?;
    let outcome = StartOutcome {
        success: output.status.success(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    };
    log.record(format!(
        "ah agent start {extra:?}: success={} stdout={} stderr={}",
        outcome.success, outcome.stdout, outcome.stderr
    ));
    Ok(outcome)
}

/// The session id of a successful `ah agent start --output-format json`.
fn created_session_id(outcome: &StartOutcome, log: &TestLog) -> Result<String> {
    ensure!(
        outcome.success,
        "ah agent start failed: {}; {}",
        outcome.stderr,
        log.context()
    );
    let response: serde_json::Value = serde_json::from_str(outcome.stdout.trim())
        .with_context(|| format!("decode CreateTaskResponse; {}", log.context()))?;
    let session_id = response["session_ids"]
        .as_array()
        .or_else(|| response["sessionIds"].as_array())
        .and_then(|ids| ids.first())
        .and_then(serde_json::Value::as_str)
        .with_context(|| format!("no session id in {response}; {}", log.context()))?;
    Ok(session_id.to_string())
}

/// The executor the hub placed `session_id` on.
async fn placed_executor(db_path: &Path, session_id: &str) -> Result<Option<String>> {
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

/// How many sessions the hub holds.
async fn session_count(db_path: &Path) -> Result<i64> {
    let pool = server_db(db_path).await?;
    let (count,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM sessions")
        .fetch_one(&pool)
        .await
        .context("count sessions")?;
    pool.close().await;
    Ok(count)
}

/// Lines in an executor's run marker (0 when the stand-in never ran there).
fn runs(marker: &Path) -> usize {
    std::fs::read_to_string(marker).map(|s| s.lines().count()).unwrap_or(0)
}

/// Wait until `on` has run the stand-in agent `expected` times, and check that
/// `not_on` has run it `not_on_expected` times.
async fn wait_for_run(
    on: &Enrolled,
    expected: usize,
    not_on: &Enrolled,
    not_on_expected: usize,
    log: &TestLog,
) -> Result<()> {
    let deadline = Instant::now() + RUN_TIMEOUT;
    while runs(&on.marker) < expected {
        if Instant::now() >= deadline {
            bail!(
                "executor {} never ran the placed session (runs={}); {}",
                on.executor_id,
                runs(&on.marker),
                log.context()
            );
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert_eq!(
        runs(&on.marker),
        expected,
        "exactly the placed sessions ran on {}; {}",
        on.executor_id,
        log.context()
    );
    assert_eq!(
        runs(&not_on.marker),
        not_on_expected,
        "no placed session ran on {}; {}",
        not_on.executor_id,
        log.context()
    );
    Ok(())
}

/// Place one session through `ah agent start`; returns `(executor the hub
/// recorded for it, session id)`.
async fn place(
    hub: &Hub,
    root: &Path,
    extra: &[&str],
    log: &mut TestLog,
) -> Result<(String, String)> {
    let outcome = agent_start(hub, root, extra, log)?;
    let session_id = created_session_id(&outcome, log)?;
    let executor = placed_executor(&hub.db_path, &session_id).await?.with_context(|| {
        format!(
            "session {session_id} was not placed on any executor; {}",
            log.context()
        )
    })?;
    Ok((executor, session_id))
}

/// Wait until the hub records `session_id` as `completed`: the executor ran it
/// and reported a zero exit back over the fleet connection. Waiting also keeps
/// one placed session's background writes (status, logs, task reconciliation)
/// from overlapping the next placement's.
async fn wait_for_completed(hub: &Hub, session_id: &str, log: &mut TestLog) -> Result<()> {
    let deadline = Instant::now() + RUN_TIMEOUT;
    let mut last = None;
    while Instant::now() < deadline {
        let pool = server_db(&hub.db_path).await?;
        let status: Option<(String,)> = sqlx::query_as("SELECT status FROM sessions WHERE id = ?")
            .bind(session_id)
            .fetch_optional(&pool)
            .await
            .context("query session status")?;
        pool.close().await;
        match status.map(|row| row.0) {
            Some(status) if status == "completed" => {
                log.record(format!("placed session {session_id} completed"));
                return Ok(());
            }
            Some(status) if matches!(status.as_str(), "failed" | "cancelled" | "stopped") => {
                bail!(
                    "placed session {session_id} ended {status}; {}",
                    log.context()
                )
            }
            other => last = other,
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    bail!(
        "placed session {session_id} never completed (last status {last:?}); {}",
        log.context()
    )
}

/// Assert that an `ah agent start` was refused, created nothing, and listed
/// every connected executor.
async fn assert_refused_listing(
    hub: &Hub,
    root: &Path,
    extra: &[&str],
    connected: &[&Enrolled],
    log: &mut TestLog,
) -> Result<String> {
    let before = session_count(&hub.db_path).await?;
    let outcome = agent_start(hub, root, extra, log)?;
    ensure!(
        !outcome.success,
        "an unsatisfiable request {extra:?} must fail; stdout={}; {}",
        outcome.stdout,
        log.context()
    );
    for executor in connected {
        ensure!(
            outcome.stderr.contains(&executor.executor_id),
            "the refusal of {extra:?} must list connected executor {}: {}; {}",
            executor.executor_id,
            outcome.stderr,
            log.context()
        );
    }
    assert_eq!(
        session_count(&hub.db_path).await?,
        before,
        "a refused placement creates no session; {}",
        log.context()
    );
    Ok(outcome.stderr)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_daemon_enrollment_advertises_os_feature() -> Result<()> {
    let mut log = TestLog::create(SUITE, "test_daemon_enrollment_advertises_os_feature")?;
    let tmp = tempfile::tempdir().context("tempdir")?;
    let hub = Hub::new(tmp.path().join("hub-home"), "hub-m4")?;
    let mut server = hub.start(&[], &mut log, "hub start").await?;

    let executor = enroll_executor(&hub, tmp.path(), "m4-advertiser", None, &[], &mut log).await?;
    let os_feature = host_os_feature();

    // Recorded by the access point on Hello receipt, stamped as usable, with
    // the probe's attributes (family and architecture).
    let rows = recorded_feature(&hub.db_path, &executor.executor_id, &os_feature).await?;
    assert_eq!(
        rows.len(),
        1,
        "the hub records the daemon's {os_feature} feature once; {}",
        log.context()
    );
    assert!(
        rows[0].0.contains("available"),
        "the probed OS feature is usable: {}; {}",
        rows[0].0,
        log.context()
    );
    let attributes: serde_json::Value = serde_json::from_slice(&rows[0].1)
        .with_context(|| format!("attributes are canonical JSON; {}", log.context()))?;
    assert_eq!(attributes["family"], std::env::consts::OS, "{attributes}");
    assert_eq!(attributes["arch"], std::env::consts::ARCH, "{attributes}");

    // The capability inventory answers from the recorded set.
    let matching = hub.get_json(&format!("/api/v1/executors?features={os_feature}")).await?;
    let ids: Vec<&str> = matching["executors"]
        .as_array()
        .context("executors")?
        .iter()
        .filter_map(serde_json::Value::as_str)
        .collect();
    assert_eq!(
        ids,
        vec![executor.executor_id.as_str()],
        "the feature-filtered inventory finds the daemon-enrolled executor; {}",
        log.context()
    );

    // The fleet listing projects the operating system from the advertised
    // feature rather than reporting `unknown`.
    let listing = hub.get_json("/api/v1/executors").await?;
    let row = listing["items"]
        .as_array()
        .context("items")?
        .iter()
        .find(|item| item["id"] == executor.executor_id.as_str())
        .with_context(|| format!("executor missing from {listing}; {}", log.context()))?;
    assert_eq!(row["os"], std::env::consts::OS, "{row}");
    assert_eq!(row["capabilities"]["os"], std::env::consts::OS, "{row}");
    assert_eq!(row["capabilities"]["arch"], std::env::consts::ARCH, "{row}");

    drop(executor);
    server.stop();
    log.record("passed");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_single_user_executor_placement() -> Result<()> {
    let mut log = TestLog::create(SUITE, "test_single_user_executor_placement")?;
    let tmp = tempfile::tempdir().context("tempdir")?;
    let root = tmp.path();
    let hub = Hub::new(root.join("hub-home"), "hub-m4")?;
    let mut server = hub.start(&[], &mut log, "hub start").await?;

    // `m4-exec-a` sorts first and has its `os.linux` withdrawn by the
    // operator; `m4-exec-b` sorts last and advertises it usable.
    let withdrawn = format!(
        "overrides:\n  - name: {}\n    health:\n      unavailable:\n        reason: \"withdrawn by the operator for the M4 test\"\n",
        host_os_feature()
    );
    let exec_a = enroll_executor(&hub, root, "m4-exec-a", Some(&withdrawn), &[], &mut log).await?;
    let exec_b = enroll_executor(&hub, root, "m4-exec-b", None, &[], &mut log).await?;
    ensure!(
        exec_a.executor_id < exec_b.executor_id,
        "the withdrawn executor must sort first ({} vs {})",
        exec_a.executor_id,
        exec_b.executor_id
    );

    // --executor selects each one.
    let (placed, session) =
        place(&hub, root, &["--executor", &exec_a.executor_id], &mut log).await?;
    assert_eq!(
        placed,
        exec_a.executor_id,
        "--executor a; {}",
        log.context()
    );
    wait_for_run(&exec_a, 1, &exec_b, 0, &log).await?;
    wait_for_completed(&hub, &session, &mut log).await?;
    // Self-Hosted-Fleet M5 review: this API-key hub signs the executor's
    // recording-upload token with the session secret derived from its default
    // token-signing key, which its REST stack verifies with, so the recording
    // reaches the hub.
    wait_for_recording_finalized(&hub, &session, &mut log).await?;

    let (placed, session) =
        place(&hub, root, &["--executor", &exec_b.executor_id], &mut log).await?;
    assert_eq!(
        placed,
        exec_b.executor_id,
        "--executor b; {}",
        log.context()
    );
    wait_for_run(&exec_b, 1, &exec_a, 1, &log).await?;
    wait_for_completed(&hub, &session, &mut log).await?;

    // --requires selects the executor whose feature is usable, although the
    // other one sorts first and advertises the same name.
    let os_feature = host_os_feature();
    let (placed, session) = place(&hub, root, &["--requires", &os_feature], &mut log).await?;
    assert_eq!(
        placed,
        exec_b.executor_id,
        "--requires {os_feature} places on the matching executor; {}",
        log.context()
    );
    wait_for_run(&exec_b, 2, &exec_a, 1, &log).await?;
    wait_for_completed(&hub, &session, &mut log).await?;

    // Unsatisfiable requests fail before any session exists and list the
    // connected executors, with what each advertises.
    let refusal = assert_refused_listing(
        &hub,
        root,
        &["--requires", "os.windows"],
        &[&exec_a, &exec_b],
        &mut log,
    )
    .await?;
    ensure!(
        refusal.contains("os.windows"),
        "the refusal names the unmet requirement: {refusal}; {}",
        log.context()
    );
    ensure!(
        refusal.contains(&os_feature),
        "the refusal shows what the connected executors advertise: {refusal}; {}",
        log.context()
    );
    let refusal = assert_refused_listing(
        &hub,
        root,
        &["--executor", "m4-not-enrolled"],
        &[&exec_a, &exec_b],
        &mut log,
    )
    .await?;
    ensure!(
        refusal.contains("m4-not-enrolled"),
        "the refusal names the requested executor: {refusal}; {}",
        log.context()
    );
    // Pinned to the executor whose feature is withdrawn, the requirement is
    // unmet although another connected executor would meet it.
    let refusal = assert_refused_listing(
        &hub,
        root,
        &["--executor", &exec_a.executor_id, "--requires", &os_feature],
        &[&exec_a, &exec_b],
        &mut log,
    )
    .await?;
    ensure!(
        refusal.contains(&format!(
            "executor '{}' does not satisfy the required features",
            exec_a.executor_id
        )),
        "the refusal says the pinned executor falls short: {refusal}; {}",
        log.context()
    );
    ensure!(
        refusal.contains(&format!("{} (unavailable)", os_feature)),
        "the refusal shows the withdrawn feature as unavailable: {refusal}; {}",
        log.context()
    );

    drop(exec_a);
    drop(exec_b);
    server.stop();
    log.record("passed");
    Ok(())
}

/// The hub's recordings index row for `session_id`:
/// `(acknowledged_seq, finalized, final_event_seq)`.
async fn recordings_index_row(
    db_path: &Path,
    session_id: &str,
) -> Result<Option<(i64, i64, Option<i64>)>> {
    let pool = server_db(db_path).await?;
    let row: Option<(i64, i64, Option<i64>)> = sqlx::query_as(
        "SELECT acknowledged_seq, finalized, final_event_seq FROM recordings_index WHERE session_id = ?",
    )
    .bind(session_id)
    .fetch_optional(&pool)
    .await
    .context("query recordings_index")?;
    pool.close().await;
    Ok(row)
}

/// Wait until the hub's recordings index shows `session_id`'s recording
/// uploaded and finalized by its executor, and fail with the last row seen
/// otherwise.
///
/// Only the finalize handler (`POST …/recording/finalize`, which the executor's
/// uploader calls) marks a row finalized, and it accepts only a
/// `final_event_seq` equal to the acknowledged high-water mark at that moment,
/// so a finalized row with a final sequence above zero proves the executor's
/// upload reached the hub. The hub may append its own terminal status events to
/// the session afterwards, which moves `acknowledged_seq` past the final
/// sequence, never below.
async fn wait_for_recording_finalized(
    hub: &Hub,
    session_id: &str,
    log: &mut TestLog,
) -> Result<()> {
    let deadline = Instant::now() + RUN_TIMEOUT;
    loop {
        let row = recordings_index_row(&hub.db_path, session_id).await?;
        if let Some((acknowledged, finalized, final_seq)) = row {
            if finalized == 1 {
                let final_seq = final_seq.unwrap_or(0);
                ensure!(
                    final_seq > 0,
                    "the recording was finalized with no uploaded event \
                     (acknowledged {acknowledged}, final {final_seq}); {}",
                    log.context()
                );
                ensure!(
                    acknowledged >= final_seq,
                    "the hub acknowledged the final sequence \
                     (acknowledged {acknowledged}, final {final_seq}); {}",
                    log.context()
                );
                log.record(format!(
                    "recordings_index {session_id}: acknowledged_seq={acknowledged} final_event_seq={final_seq:?}"
                ));
                break;
            }
        }
        ensure!(
            Instant::now() < deadline,
            "the placed session's recording never reached the hub (last recordings_index row \
             {row:?}); {}",
            log.context()
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    Ok(())
}

/// Self-Hosted-Fleet M5: a session placed on a daemon-enrolled executor of an
/// API-key hub uploads its recording with a credential its enrollment provides
/// — a recording-upload token the hub issues over the executor's
/// SVID-authenticated fleet connection — and the hub's recordings index
/// acknowledges and finalizes it at the final sequence.
///
/// Nothing hands the executor a REST credential: the harness strips
/// `AH_REST_TOKEN` / `AH_REST_BEARER` from its environment, exactly as for the
/// placement test above. The client places the session with
/// `ah agent start --server <name>`, authenticated by the catalog entry's API
/// key alone (no `AH_API_KEY`, no `--api-base-url`). The hub has a token key,
/// so it holds a session signing secret to sign the tokens with
/// (Self-Hosted-Fleet.md §3.3).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_placed_session_recording_reaches_oss_hub() -> Result<()> {
    let mut log = TestLog::create(SUITE, "test_placed_session_recording_reaches_oss_hub")?;
    let tmp = tempfile::tempdir().context("tempdir")?;
    let root = tmp.path();
    let hub = Hub::new(root.join("hub-home"), "hub-m5")?;
    let token_key = root.join("hub-identity").join("token.key");
    let mut server = hub
        .start(
            &[
                "--server-token-key".to_string(),
                token_key.to_string_lossy().into_owned(),
            ],
            &mut log,
            "hub start",
        )
        .await?;
    let executor = enroll_executor(&hub, root, "m5-recorder", None, &[], &mut log).await?;

    // The client knows the hub only as a catalog entry with an API key file.
    let client_home = root.join("client-home");
    let workspace = root.join("workspace");
    std::fs::create_dir_all(&client_home)?;
    std::fs::create_dir_all(&workspace)?;
    let key_file = client_home.join("hub-m5.apikey");
    std::fs::write(&key_file, format!("{}\n", hub.api_key))?;
    let client = |args: &[&str], label: &str, log: &mut TestLog| -> Result<StartOutcome> {
        let output = Command::new(ah_bin())
            .args(args)
            .current_dir(&workspace)
            .env("HOME", &client_home)
            .env("AH_HOME", client_home.join(".ah"))
            .env("AH_LOG_FILE", log.process_log(label))
            .env_remove("AH_API_BASE_URL")
            .env_remove("AH_API_KEY")
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("AH_REST_BASE_URL")
            .env_remove("XDG_CONFIG_HOME")
            .stdin(Stdio::null())
            .reliable_output()
            .with_context(|| format!("run ah {args:?}"))?;
        let outcome = StartOutcome {
            success: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        };
        log.record(format!(
            "ah {args:?}: success={} stdout={} stderr={}",
            outcome.success, outcome.stdout, outcome.stderr
        ));
        Ok(outcome)
    };
    let rest_base = hub.rest_base();
    let key_path = key_file.to_string_lossy().into_owned();
    let added = client(
        &[
            "servers",
            "add",
            "hub-m5",
            &rest_base,
            "--api-key-file",
            &key_path,
        ],
        "servers-add",
        &mut log,
    )?;
    ensure!(
        added.success,
        "ah servers add: {}; {}",
        added.stderr,
        log.context()
    );

    let workspace_arg = workspace.to_string_lossy().into_owned();
    let started = client(
        &[
            "agent",
            "start",
            "--no-sandbox",
            "--server",
            "hub-m5",
            "--executor",
            &executor.executor_id,
            "--agent",
            AGENT,
            "--non-interactive",
            "--prompt",
            "Self-Hosted-Fleet M5 recording probe",
            "--output-format",
            "json",
            "--cwd",
            &workspace_arg,
        ],
        "agent-start",
        &mut log,
    )?;
    let session_id = created_session_id(&started, &log)?;
    assert_eq!(
        placed_executor(&hub.db_path, &session_id).await?.as_deref(),
        Some(executor.executor_id.as_str()),
        "the session is placed on the enrolled executor; {}",
        log.context()
    );
    let deadline = Instant::now() + RUN_TIMEOUT;
    while runs(&executor.marker) < 1 {
        ensure!(
            Instant::now() < deadline,
            "the executor never ran the placed session; {}",
            log.context()
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    wait_for_completed(&hub, &session_id, &mut log).await?;

    // The hub's recordings index acknowledged the upload and finalized it at
    // the final sequence the executor reported.
    wait_for_recording_finalized(&hub, &session_id, &mut log).await?;

    drop(executor);
    server.stop();
    log.record("passed");
    Ok(())
}

/// issues/2026-11-02-a-placed-agent-inherits-the-executor-daemons-ah-session-id.org:
/// an executor's daemon started from inside another Agent Harbor session (an
/// agent that ran `ah login`) carries that session's per-session variables.
/// The agent the executor runs for a placed session gets its OWN session id as
/// `AH_SESSION_ID` and none of the inherited per-session endpoints — its `ah`
/// commands default to them (Agent-Notification-Channel.md), so inherited ones
/// would act on another session.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_a_placed_agent_runs_as_its_own_session_not_the_daemons() -> Result<()> {
    let mut log = TestLog::create(
        SUITE,
        "test_a_placed_agent_runs_as_its_own_session_not_the_daemons",
    )?;
    let tmp = tempfile::tempdir().context("tempdir")?;
    let root = tmp.path();
    let hub = Hub::new(root.join("hub-home"), "hub-identity")?;
    let mut server = hub.start(&[], &mut log, "hub start").await?;
    // What the daemon inherits from the session that launched it.
    let foreign: [(&str, OsString); 4] = [
        ("AH_SESSION_ID", "the-launching-session".into()),
        ("AH_SESSION_FORK_SOCKET", "/nonexistent/fork.sock".into()),
        (
            "AH_SUPERVISOR_NOTIFY_SOCKET",
            "/nonexistent/notify.sock".into(),
        ),
        (
            "AH_TASK_MANAGER_SOCKET",
            "/nonexistent/task-manager.sock".into(),
        ),
    ];
    let executor = enroll_executor(&hub, root, "identity-exec", None, &foreign, &mut log).await?;

    let (placed_on, session_id) =
        place(&hub, root, &["--executor", &executor.executor_id], &mut log).await?;
    assert_eq!(placed_on, executor.executor_id, "{}", log.context());
    let deadline = Instant::now() + RUN_TIMEOUT;
    while runs(&executor.marker) < 1 {
        ensure!(
            Instant::now() < deadline,
            "the executor never ran the placed session; {}",
            log.context()
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let seen = std::fs::read_to_string(&executor.agent_env)
        .with_context(|| format!("the stand-in recorded no environment; {}", log.context()))?;
    log.record(format!("agent environment:\n{seen}"));
    let value = |key: &str| {
        seen.lines()
            .find_map(|line| line.strip_prefix(&format!("{key}=")))
            .map(str::to_string)
    };
    assert_eq!(
        value("AH_SESSION_ID").as_deref(),
        Some(session_id.as_str()),
        "the agent's AH_SESSION_ID is its placed session; {}",
        log.context()
    );
    for key in [
        "AH_SESSION_FORK_SOCKET",
        "AH_SUPERVISOR_NOTIFY_SOCKET",
        "AH_TASK_MANAGER_SOCKET",
    ] {
        assert_eq!(
            value(key).as_deref(),
            Some("<unset>"),
            "{key} of the launching session must not reach the placed agent; {}",
            log.context()
        );
    }
    wait_for_completed(&hub, &session_id, &mut log).await?;
    drop(executor);
    server.stop();
    log.record("passed");
    Ok(())
}
