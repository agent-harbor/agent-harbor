// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(unix)]

//! Fleet Connect M4's end-to-end verification entries.
//!
//! * `e2e_autostart_registers_and_starts_on_login` — the per-user registration
//!   is written at the documented path, and a daemon started **from that
//!   registration's own argv and environment** answers health and accepts a
//!   control-socket RPC.
//! * `e2e_remote_tasks_disable_keeps_fleet_access` — turning the mode off drops
//!   this machine's automatic enrollment while the platform session, credential
//!   sync, the fleet view and another machine's reachability keep working.
//! * `test_remote_tasks_does_not_touch_operator_rows` — an `ah login --bootstrap-token-file`
//!   row on the same host stays connected and unmodified across both toggles.
//! * `e2e_both_modes_off_preserves_every_local_feature` — with both modes off a
//!   real agent session runs to completion through on-demand spawn, and no
//!   surface reports an error or a degraded state.
//!
//! The fleet harness is M2's, shared rather than re-derived — see
//! `common/fleet_connect_harness.rs`, which also documents the single stand-in
//! (the RFC 8628 device grant, served by the hosted control plane and not by
//! `ah server start` at all).
//!
//! **What is real, and the one thing that is not.** The registration is written
//! by the real `ah server autostart enable`; the artifact is read back off disk;
//! and the daemon under test is started by executing exactly the argv and
//! environment that artifact holds, with the process environment cleared first
//! so nothing can leak in from the test. What the test does *not* do is run
//! `launchd` / `systemd --user` / Explorer themselves: a `cargo nextest`
//! process has no login session to bootstrap into, and on a developer's machine
//! it would be bootstrapping into *their* session. The gap this leaves is
//! narrow and named: whether the supervisor would accept the plist/unit as
//! well-formed. Everything the supervisor would then do — resolve the program,
//! apply the environment, and have the result be a working daemon — is what the
//! assertions below cover, and it is precisely what a render-only test misses.

use ah_process_output::ReliableOutput;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ah_core::resident::autostart::DAEMON_APP;
#[cfg(not(target_os = "macos"))]
use ah_core::resident::autostart::{parse_linux_unit_argv, parse_linux_unit_environment};
#[cfg(target_os = "macos")]
use ah_core::resident::autostart::{parse_macos_plist_argv, parse_macos_plist_environment};
use ah_enroll_config::{EnrollmentEntry, EnrollmentSource};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

/// The harness is M2's, shared rather than re-derived.
#[path = "common/fleet_connect_harness.rs"]
mod fleet_connect_harness;
use fleet_connect_harness::{
    ChildGuard, ENROLL_TIMEOUT, GatewayRow, READY_TIMEOUT, TestLog, UserHost, ah_bin, all_gateways,
    canonical_root, list_executors, server_db, start_auth_proxy, start_platform, wait_for_pid_file,
    wait_until,
};

const SUITE: &str = "fleet-connect-m4-e2e";

/// The assistant text `tests/scenarios/basic/acp_echo.yaml` replays. Seeing it
/// come back out of the recorder is what makes "the agent session ran" a fact
/// rather than an inference from an exit code.
const SCENARIO_PROMPT: &str = "Hello from Scenario";
const SCENARIO_REPLY: &str = "Echo: Hello from Scenario";

fn mock_agent_bin() -> PathBuf {
    ah_bin().parent().expect("cargo bin dir").join("mock-agent")
}

fn acp_echo_scenario() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/scenarios/basic/acp_echo.yaml")
        .canonicalize()
        .expect("canonicalize the acp_echo scenario path")
}

/// `ah` in the harness's isolated profile, with the real-user-home resolver
/// redirected too.
///
/// `AutostartPaths::from_env` deliberately defeats `$HOME` — the desktop session
/// and launchd read the real profile, not ours — so `_AH_TEST_HOME` is the
/// sanctioned hook, and without it these tests would write into the developer's
/// own `~/Library/LaunchAgents`.
///
/// The supervisor commands `ah server autostart` runs (`systemctl --user`,
/// `loginctl`, `launchctl`) are record-only stand-ins first on `PATH`: the real
/// ones would reload and start units in the developer's own user manager.
/// What these tests verify is the artifact on disk and the daemon its argv and
/// environment start, which they run themselves.
fn user_command(user: &UserHost) -> Command {
    let bin = user.home.join("supervisor-bin");
    let calls = user.home.join("supervisor-calls.log");
    for shim in ["systemctl", "loginctl", "launchctl"] {
        let path = bin.join(shim);
        if !path.exists() {
            std::fs::create_dir_all(&bin).expect("create the supervisor shim directory");
            ah_test_process_tree::write_executable(
                &path,
                format!(
                    "#!/bin/sh\nprintf '{shim} %s\\n' \"$*\" >> \"{}\"\nexit 0\n",
                    calls.display()
                ),
            )
            .expect("write a supervisor stand-in");
        }
    }
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let mut cmd = user.command();
    // `XDG_CONFIG_HOME` under the test home, so an inherited value (the
    // developer's) reaches neither the engine nor the daemons these tests
    // start; the engine ignores it under `_AH_TEST_HOME` anyway.
    cmd.env("_AH_TEST_HOME", &user.home)
        .env("XDG_CONFIG_HOME", user.home.join(".config"))
        .env("PATH", path);
    cmd
}

fn run_ah(user: &UserHost, args: &[&str], log: &mut TestLog) -> Result<std::process::Output> {
    let output = user_command(user)
        .args(args)
        .reliable_output()
        .with_context(|| format!("run ah {}", args.join(" ")))?;
    log.record(format!(
        "$ ah {}\nstatus={:?}\n--- stdout ---\n{}\n--- stderr ---\n{}\n",
        args.join(" "),
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ));
    Ok(output)
}

fn run_ah_json(user: &UserHost, args: &[&str], log: &mut TestLog) -> Result<Value> {
    let output = run_ah(user, args, log)?;
    anyhow::ensure!(
        output.status.success(),
        "ah {} must succeed; {}",
        args.join(" "),
        log.context()
    );
    serde_json::from_slice(&output.stdout)
        .with_context(|| format!("decode the JSON answer of ah {}", args.join(" ")))
}

/// The documented registration path for this host's platform.
fn documented_registration_path(user: &UserHost) -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        user.home
            .join("Library")
            .join("LaunchAgents")
            .join(format!("{}.plist", DAEMON_APP.app_id))
    }
    #[cfg(not(target_os = "macos"))]
    {
        // The harness sets no XDG_CONFIG_HOME, so this is the `~/.config`
        // default `systemd --user` reads.
        user.home
            .join(".config")
            .join("systemd")
            .join("user")
            .join(DAEMON_APP.systemd_unit_name)
    }
}

/// The argv and environment the platform supervisor would use.
type LaunchPlan = (Vec<String>, Vec<(String, String)>);

/// [`LaunchPlan`], read back out of the artifact on disk.
fn registration_launch_plan(artifact: &str) -> Option<LaunchPlan> {
    #[cfg(target_os = "macos")]
    {
        Some((
            parse_macos_plist_argv(artifact)?,
            parse_macos_plist_environment(artifact),
        ))
    }
    #[cfg(not(target_os = "macos"))]
    {
        Some((
            parse_linux_unit_argv(artifact)?,
            parse_linux_unit_environment(artifact),
        ))
    }
}

async fn http_status(url: &str) -> Option<u16> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .ok()?
        .get(url)
        .send()
        .await
        .ok()
        .map(|response| response.status().as_u16())
}

// =============================================================================
// e2e_autostart_registers_and_starts_on_login
// =============================================================================

/// `enable` writes the per-user registration at the documented path, and a
/// daemon started by that registration — not by a CLI spawn — answers health and
/// accepts a control-socket RPC.
///
/// The daemon is launched with `env_clear()` plus only the variables a login
/// session itself provides (`PATH`, `TMPDIR`, `USER`, …). Every Agent Harbor
/// variable has to come out of the registration, so a registration that omitted
/// `AH_HOME` would start a daemon against a different profile, publish a
/// different PID file, and fail the wait below rather than quietly passing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn e2e_autostart_registers_and_starts_on_login() -> Result<()> {
    let mut log = TestLog::create(SUITE, "e2e_autostart_registers_and_starts_on_login")?;
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;
    let user = UserHost::new(&root)?;

    // --- The registration -------------------------------------------------
    let report = run_ah_json(
        &user,
        &["server", "autostart", "enable", "--json"],
        &mut log,
    )?;
    log.record(format!("enable report={report}"));
    assert_eq!(
        report["state"].as_str(),
        Some("enabled"),
        "enable must leave the supervisor holding a registration; {}",
        log.context()
    );
    assert_eq!(
        report["action"].as_str(),
        Some("installed"),
        "the first enable installs; {}",
        log.context()
    );

    let documented = documented_registration_path(&user);
    assert_eq!(
        report["registration"].as_str().map(PathBuf::from),
        Some(documented.clone()),
        "the registration must be at the documented path {}; {}",
        documented.display(),
        log.context()
    );
    assert!(
        documented.is_file(),
        "the documented path must really hold the artifact: {}; {}",
        documented.display(),
        log.context()
    );

    let artifact = std::fs::read_to_string(&documented).context("read the registration")?;
    log.record(format!("--- artifact ---\n{artifact}"));
    // The literal markers the supervisor keys on, asserted against the raw text
    // rather than through the parser that the launch below also uses.
    #[cfg(target_os = "macos")]
    for marker in ["<key>RunAtLoad</key>", "<true/>", DAEMON_APP.app_id] {
        assert!(
            artifact.contains(marker),
            "the LaunchAgent must contain {marker:?}; {}",
            log.context()
        );
    }
    #[cfg(not(target_os = "macos"))]
    for marker in ["WantedBy=default.target", "ExecStart=", "Type=simple"] {
        assert!(
            artifact.contains(marker),
            "the systemd user unit must contain {marker:?}; {}",
            log.context()
        );
    }

    // Idempotence, on the real command.
    let again = run_ah_json(
        &user,
        &["server", "autostart", "enable", "--json"],
        &mut log,
    )?;
    assert_eq!(
        again["action"].as_str(),
        Some("unchanged"),
        "enabling twice must be a no-op; {}",
        log.context()
    );
    assert_eq!(
        std::fs::read_to_string(&documented).context("re-read the registration")?,
        artifact,
        "a second enable must not rewrite the artifact; {}",
        log.context()
    );

    // --- Start the daemon the way the supervisor would ---------------------
    let (argv, environment) = registration_launch_plan(&artifact).with_context(|| {
        format!(
            "the registration must name a program to run; {}",
            log.context()
        )
    })?;
    log.record(format!("launch argv={argv:?} env={environment:?}"));
    anyhow::ensure!(
        !argv.is_empty(),
        "the registration's argv must not be empty; {}",
        log.context()
    );
    anyhow::ensure!(
        environment.iter().any(|(k, _)| k == "AH_HOME"),
        "the registration must carry AH_HOME, or the daemon it starts is not this \
         profile's daemon; env={environment:?}; {}",
        log.context()
    );

    let mut launch = Command::new(&argv[0]);
    launch.args(&argv[1..]);
    // A login supervisor hands the job the session environment plus the
    // registration's own variables — and nothing of this test's.
    launch.env_clear();
    for name in ["PATH", "TMPDIR", "USER", "LOGNAME", "LANG", "SHELL"] {
        if let Some(value) = std::env::var_os(name) {
            launch.env(name, value);
        }
    }
    for (key, value) in &environment {
        launch.env(key, value);
    }
    let daemon = ChildGuard(Some(
        launch
            .stdin(Stdio::null())
            .stdout(log.stdio()?)
            .stderr(log.stdio()?)
            .spawn()
            .context("start the daemon from its login registration")?,
    ));

    let pid_file =
        wait_for_pid_file(&user.pid_file, READY_TIMEOUT, false).await.with_context(|| {
            format!(
                "the daemon started by the registration must publish its PID file at {}; {}",
                user.pid_file.display(),
                log.context()
            )
        })?;
    log.record(format!("registration-started daemon pid={}", pid_file.pid));
    // --- It answers health -------------------------------------------------
    let rest = pid_file.rest.clone().context("the PID file carries a REST endpoint")?;
    let base = format!("http://{}:{}", rest.host, rest.port);
    let healthz = format!("{base}/api/v1/healthz");
    let mut status = None;
    let deadline = Instant::now() + Duration::from_secs(120);
    while Instant::now() < deadline {
        status = http_status(&healthz).await;
        if status == Some(200) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert_eq!(
        status,
        Some(200),
        "the daemon the registration started must answer {healthz}; {}",
        log.context()
    );
    log.record(format!(
        "/api/health -> {:?}",
        http_status(&format!("{base}/api/health")).await
    ));

    // --- …and accepts a control-socket RPC ---------------------------------
    //
    // Health alone would pass for a daemon that bound its REST listener and
    // then failed to finish initializing. `ReconcileFleet` goes over the
    // control socket the PID file advertises and runs real work inside the
    // daemon, so it is the assertion that the unit's argv and environment
    // produced a *usable* daemon.
    let mut stream = ah_ipc::connect(&pid_file.control_sock)
        .await
        .map(|stream| Box::new(stream) as ah_ipc::BoxedIpcStream)
        .with_context(|| {
            format!(
                "connect to the control socket {} the registration-started daemon \
                 advertised; {}",
                pid_file.control_sock.display(),
                log.context()
            )
        })?;
    let summary = ah_server::rpc::client::reconcile_fleet_on_stream(&mut stream)
        .await
        .map_err(|err| anyhow::anyhow!("{err}"))
        .with_context(|| {
            format!(
                "the registration-started daemon must serve a control-socket RPC; {}",
                log.context()
            )
        })?;
    log.record(format!("ReconcileFleet -> {summary}"));
    let parsed: Value = serde_json::from_str(&summary).context("the RPC answers a JSON summary")?;
    assert!(
        parsed.get("accept_remote_tasks").is_some(),
        "the RPC must answer the real reconciliation summary, got {summary}; {}",
        log.context()
    );

    // --- Status agrees, and disable turns the setting off -----------------
    let status_report = run_ah_json(
        &user,
        &["server", "autostart", "status", "--json"],
        &mut log,
    )?;
    assert_eq!(
        status_report["state"].as_str(),
        Some("enabled"),
        "status must agree with the supervisor; {}",
        log.context()
    );
    assert_eq!(
        status_report["stale"].as_bool(),
        Some(false),
        "a freshly written registration is not stale; {}",
        log.context()
    );

    drop(daemon);

    let disabled = run_ah_json(
        &user,
        &["server", "autostart", "disable", "--json"],
        &mut log,
    )?;
    // One "Start at startup" toggle (operator, 2026-11-18, superseding the
    // 2026-11-04 rule that the service stays registered): off removes the
    // login registration along with the setting.
    assert_eq!(
        disabled["run_at_startup"].as_bool(),
        Some(false),
        "disable must turn the run-at-startup setting off; {}",
        log.context()
    );
    assert_eq!(
        disabled["mode_status"]["enabled"].as_bool(),
        Some(false),
        "with the setting off the mode is not in effect; {}",
        log.context()
    );
    assert!(
        !documented.exists(),
        "turning the toggle off removes the startup service at {}; {}",
        documented.display(),
        log.context()
    );
    Ok(())
}

// =============================================================================
// Shared fixture: this machine, plus one other machine in the fleet
// =============================================================================

/// A second, real executor: a distinct `device_id`, an `ah login --bootstrap-token-file` row,
/// and a real `ah server enrollment-agent` holding its QUIC connection.
///
/// This is "another machine" as far as the fleet is concerned. It cannot be a
/// second per-user daemon, because `device_id` is derived from the host's
/// machine id and this host has exactly one — two daemons here would be one
/// executor.
struct OtherMachine {
    executor_id: String,
    name: String,
    _daemon: ChildGuard,
}

async fn enroll_other_machine(
    root: &Path,
    user: &UserHost,
    rest_base: &str,
    fleet_url: &str,
    device_id: &str,
    name: &str,
    log: &mut TestLog,
) -> Result<OtherMachine> {
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .context("build HTTP client")?;
    // The capability comes from the self-enroll route under a *different*
    // device id purely because that is the mint this harness can reach without
    // an administrator principal; what makes the row an operator row is that
    // `ah login --bootstrap-token-file` wrote it (§2.4.4), which is what reconciliation reads.
    let mint: Value = http
        .post(format!("{rest_base}/api/v1/executors/self-enroll"))
        .json(&json!({ "device_id": device_id, "device_name": name }))
        .send()
        .await
        .context("mint the other machine's capability")?
        .json()
        .await
        .context("decode the other machine's mint")?;
    let executor_id = mint["executor_id"]
        .as_str()
        .with_context(|| format!("the mint carries an executor_id; {}", log.context()))?
        .to_string();
    let token = mint["bootstrap_token"]
        .as_str()
        .with_context(|| format!("the mint carries a bootstrap_token; {}", log.context()))?
        .to_string();

    let enroll_state = user.enroll_state_dir();
    let enroll_sock = root.join(format!("{name}.sock"));
    std::fs::create_dir_all(&enroll_state).context("create the shared enrollment state dir")?;
    let install = Command::new(ah_bin())
        .arg("login")
        .arg("--state-dir")
        .arg(&enroll_state)
        .arg("--control-socket")
        .arg(&enroll_sock)
        .arg("--server")
        .arg(rest_base)
        .arg("--fleet-url")
        .arg(fleet_url)
        .arg("--enrollment")
        .arg(name)
        .arg("--identity-provider")
        .arg("spiffe")
        .arg("--bootstrap-token")
        .arg(&token)
        .env("HOME", &user.home)
        .env("AH_HOME", &user.ah_home)
        .stdin(Stdio::null())
        .stdout(log.stdio()?)
        .stderr(log.stdio()?)
        .status()
        .context("run ah login --bootstrap-token-file")?;
    anyhow::ensure!(
        install.success(),
        "ah login --bootstrap-token-file must succeed; {}",
        log.context()
    );

    let daemon = ChildGuard(Some(
        Command::new(ah_bin())
            .arg("server")
            .arg("enrollment-agent")
            .arg("--state-dir")
            .arg(&enroll_state)
            .arg("--control-socket")
            .arg(&enroll_sock)
            .arg("--dev-mode-allow-missing-groups")
            .arg("--idle-shutdown")
            .arg("never")
            .env("HOME", &user.home)
            .env("AH_HOME", &user.ah_home)
            .stdin(Stdio::null())
            .stdout(log.stdio()?)
            .stderr(log.stdio()?)
            .spawn()
            .context("spawn ah server enrollment-agent")?,
    ));

    Ok(OtherMachine {
        executor_id,
        name: name.to_owned(),
        _daemon: daemon,
    })
}

/// Wait for both the other machine's gateway and this machine's auto gateway.
async fn wait_for_two_gateways(pool: &sqlx::AnyPool, other: &str, log: &TestLog) -> Result<String> {
    let deadline = Instant::now() + ENROLL_TIMEOUT;
    while Instant::now() < deadline {
        let rows = all_gateways(pool).await?;
        let claimed: Vec<&GatewayRow> =
            rows.iter().filter(|row| row.owner_node.is_some()).collect();
        if claimed.len() == 2 {
            if let Some(auto) = claimed.iter().find(|row| row.executor_id != other) {
                return Ok(auto.executor_id.clone());
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    bail!(
        "both this machine's automatic enrollment and the other machine must be \
         connected; {}",
        log.context()
    )
}

fn auto_rows(user: &UserHost) -> Vec<EnrollmentEntry> {
    user.registry()
        .enrollments
        .into_iter()
        .filter(|row| row.source == EnrollmentSource::Auto)
        .collect()
}

fn operator_row(user: &UserHost, name: &str) -> Option<EnrollmentEntry> {
    user.registry().enrollments.into_iter().find(|row| row.name == name)
}

async fn gateway_for(pool: &sqlx::AnyPool, executor_id: &str) -> Result<Option<GatewayRow>> {
    Ok(all_gateways(pool).await?.into_iter().find(|row| row.executor_id == executor_id))
}

// =============================================================================
// e2e_remote_tasks_disable_keeps_fleet_access
// =============================================================================

/// Disabling remote-tasks drops the automatic enrollment while the platform
/// session, credential sync, the fleet view, and reaching a session on another
/// machine all keep working.
///
/// "Reaching a session on another machine" is asserted at the layer M4 actually
/// owns: the other machine stays connected in the fleet, the fleet view still
/// lists it, and this machine's platform session still authenticates the fleet
/// and session reads that any cross-machine attach is built on. The attach RPC
/// itself lands in M9-M12 and there is nothing here to pretend about.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn e2e_remote_tasks_disable_keeps_fleet_access() -> Result<()> {
    let mut log = TestLog::create(SUITE, "e2e_remote_tasks_disable_keeps_fleet_access")?;
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;
    let platform = start_platform(&root, &mut log).await?;
    let proxy = start_auth_proxy(&platform.rest_base).await?;
    let user = UserHost::new(&root)?;
    let pool = server_db(&platform.db_path).await?;

    let other = enroll_other_machine(
        &root,
        &user,
        &platform.rest_base,
        &platform.fleet_url,
        "00112233445566778899aabbccddee01",
        "other-machine",
        &mut log,
    )
    .await?;

    let login = run_ah(
        &user,
        &["login", "--server", &proxy.base, "--device-code", "--json"],
        &mut log,
    )?;
    assert!(
        login.status.success(),
        "ah login must succeed; {}",
        log.context()
    );
    wait_for_pid_file(&user.pid_file, READY_TIMEOUT, false)
        .await
        .with_context(|| format!("`ah login` must spawn the daemon; {}", log.context()))?;
    let auto_executor = wait_for_two_gateways(&pool, &other.executor_id, &log).await?;
    log.record(format!("auto={auto_executor} other={}", other.executor_id));

    // The session token, read from where `ah login` wrote it, so the "still
    // signed in" assertion is about the real store rather than about a value
    // the test kept.
    let session_path = user.ah_home.join("vault").join("session.json");
    let session_path = if session_path.is_file() {
        session_path
    } else {
        // `credentials_dir` may resolve elsewhere; find the store rather than
        // hardcoding one layout.
        find_session_store(&user.ah_home)
            .or_else(|| find_session_store(&user.home))
            .with_context(|| format!("locate the platform session store; {}", log.context()))?
    };
    let access_token = read_access_token(&session_path)
        .with_context(|| format!("read the platform session token; {}", log.context()))?;

    // --- Turn the mode off -------------------------------------------------
    let report = run_ah_json(
        &user,
        &["server", "remote-tasks", "disable", "--json"],
        &mut log,
    )?;
    log.record(format!("disable report={report}"));
    assert_eq!(
        report["configured"].as_bool(),
        Some(false),
        "disable must record the user's intent; {}",
        log.context()
    );

    // This machine stops contributing capacity: its auto row is gone and the
    // server released its gateway.
    let dropped = wait_until(Duration::from_secs(90), || auto_rows(&user).is_empty()).await;
    assert!(
        dropped,
        "disabling remote tasks must remove this machine's automatic enrollment; \
         registry={:?}; {}",
        user.registry().enrollments,
        log.context()
    );
    let released = {
        let deadline = Instant::now() + Duration::from_secs(90);
        let mut released = false;
        while Instant::now() < deadline {
            match gateway_for(&pool, &auto_executor).await? {
                None => {
                    released = true;
                    break;
                }
                Some(row) if row.owner_node.is_none() => {
                    released = true;
                    break;
                }
                Some(_) => {}
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        released
    };
    assert!(
        released,
        "the server must stop seeing this machine as available capacity; \
         gateways={:?}; {}",
        all_gateways(&pool).await?,
        log.context()
    );

    // --- …and everything else keeps working --------------------------------

    // 1. The platform session survives.
    assert!(
        session_path.is_file(),
        "the platform session store must survive: {}; {}",
        session_path.display(),
        log.context()
    );
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .context("build HTTP client")?;
    for path in ["/api/v1/executors", "/api/v1/sessions"] {
        let response = http
            .get(format!("{}{path}", platform.rest_base))
            .bearer_auth(&access_token)
            .send()
            .await
            .with_context(|| format!("GET {path}"))?;
        log.record(format!("GET {path} -> {}", response.status()));
        assert!(
            response.status().is_success(),
            "the platform session must still authenticate {path} after the mode is off, \
             got {}; {}",
            response.status(),
            log.context()
        );
    }

    // 2. Credential sync is gated on (session) AND (vault), never on the
    //    enrollment row.
    let credentials_dir = session_path
        .parent()
        .and_then(Path::parent)
        .context("the session store lives under a credentials dir")?
        .to_path_buf();
    {
        let mut vault = ah_vault::Vault::open(credentials_dir.clone());
        vault
            .create_first_device("correct-horse-battery-staple", "m4-remote-tasks-host")
            .context("initialize the vault")?;
    }
    let sync = ah_cli::daemon::vault_sync_startup::start_if_enrolled(
        &credentials_dir,
        &ah_cli::daemon::vault_sync_startup::SyncTarget::new(proxy.base.clone(), None),
    );
    assert!(
        sync.is_some(),
        "credential sync must keep running with remote tasks off; {}",
        log.context()
    );
    if let Some(handle) = sync {
        handle.shutdown().await;
    }

    // 3. The fleet view still shows the other machine, and it is still
    //    connected — which is what any cross-machine attach depends on.
    let executors = list_executors(&platform.rest_base).await?;
    log.record(format!("fleet view={executors:?}"));
    assert!(
        executors.iter().any(|item| item.get("id").and_then(Value::as_str)
            == Some(&other.executor_id)
            || item.get("executor_id").and_then(Value::as_str) == Some(&other.executor_id)),
        "the fleet view must still list the other machine; executors={executors:?}; {}",
        log.context()
    );
    let other_gateway = gateway_for(&pool, &other.executor_id)
        .await?
        .with_context(|| format!("the other machine keeps its gateway row; {}", log.context()))?;
    assert!(
        other_gateway.owner_node.is_some(),
        "the other machine must still be connected; row={other_gateway:?}; {}",
        log.context()
    );

    // 4. `ah login status` still reports the fleet from this machine.
    let status = run_ah(&user, &["login", "status"], &mut log)?;
    assert!(
        status.status.success(),
        "ah login status must still work; {}",
        log.context()
    );
    let rendered = String::from_utf8_lossy(&status.stdout).to_string();
    assert!(
        rendered.contains(&other.name),
        "ah login status must still name the other machine; output={rendered}; {}",
        log.context()
    );

    // --- Turning it back on re-arms this machine ---------------------------
    //
    // Scope note, stated rather than papered over: what this asserts is that the
    // mode is switchable *back* — the intent is recorded, the reconciler runs,
    // and this machine's automatic row exists again. Whether that row reaches
    // `connected` immediately is the server's call, not this command's: the
    // teardown wiped this device's identity material while the server still
    // holds the previous enrollment inside its reattach window, so the mint
    // is answered `409 enrollment_already_active`. That refusal is a hold on
    // the row (Executor-Enrollment.md §2.4.2, "A device whose enrollment is
    // held elsewhere"): it names the holding executor, and the daemon asks
    // again on a sign-in, a daemon start, or after an hour, by which time the
    // old identity has been reaped. Until 2026-12-01 it was retried at the
    // pool's 60 s cap instead (issue 2026-11-18, "... refused 409
    // enrollment_already_active forever"). Asserting an immediate reconnection
    // here would be asserting a timing the server owns.
    let report = run_ah_json(
        &user,
        &["server", "remote-tasks", "enable", "--json"],
        &mut log,
    )?;
    log.record(format!("enable report={report}"));
    assert_eq!(
        report["state"].as_str(),
        Some("enabled"),
        "the mode must report enabled again; {}",
        log.context()
    );
    assert_eq!(
        report["configured"].as_bool(),
        Some(true),
        "the intent must be recorded again; {}",
        log.context()
    );
    let back = wait_until(Duration::from_secs(120), || !auto_rows(&user).is_empty()).await;
    assert!(
        back,
        "enabling the mode again must restore this machine's automatic enrollment row; \
         registry={:?}; {}",
        user.registry().enrollments,
        log.context()
    );
    // …and the other machine is still untouched by the round trip.
    let other_after = gateway_for(&pool, &other.executor_id)
        .await?
        .with_context(|| format!("the other machine keeps its gateway; {}", log.context()))?;
    assert!(
        other_after.owner_node.is_some(),
        "the other machine must still be connected after the round trip; \
         row={other_after:?}; {}",
        log.context()
    );
    Ok(())
}

/// Find the `vault/session.json` the platform session store writes, under a
/// root the harness owns.
fn find_session_store(root: &Path) -> Option<PathBuf> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.file_name().is_some_and(|name| name == "session.json")
                && path.parent().is_some_and(|p| p.file_name().is_some_and(|n| n == "vault"))
            {
                return Some(path);
            }
        }
    }
    None
}

fn read_access_token(session_path: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(session_path).ok()?;
    let parsed: Value = serde_json::from_str(&raw).ok()?;
    fn find_token(value: &Value) -> Option<String> {
        match value {
            Value::Object(map) => {
                for key in ["access_token", "accessToken"] {
                    if let Some(Value::String(token)) = map.get(key) {
                        return Some(token.clone());
                    }
                }
                map.values().find_map(find_token)
            }
            Value::Array(items) => items.iter().find_map(find_token),
            _ => None,
        }
    }
    find_token(&parsed)
}

// =============================================================================
// test_remote_tasks_does_not_touch_operator_rows
// =============================================================================

/// Toggling remote-tasks off and on leaves an `ah login --bootstrap-token-file` row on the
/// same host connected and unmodified throughout.
///
/// "Unmodified" is asserted field-by-field against a snapshot of the row, and
/// "connected" against the server's own `executor_gateways` table — including
/// the SVID serial, so a row that was silently torn down and re-enrolled would
/// fail even though it ended up connected again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_remote_tasks_does_not_touch_operator_rows() -> Result<()> {
    let mut log = TestLog::create(SUITE, "test_remote_tasks_does_not_touch_operator_rows")?;
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;
    let platform = start_platform(&root, &mut log).await?;
    let proxy = start_auth_proxy(&platform.rest_base).await?;
    let user = UserHost::new(&root)?;
    let pool = server_db(&platform.db_path).await?;

    // One `enrollments.toml`, two rows, two owners. Sharing the file is what
    // makes "must not touch" a claim about provenance rather than about paths.
    let operator = enroll_other_machine(
        &root,
        &user,
        &platform.rest_base,
        &platform.fleet_url,
        "00112233445566778899aabbccddee02",
        "operator-row",
        &mut log,
    )
    .await?;

    let login = run_ah(
        &user,
        &["login", "--server", &proxy.base, "--device-code", "--json"],
        &mut log,
    )?;
    assert!(
        login.status.success(),
        "ah login must succeed; {}",
        log.context()
    );
    wait_for_pid_file(&user.pid_file, READY_TIMEOUT, false)
        .await
        .with_context(|| format!("`ah login` must spawn the daemon; {}", log.context()))?;
    wait_for_two_gateways(&pool, &operator.executor_id, &log).await?;

    let before_row = operator_row(&user, &operator.name)
        .with_context(|| format!("the operator row must exist; {}", log.context()))?;
    let before_gateway = gateway_for(&pool, &operator.executor_id)
        .await?
        .with_context(|| format!("the operator gateway must be claimed; {}", log.context()))?;
    let before_serial = before_gateway.svid_serial.clone().with_context(|| {
        format!(
            "a claimed gateway carries an SVID serial; {}",
            log.context()
        )
    })?;
    log.record(format!(
        "operator row before={before_row:?} serial={before_serial}"
    ));
    assert_eq!(
        before_row.source,
        EnrollmentSource::Operator,
        "`ah login --bootstrap-token-file` writes an operator row; {}",
        log.context()
    );

    let assert_untouched = |stage: &str, user: &UserHost, log: &TestLog| {
        let now = operator_row(user, &operator.name).unwrap_or_else(|| {
            panic!(
                "the operator row must survive {stage}; registry={:?}; {}",
                user.registry().enrollments,
                log.context()
            )
        });
        assert_eq!(
            now,
            before_row,
            "the operator row must be unmodified after {stage}; {}",
            log.context()
        );
    };

    // --- Off ---------------------------------------------------------------
    run_ah_json(
        &user,
        &["server", "remote-tasks", "disable", "--json"],
        &mut log,
    )?;
    let dropped = wait_until(Duration::from_secs(90), || auto_rows(&user).is_empty()).await;
    assert!(
        dropped,
        "the auto row must go, or this test is not exercising the teardown that \
         could have touched the operator row; registry={:?}; {}",
        user.registry().enrollments,
        log.context()
    );
    assert_untouched("remote-tasks disable", &user, &log);
    let after_off = gateway_for(&pool, &operator.executor_id)
        .await?
        .with_context(|| format!("the operator gateway must survive; {}", log.context()))?;
    assert!(
        after_off.owner_node.is_some(),
        "the operator enrollment must stay connected; row={after_off:?}; {}",
        log.context()
    );
    assert_eq!(
        after_off.svid_serial.as_deref(),
        Some(before_serial.as_str()),
        "the operator enrollment must keep its identity, not be re-minted; {}",
        log.context()
    );
    // Its identity material is untouched on disk too.
    let operator_dir = user.enroll_state_dir().join(&operator.name);
    assert!(
        operator_dir.exists(),
        "the operator enrollment's identity material must survive at {}; {}",
        operator_dir.display(),
        log.context()
    );

    // --- …and back on ------------------------------------------------------
    run_ah_json(
        &user,
        &["server", "remote-tasks", "enable", "--json"],
        &mut log,
    )?;
    let back = wait_until(Duration::from_secs(120), || !auto_rows(&user).is_empty()).await;
    assert!(
        back,
        "the auto row must come back; registry={:?}; {}",
        user.registry().enrollments,
        log.context()
    );
    assert_untouched("remote-tasks enable", &user, &log);
    let after_on = gateway_for(&pool, &operator.executor_id).await?.with_context(|| {
        format!(
            "the operator gateway must still be there; {}",
            log.context()
        )
    })?;
    assert!(
        after_on.owner_node.is_some(),
        "the operator enrollment must still be connected; row={after_on:?}; {}",
        log.context()
    );
    assert_eq!(
        after_on.svid_serial.as_deref(),
        Some(before_serial.as_str()),
        "and still hold the same identity; {}",
        log.context()
    );
    Ok(())
}

// =============================================================================
// e2e_both_modes_off_preserves_every_local_feature
// =============================================================================

/// With both modes off, a real agent session runs to completion through
/// on-demand spawn and no surface reports an error or degraded state.
///
/// The agent session is real: a recorded `ah tui acp-client` speaking real ACP
/// over stdio to a real `mock-agent` replaying
/// `tests/scenarios/basic/acp_echo.yaml`. Only the LLM is mocked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn e2e_both_modes_off_preserves_every_local_feature() -> Result<()> {
    let mut log = TestLog::create(SUITE, "e2e_both_modes_off_preserves_every_local_feature")?;
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;
    let user = UserHost::new(&root)?;

    // --- Both modes off ----------------------------------------------------
    let autostart = run_ah_json(
        &user,
        &["server", "autostart", "disable", "--json"],
        &mut log,
    )?;
    assert_eq!(
        autostart["run_at_startup"].as_bool(),
        Some(false),
        "autostart must be off; {}",
        log.context()
    );
    let remote = run_ah_json(
        &user,
        &["server", "remote-tasks", "disable", "--json"],
        &mut log,
    )?;
    assert_eq!(
        remote["configured"].as_bool(),
        Some(false),
        "remote tasks must be off; {}",
        log.context()
    );
    // Off is the setting, not the absence of the startup service: the service
    // stays registered and exits at login without starting a daemon
    // (autostart_beside_running_daemon_e2e covers what it does).
    assert_eq!(
        autostart["mode_status"]["enabled"].as_bool(),
        Some(false),
        "with autostart off the mode is not in effect; {}",
        log.context()
    );
    assert!(
        user.daemon_pid().is_none(),
        "turning the modes off must not leave a daemon running; {}",
        log.context()
    );

    // --- A real agent session, through on-demand spawn ---------------------
    let recording = root.join("both-off-session.ahr");
    let agent_cmd = format!(
        "{} --scenario {}",
        mock_agent_bin().display(),
        acp_echo_scenario().display()
    );
    let session = run_ah(
        &user,
        &[
            "agent",
            "record",
            "--out-file",
            &recording.to_string_lossy(),
            "--headless",
            "--session-id",
            "m4-both-off-session",
            "--",
            &ah_bin().to_string_lossy(),
            "tui",
            "acp-client",
            "--acp-agent-cmd",
            &agent_cmd,
            "--prompt",
            SCENARIO_PROMPT,
        ],
        &mut log,
    )?;
    assert!(
        session.status.success(),
        "a real agent session must run with both modes off; {}",
        log.context()
    );
    let transcript = String::from_utf8_lossy(&session.stdout).to_string();
    assert!(
        transcript.contains(SCENARIO_REPLY),
        "the agent must actually have answered ({SCENARIO_REPLY:?} missing); {}",
        log.context()
    );
    assert!(
        transcript.contains("\"status\":\"completed\""),
        "the agent session must reach COMPLETION, not merely start; {}",
        log.context()
    );
    assert!(
        recording.is_file() && recording.metadata().map(|m| m.len()).unwrap_or(0) > 0,
        "the session must have produced a real recording at {}; {}",
        recording.display(),
        log.context()
    );

    // --- On-demand spawn still brings the daemon up ------------------------
    let list = run_ah(&user, &["session", "list"], &mut log)?;
    assert!(
        list.status.success(),
        "`ah session list` must work with both modes off; {}",
        log.context()
    );
    let up = wait_until(READY_TIMEOUT, || user.daemon_pid().is_some()).await;
    assert!(
        up,
        "on-demand spawn is the floor: a command must bring the daemon up even with \
         autostart off; {}",
        log.context()
    );

    // --- No surface reports an error or a degraded state -------------------
    let daemon_status = run_ah_json(&user, &["daemon", "status", "--json"], &mut log)?;
    log.record(format!("daemon status={daemon_status}"));
    assert_eq!(
        daemon_status["status"].as_str(),
        Some("running"),
        "the on-demand daemon must report running; {}",
        log.context()
    );

    let autostart_status = run_ah_json(
        &user,
        &["server", "autostart", "status", "--json"],
        &mut log,
    )?;
    assert_eq!(
        (
            autostart_status["run_at_startup"].as_bool(),
            autostart_status["mode_status"]["enabled"].as_bool()
        ),
        (Some(false), Some(false)),
        "autostart must report a plain off, not an error state; {}",
        log.context()
    );
    assert_eq!(
        autostart_status["reason"],
        Value::Null,
        "`disabled` carries no reason: off is a supported configuration; {}",
        log.context()
    );
    assert_eq!(
        autostart_status["mode_status"]["unavailable_reason"],
        Value::Null,
        "off must not render as unavailable; {}",
        log.context()
    );

    let remote_status = run_ah_json(
        &user,
        &["server", "remote-tasks", "status", "--json"],
        &mut log,
    )?;
    log.record(format!("remote-tasks status={remote_status}"));
    assert_eq!(
        remote_status["state"].as_str(),
        Some("not-signed-in"),
        "with no platform session the mode reports not-signed-in, which is an \
         availability answer and not a failure; {}",
        log.context()
    );
    assert!(
        remote_status["enrollments"].as_array().is_some_and(|rows| rows.is_empty()),
        "there is nothing enrolled; {}",
        log.context()
    );

    // Nothing any of these printed may read as an error or a degradation.
    let mut surfaces: BTreeMap<&str, String> = BTreeMap::new();
    for (name, args) in [
        ("daemon status", vec!["daemon", "status"]),
        ("autostart status", vec!["server", "autostart", "status"]),
        (
            "remote-tasks status",
            vec!["server", "remote-tasks", "status"],
        ),
        ("login list", vec!["login", "list"]),
        ("session list", vec!["session", "list"]),
    ] {
        let output = run_ah(&user, &args, &mut log)?;
        assert!(
            output.status.success(),
            "`ah {}` must exit 0 with both modes off; {}",
            args.join(" "),
            log.context()
        );
        // stdout only: stderr carries the tracing logger's diagnostics about
        // unrelated components (for instance the operator-installed
        // `ah server enrollment-agent`, which this profile never installed).
        // The claim under test is about what the *user-facing surfaces* say.
        surfaces.insert(name, String::from_utf8_lossy(&output.stdout).to_string());
    }
    for (name, rendered) in &surfaces {
        for alarm in [
            "degraded",
            "ERROR",
            "error:",
            "failed",
            "not configured",
            "please enable",
            "warning:",
        ] {
            assert!(
                !rendered.to_lowercase().contains(&alarm.to_lowercase()),
                "`{name}` must not report {alarm:?} merely because both modes are off; \
                 output={rendered}; {}",
                log.context()
            );
        }
    }
    Ok(())
}

// =============================================================================
// The daemon-start half of the self-heal
// =============================================================================

/// Record the user's intent in the profile `AH_HOME` points at.
///
/// `daemon.autostart` is the run-at-startup setting the daemon-start self-heal
/// consults. `ah server autostart enable` writes it too; the test records it
/// up front, standing in for onboarding, so that the precondition is a fact of
/// the fixture rather than a side effect of the command under test. Written as TOML
/// rather than through `ah config set`, which renders every value as a string —
/// `autostart = "true"` is not a boolean and the gate would read it as "not
/// asked for", which is exactly the reading
/// `autostart_self_heal_acts_only_on_an_existing_stale_registration` pins.
fn record_autostart_intent(ah_home: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(ah_home)
        .with_context(|| format!("create the profile at {}", ah_home.display()))?;
    let path = ah_home.join("config.toml");
    std::fs::write(&path, "[daemon]\nautostart = true\n")
        .with_context(|| format!("write {}", path.display()))?;
    Ok(path)
}

/// The same registration, naming a program that is no longer there.
///
/// Rendered through the production renderer from the artifact's *own* parsed
/// argv and environment, so the only difference from the pristine bytes is the
/// program path. That matters twice over: the artifact stays well-formed (a
/// hand-patched plist would test the parser, not the heal), and the profile the
/// registration names is byte-identical to the running daemon's — so the heal's
/// ownership gate has nothing to object to and the *only* thing left for it to
/// act on is the moved binary.
fn registration_with_program(
    argv: &[String],
    environment: &[(String, String)],
    program: &Path,
) -> Result<String> {
    let spec = ah_core::resident::AutostartSpec::new(DAEMON_APP, program)
        .with_args(argv.iter().skip(1).cloned())
        .with_environment(environment.iter().cloned());
    #[cfg(target_os = "macos")]
    {
        ah_core::resident::render_macos_launchd_plist(&spec)
    }
    #[cfg(not(target_os = "macos"))]
    {
        ah_core::resident::render_linux_systemd_unit(&spec)
    }
}

/// Fleet Connect M4 verification entry.
///
/// A daemon that starts while its own login registration points at a program
/// that is gone rewrites the registration in place.
///
/// Auto-Daemonization.md §_Resident modes_ puts the self-healing rewrite on "the
/// next `enable` **or daemon start**", and until this test the daemon-start half
/// was unverified: deleting the whole body of
/// `heal_stale_autostart_registration` left every other M4 entry green. The
/// scenario is the one the feature exists for — an upgrade or a new Nix
/// generation moved `ah`, so the registration that would run at the next login
/// names a path that no longer resolves, and nothing else on the machine will
/// ever notice. The daemon running now was spawned on demand from the *current*
/// binary, which is why it is in a position to fix it.
///
/// The assertion is byte equality against what `ah server autostart enable`
/// writes, not merely "the program looks right": a heal that produced a
/// different-but-plausible artifact would leave the next `enable` rewriting it
/// again forever.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_daemon_start_heals_a_stale_autostart_registration() -> Result<()> {
    let mut log = TestLog::create(
        SUITE,
        "test_daemon_start_heals_a_stale_autostart_registration",
    )?;
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;
    let user = UserHost::new(&root)?;

    // Onboarding's half of the contract: the user asked for this.
    let config_file = record_autostart_intent(&user.ah_home)?;
    log.record(format!("intent recorded at {}", config_file.display()));

    // The registration, written by the real command.
    let report = run_ah_json(
        &user,
        &["server", "autostart", "enable", "--json"],
        &mut log,
    )?;
    assert_eq!(
        report["state"].as_str(),
        Some("enabled"),
        "the fixture needs a real registration to heal; {}",
        log.context()
    );
    let documented = documented_registration_path(&user);
    let pristine = std::fs::read_to_string(&documented).context("read the registration")?;
    let (argv, environment) = registration_launch_plan(&pristine)
        .with_context(|| format!("the registration names a program; {}", log.context()))?;
    log.record(format!("pristine argv={argv:?} env={environment:?}"));

    // --- Go stale, the way an upgrade does -------------------------------
    let moved = root.join("old-generation").join("bin").join("ah");
    let stale = registration_with_program(&argv, &environment, &moved)?;
    anyhow::ensure!(
        stale != pristine,
        "the fixture must actually change the artifact; {}",
        log.context()
    );
    std::fs::write(&documented, &stale).context("plant the stale registration")?;
    log.record(format!("--- stale artifact ---\n{stale}"));

    // The supervisor's own answer, so the precondition is a fact rather than an
    // assumption: there IS a registration, and it IS stale.
    let stale_status = run_ah_json(
        &user,
        &["server", "autostart", "status", "--json"],
        &mut log,
    )?;
    assert_eq!(
        stale_status["stale"].as_bool(),
        Some(true),
        "the planted registration must read as stale, or the heal has nothing to do; {}",
        log.context()
    );
    assert_eq!(
        stale_status["program"].as_str().map(PathBuf::from),
        Some(moved.clone()),
        "and it must name the moved program; {}",
        log.context()
    );
    assert!(
        !moved.exists(),
        "the moved program must really be gone, or 'stale' is a claim about nothing; {}",
        log.context()
    );

    // --- Start the daemon -------------------------------------------------
    //
    // Exactly the argv the registration held before it went stale, which is the
    // production spawn recipe `ensure_daemon_running` uses — this is the daemon
    // a user's next `ah` command would bring up after the upgrade, and the one
    // in a position to notice.
    let mut launch = user_command(&user);
    let daemon = ChildGuard(Some(
        launch
            .args(&argv[1..])
            .stdin(Stdio::null())
            .stdout(log.stdio()?)
            .stderr(log.stdio()?)
            .spawn()
            .context("start the per-user daemon")?,
    ));
    let pid_file =
        wait_for_pid_file(&user.pid_file, READY_TIMEOUT, false).await.with_context(|| {
            format!(
                "the daemon must publish its PID file at {}; {}",
                user.pid_file.display(),
                log.context()
            )
        })?;
    log.record(format!("daemon pid={}", pid_file.pid));

    // --- …and it heals the registration ------------------------------------
    let healed = wait_until(Duration::from_secs(120), || {
        std::fs::read_to_string(&documented)
            .map(|found| found == pristine)
            .unwrap_or(false)
    })
    .await;
    let after = std::fs::read_to_string(&documented).unwrap_or_default();
    log.record(format!("--- artifact after the daemon start ---\n{after}"));
    assert!(
        healed,
        "the daemon must rewrite the stale login registration at {} back to the bytes \
         `ah server autostart enable` writes, or this machine silently stops starting at \
         startup after an upgrade; found:\n{after}\nexpected:\n{pristine}\n{}",
        documented.display(),
        log.context()
    );

    // In place, not alongside: one registration, at the documented path.
    let siblings: Vec<PathBuf> =
        std::fs::read_dir(documented.parent().context("the registration has a parent directory")?)
            .map(|dir| {
                dir.filter_map(Result::ok)
                    .map(|entry| entry.path())
                    .filter(|path| {
                        path.file_name().and_then(|name| name.to_str()).is_some_and(|name| {
                            name.contains(DAEMON_APP.app_id)
                                || name.contains(DAEMON_APP.systemd_unit_name)
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
    log.record(format!("registrations on disk: {siblings:?}"));
    assert_eq!(
        siblings,
        vec![documented.clone()],
        "the heal must rewrite the one registration rather than add a second; {}",
        log.context()
    );

    drop(daemon);
    Ok(())
}

/// Fleet Connect M4 verification entry.
///
/// A daemon running under a scoped profile never rewrites the real user's login
/// registration, however stale that registration looks from where it stands.
///
/// This is the hazard the ownership gate exists for, and it is structural rather
/// than hypothetical. `AutostartPaths::from_env` resolves the **real** OS user's
/// home out of the passwd database, deliberately looking past `$HOME` so that an
/// agent sandbox cannot file a login item where the desktop session will never
/// read it. `daemon_autostart_spec()` does the opposite — it captures *this
/// process's* identity environment. So a daemon running under an AH-managed
/// `AH_HOME` reads the human's registration, finds that it names a different
/// profile, and would conclude it is stale.
///
/// The fixture is therefore not an artificial one: the registration here is
/// exactly what `ah server autostart enable` writes for the human, untouched,
/// and the scoped daemon is a plain per-user daemon whose `AH_HOME` points
/// somewhere else. The test asserts the bytes do not move — and, before that,
/// asserts through the supervisor's own status probe that the scoped daemon
/// *does* see the registration as stale, so "nothing happened" cannot be
/// mistaken for "there was nothing to do".
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_a_scoped_daemon_never_rewrites_the_real_users_registration() -> Result<()> {
    let mut log = TestLog::create(
        SUITE,
        "test_a_scoped_daemon_never_rewrites_the_real_users_registration",
    )?;
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;
    // `user` stands in for the human who owns the machine: `_AH_TEST_HOME`
    // redirects the real-user-home resolver at `user.home`, so `user.home` is
    // "~" for everything below — including for the scoped daemon, which is the
    // whole point.
    let user = UserHost::new(&root)?;

    let report = run_ah_json(
        &user,
        &["server", "autostart", "enable", "--json"],
        &mut log,
    )?;
    assert_eq!(
        report["state"].as_str(),
        Some("enabled"),
        "the human's registration must exist before a scoped daemon can endanger it; {}",
        log.context()
    );
    let documented = documented_registration_path(&user);
    let human = std::fs::read_to_string(&documented).context("read the human's registration")?;
    log.record(format!("--- the human's registration ---\n{human}"));

    // --- A daemon that is not the human's ---------------------------------
    //
    // An AH-managed profile: its own `AH_HOME`, its own PID file, control
    // socket and database. Auto-Daemonization.md §_Sockets and ports_
    // anticipates exactly these. Nothing about it is malformed; it simply is
    // not the daemon the registration above names.
    let scoped_home = root.join("scoped-ah-home");
    let scoped_pid = root.join("scoped.pid");
    let scoped_sock = root.join("scoped.sock");
    let scoped_acp = root.join("scoped-acp.sock");
    let scoped_db = root.join("scoped.sqlite");
    let scoped_config = record_autostart_intent(&scoped_home)?;
    log.record(format!(
        "scoped profile AH_HOME={} intent={}",
        scoped_home.display(),
        scoped_config.display()
    ));
    let scoped_env: Vec<(&str, PathBuf)> = vec![
        ("AH_HOME", scoped_home.clone()),
        ("AH_DAEMON_PID_FILE", scoped_pid.clone()),
        ("AH_DAEMON_CONTROL_SOCK", scoped_sock.clone()),
        ("AH_DAEMON_DB_PATH", scoped_db.clone()),
    ];
    let scoped_command = || {
        let mut cmd = user_command(&user);
        for (key, value) in &scoped_env {
            cmd.env(key, value);
        }
        cmd
    };

    // The tripwire. Asked from inside the scoped profile, the supervisor's own
    // status probe reports the human's registration as present and stale — so
    // `autostart_self_heal_applies` is satisfied and the ownership gate is the
    // only thing between this daemon and a rewrite. Without this, a heal that
    // never ran for some unrelated reason would pass the test below.
    let seen_from_the_sandbox: Value = {
        let output = scoped_command()
            .args(["server", "autostart", "status", "--json"])
            .reliable_output()
            .context("ask the scoped profile what it sees")?;
        log.record(format!(
            "scoped `ah server autostart status` status={:?}\n{}\n{}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
        serde_json::from_slice(&output.stdout).context("decode the scoped status")?
    };
    assert_eq!(
        seen_from_the_sandbox["registration"].as_str().map(PathBuf::from),
        Some(documented.clone()),
        "a scoped daemon resolves the REAL user's login item — that is the hazard, and \
         if it stopped doing so this test would be guarding nothing; {}",
        log.context()
    );
    assert_eq!(
        seen_from_the_sandbox["stale"].as_bool(),
        Some(true),
        "and it must consider it stale, or the gate under test is never reached; {}",
        log.context()
    );

    // --- Start the scoped daemon ------------------------------------------
    let daemon = ChildGuard(Some(
        scoped_command()
            // `--acp-uds` is spelled out because the default lands under the
            // profile's cache directory, and a temp-rooted one overruns
            // `sun_path`. The production spawn recipe passes it for the same
            // reason.
            .args([
                "server".as_ref(),
                "start".as_ref(),
                "--acp-uds".as_ref(),
                scoped_acp.as_os_str(),
                "--no-access-point-loop".as_ref(),
            ])
            .stdin(Stdio::null())
            .stdout(log.stdio()?)
            .stderr(log.stdio()?)
            .spawn()
            .context("start the scoped daemon")?,
    ));
    let pid_file =
        wait_for_pid_file(&scoped_pid, READY_TIMEOUT, false).await.with_context(|| {
            format!(
                "the scoped daemon must come up — a daemon that failed to start proves \
                 nothing about what a running one leaves alone; expected {}; {}",
                scoped_pid.display(),
                log.context()
            )
        })?;
    log.record(format!("scoped daemon pid={}", pid_file.pid));

    // The daemon has run its startup self-heal by the time it serves; give a
    // rewrite every chance to land before declaring that it did not.
    let disturbed = wait_until(Duration::from_secs(20), || {
        std::fs::read_to_string(&documented).map(|found| found != human).unwrap_or(true)
    })
    .await;
    let after = std::fs::read_to_string(&documented).unwrap_or_default();
    log.record(format!("--- after the scoped daemon started ---\n{after}"));
    assert!(
        !disturbed,
        "a daemon running under {} rewrote the real user's login registration at {}; a \
         self-heal that repoints a human's login item at a sandbox profile is worse than \
         no self-heal at all. found:\n{after}\nexpected:\n{human}\n{}",
        scoped_home.display(),
        documented.display(),
        log.context()
    );

    // It must not have filed one under the scoped profile either: the self-heal
    // never *creates* a registration, and `AutostartPaths::from_env` would not
    // have put it there in any case.
    let scoped_registrations: Vec<PathBuf> = std::fs::read_dir(&scoped_home)
        .map(|dir| {
            dir.filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| {
                    path.extension().and_then(|ext| ext.to_str()) == Some("plist")
                        || path.extension().and_then(|ext| ext.to_str()) == Some("service")
                })
                .collect()
        })
        .unwrap_or_default();
    assert!(
        scoped_registrations.is_empty(),
        "the self-heal must never create a registration: {scoped_registrations:?}; {}",
        log.context()
    );

    drop(daemon);
    Ok(())
}
