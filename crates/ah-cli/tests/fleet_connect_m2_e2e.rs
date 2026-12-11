// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(unix)]

//! Fleet Connect M2's end-to-end verification entries.
//!
//! * `e2e_login_enrolls_machine_without_ah_enroll`
//! * `e2e_daemon_stop_marks_executor_offline_promptly`
//! * `e2e_logout_removes_enrollment_and_wipes_identity`
//!
//! What is real here — a real `ah server start` platform, a real per-user
//! daemon, a real mint, a real redemption, a real mTLS QUIC handshake — and the
//! one thing that is stood in for (the RFC 8628 device grant, which lives in
//! the hosted control plane) are both documented on the shared harness module,
//! `common/fleet_connect_harness.rs`.

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ah_enroll_config::EnrollmentSource;
use anyhow::{Context, Result};
use serde_json::{Value, json};

/// The harness — the real platform process, the real per-user daemon, the
/// device-grant stand-in and its reverse proxy — is shared with Fleet Connect
/// M3's end-to-end suite (`fleet_connect_m3_e2e.rs`). One copy, because the
/// harness is where "what is real in these tests" is decided.
#[path = "common/fleet_connect_harness.rs"]
mod fleet_connect_harness;
use fleet_connect_harness::{
    ChildGuard, ENROLL_TIMEOUT, GATEWAY_LEASE_TTL_SECS, GatewayRow, READY_TIMEOUT, TestLog,
    UserHost, ah_bin, assert_no_enroll_invocation, canonical_root, server_db, signal_daemon_stop,
    start_auth_proxy, start_platform, wait_for_auto_executor, wait_for_claimed_gateway,
    wait_for_pid_file, wait_until,
};

/// The subdirectory under `target/test-logs/ah-cli/` this suite's logs land in.
const SUITE: &str = "fleet-connect-m2-e2e";

// =============================================================================
// e2e_login_enrolls_machine_without_ah_enroll
// =============================================================================

/// Fleet Connect M2 verification entry.
///
/// Against a real server and daemon, an executor appears in
/// `GET /api/v1/executors` after `ah login` alone, with `source=auto`, and the
/// test asserts no enrollment by hand was invoked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn e2e_login_enrolls_machine_without_ah_enroll() -> Result<()> {
    let mut log = TestLog::create(SUITE, "e2e_login_enrolls_machine_without_ah_enroll")?;
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;
    let mut platform = start_platform(&root, &mut log).await?;
    let proxy = start_auth_proxy(&platform.rest_base).await?;
    let user = UserHost::new(&root)?;

    // --- The whole act ----------------------------------------------------
    let login = user.run_ah(
        &["login", "--server", &proxy.base, "--device-code", "--json"],
        &mut log,
    )?;
    assert!(
        login.status.success(),
        "ah login must succeed; {}",
        log.context()
    );

    // `ah login` returns only after `ensure_daemon_running` has a live control
    // connection, so the daemon is up by here — assert it explicitly anyway so
    // a regression that drops the spawn fails on its own line.
    let pid = wait_for_pid_file(&user.pid_file, READY_TIMEOUT, false).await.with_context(|| {
        format!(
            "`ah login` must spawn the per-user daemon when none is running; {}",
            log.context()
        )
    })?;
    log.record(format!("client daemon pid={}", pid.pid));

    // --- The daemon wrote a daemon-owned row, and minted exactly once ------
    let registry_has_auto = wait_until(ENROLL_TIMEOUT, || {
        user.registry()
            .enrollments
            .iter()
            .any(|row| row.source == EnrollmentSource::Auto)
    })
    .await;
    let registry = user.registry();
    assert!(
        registry_has_auto,
        "the daemon must write a `source = auto` enrollment row; registry={:?}; {}",
        registry.enrollments,
        log.context()
    );
    let auto = registry
        .enrollments
        .iter()
        .find(|row| row.source == EnrollmentSource::Auto)
        .expect("just asserted");
    assert_eq!(
        auto.fleet_url.as_deref(),
        Some(platform.fleet_url.as_str()),
        "the row must dial the fleet URL the mint handed back; {}",
        log.context()
    );
    assert_eq!(
        proxy.mints(),
        1,
        "signing in mints exactly one self-enroll capability; {}",
        log.context()
    );

    // --- The server accepted a real mTLS QUIC connection ------------------
    let pool = server_db(&platform.db_path).await?;
    let gateway = wait_for_claimed_gateway(&pool, ENROLL_TIMEOUT, &log).await?;
    log.record(format!(
        "gateway executor_id={} owner={:?} serial={:?}",
        gateway.executor_id, gateway.owner_node, gateway.svid_serial
    ));
    let serial = gateway.svid_serial.clone().expect("claimed rows carry a serial");
    let owner: Option<String> =
        sqlx::query_scalar("SELECT owner_user_id FROM issued_svids WHERE serial_hex = ?")
            .bind(&serial)
            .fetch_optional(&pool)
            .await
            .context("query issued_svids")?
            .flatten();
    assert!(
        owner.is_some(),
        "the SVID behind the connection must be owner-scoped — that is what makes \
         it a self-enrollment rather than an operator one; {}",
        log.context()
    );

    // --- …and the fleet view says so --------------------------------------
    let executor = wait_for_auto_executor(&platform.rest_base, ENROLL_TIMEOUT, &log).await?;
    log.record(format!("executor={executor}"));
    assert_eq!(
        executor.get("id").and_then(Value::as_str),
        Some(gateway.executor_id.as_str()),
        "the listed executor must be the one that connected; {}",
        log.context()
    );

    // --- The milestone's whole claim --------------------------------------
    assert_no_enroll_invocation(&user, &log);

    // `ah login` auto-started the per-user daemon; stop it here rather than
    // leave it to outlive the test (scripts/check-test-daemons.sh caught it
    // still running at the end of a suite).
    let daemon_pid = signal_daemon_stop(&user)?;
    let exited = wait_until(Duration::from_secs(60), || {
        !ah_cli::daemon::is_pid_alive(daemon_pid)
    })
    .await;
    assert!(
        exited,
        "the daemon must exit after SIGTERM (pid {daemon_pid}); {}",
        log.context()
    );

    if let Some(mut child) = platform.server.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    proxy.stop();
    Ok(())
}

// =============================================================================
// e2e_daemon_stop_marks_executor_offline_promptly
// =============================================================================

/// Fleet Connect M2 verification entry.
///
/// Stopping the daemon drives the executor to offline via an **observed
/// Goodbye** rather than a heartbeat timeout, and a restart returns the same
/// `executor_id`.
///
/// The discriminator between the two mechanisms is the server's own log: the
/// access point logs `Executor sent Goodbye` only from the arm that decoded a
/// `ControlMessage::Goodbye` off a follow-up bidi stream. A connection that
/// merely dropped reaches the release through a different arm and logs nothing
/// of the sort — so "the row was released" alone would have been satisfied by
/// the pre-M2 behaviour, where `broadcast_goodbye` wrote a log line on the
/// *daemon* side and nothing on the wire.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn e2e_daemon_stop_marks_executor_offline_promptly() -> Result<()> {
    let mut log = TestLog::create(SUITE, "e2e_daemon_stop_marks_executor_offline_promptly")?;
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;
    let mut platform = start_platform(&root, &mut log).await?;
    let proxy = start_auth_proxy(&platform.rest_base).await?;
    let user = UserHost::new(&root)?;

    let login = user.run_ah(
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
        .with_context(|| format!("the daemon must come up; {}", log.context()))?;

    let pool = server_db(&platform.db_path).await?;
    let gateway = wait_for_claimed_gateway(&pool, ENROLL_TIMEOUT, &log).await?;
    let executor_id = gateway.executor_id.clone();
    log.record(format!("enrolled executor_id={executor_id}"));

    // --- Stop the daemon and watch the server react -----------------------
    let stopped_at = Instant::now();
    let daemon_pid = signal_daemon_stop(&user)?;

    let released = {
        let pool = pool.clone();
        let executor_id = executor_id.clone();
        let deadline = Instant::now() + Duration::from_secs(GATEWAY_LEASE_TTL_SECS * 2);
        let mut released = None;
        while Instant::now() < deadline {
            let owner: Option<Option<String>> = sqlx::query_scalar(
                "SELECT owner_node FROM executor_gateways WHERE executor_id = ?",
            )
            .bind(&executor_id)
            .fetch_optional(&pool)
            .await
            .context("poll gateway ownership")?;
            if matches!(owner, Some(None)) {
                released = Some(stopped_at.elapsed());
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        released
    };
    let released = released.with_context(|| {
        format!(
            "the server must release the executor's gateway when the daemon stops; {}",
            log.context()
        )
    })?;
    log.record(format!("gateway released after {released:?}"));

    // The daemon does finish draining; the release simply does not wait for it.
    let exited = wait_until(Duration::from_secs(60), || {
        !ah_cli::daemon::is_pid_alive(daemon_pid)
    })
    .await;
    assert!(
        exited,
        "the daemon must exit after SIGTERM (pid {daemon_pid}); {}",
        log.context()
    );

    // Observed Goodbye, not a timeout: the server DECODED a Goodbye frame
    // naming this executor. The access point logs that line only from the arm
    // that parsed a `ControlMessage::Goodbye` off a follow-up bidi stream; a
    // connection that merely dropped reaches the release through a different
    // arm and logs nothing of the sort. Polled because the server's file logger
    // may not have flushed the line by the time the database row changed.
    let observed_goodbye = wait_until(Duration::from_secs(20), || {
        platform
            .server_log()
            .lines()
            .any(|line| line.contains("Executor sent Goodbye") && line.contains(&executor_id))
    })
    .await;
    assert!(
        observed_goodbye,
        "the server must have DECODED a Goodbye control frame naming {executor_id} — \
         a released lease alone cannot tell a Goodbye from a dropped connection; {}",
        log.context()
    );

    // The daemon's half of the same event: it reports what it delivered, for the
    // operator dashboard the LR1 idle-shutdown coverage also reads.
    let daemon_log = user.daemon_log_path();
    let announced = wait_until(Duration::from_secs(20), || {
        std::fs::read_to_string(&daemon_log)
            .unwrap_or_default()
            .contains("executor goodbye announced")
    })
    .await;
    assert!(
        announced,
        "the daemon must record the Goodbye it delivered (log {}); {}",
        daemon_log.display(),
        log.context()
    );
    // …well inside the lease TTL, which is the timeout it replaces.
    assert!(
        released < Duration::from_secs(GATEWAY_LEASE_TTL_SECS),
        "the release must be prompt rather than a lease expiry: took {released:?}, \
         lease TTL is {GATEWAY_LEASE_TTL_SECS}s; {}",
        log.context()
    );

    // --- A restart returns the same executor id ---------------------------
    let mints_before_restart = proxy.mints();
    let relogin = user.run_ah(
        &["login", "--server", &proxy.base, "--device-code", "--json"],
        &mut log,
    )?;
    assert!(
        relogin.status.success(),
        "the second ah login must succeed; {}",
        log.context()
    );
    wait_for_pid_file(&user.pid_file, READY_TIMEOUT, false)
        .await
        .with_context(|| format!("the daemon must come back; {}", log.context()))?;

    let deadline = Instant::now() + ENROLL_TIMEOUT;
    let mut reclaimed = None;
    while Instant::now() < deadline {
        let owner: Option<Option<String>> =
            sqlx::query_scalar("SELECT owner_node FROM executor_gateways WHERE executor_id = ?")
                .bind(&executor_id)
                .fetch_optional(&pool)
                .await
                .context("poll gateway ownership after restart")?;
        if let Some(Some(node)) = owner {
            reclaimed = Some(node);
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(
        reclaimed.is_some(),
        "a restarted daemon must reconnect as the SAME executor id ({executor_id}); {}",
        log.context()
    );
    let rows: Vec<GatewayRow> =
        sqlx::query_as("SELECT executor_id, owner_node, svid_serial FROM executor_gateways")
            .fetch_all(&pool)
            .await
            .context("list gateways after restart")?;
    assert_eq!(
        rows.len(),
        1,
        "the machine must reappear as itself, not as a second fleet entry; rows={rows:?}; {}",
        log.context()
    );

    // §2.4.2 step 4: the stored SVID is still valid, so the restart must not
    // have asked the platform for a second capability.
    assert_eq!(
        proxy.mints(),
        mints_before_restart,
        "a daemon restart with a valid SVID on disk must not mint again; {}",
        log.context()
    );

    if let Some(mut child) = platform.server.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    proxy.stop();
    Ok(())
}

// =============================================================================
// e2e_logout_removes_enrollment_and_wipes_identity
// =============================================================================

/// Fleet Connect M2 verification entry.
///
/// `ah logout` tears down the auto connection loop and deletes the
/// per-enrollment identity material, while an operator row on the same host
/// stays connected.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn e2e_logout_removes_enrollment_and_wipes_identity() -> Result<()> {
    let mut log = TestLog::create(SUITE, "e2e_logout_removes_enrollment_and_wipes_identity")?;
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;
    let mut platform = start_platform(&root, &mut log).await?;
    let proxy = start_auth_proxy(&platform.rest_base).await?;
    let user = UserHost::new(&root)?;
    let pool = server_db(&platform.db_path).await?;

    // --- An operator row on the same host, connected by the §2.3 daemon ----
    //
    // Installed with the real `ah login --bootstrap-token-file` into **the same registry**
    // the daemon's auto row will land in, and run by a real
    // `ah server enrollment-agent` — the per-host multiplexer an operator
    // installs. One `enrollments.toml`, two rows, two owners: this is the row
    // the logout must not touch, and having it share the file is what makes
    // "must not touch" a claim about provenance rather than about paths.
    //
    // Its capability comes from the self-enroll route under a different
    // `device_id` purely because that is the mint this harness can reach
    // without an administrator principal; what makes the row an operator row is
    // that `ah login --bootstrap-token-file` wrote it (§2.4.4), which is what reconciliation
    // reads.
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .context("build HTTP client")?;
    let operator_mint: Value = http
        .post(format!(
            "{}/api/v1/executors/self-enroll",
            platform.rest_base
        ))
        .json(&json!({
            "device_id": "0011223344556677889900aabbccddee",
            "device_name": "operator-managed-host",
        }))
        .send()
        .await
        .context("mint the operator row's capability")?
        .json()
        .await
        .context("decode the operator mint")?;
    let operator_executor_id = operator_mint["executor_id"]
        .as_str()
        .with_context(|| format!("operator mint carries an executor_id; {}", log.context()))?
        .to_string();
    let operator_token = operator_mint["bootstrap_token"]
        .as_str()
        .with_context(|| format!("operator mint carries a bootstrap_token; {}", log.context()))?
        .to_string();

    let enroll_state = user.enroll_state_dir();
    let enroll_sock = root.join("oe.sock");
    std::fs::create_dir_all(&enroll_state).context("create the shared enrollment state dir")?;
    let install = Command::new(ah_bin())
        .arg("login")
        .arg("--state-dir")
        .arg(&enroll_state)
        .arg("--control-socket")
        .arg(&enroll_sock)
        .arg("--server")
        .arg(&platform.rest_base)
        .arg("--fleet-url")
        .arg(&platform.fleet_url)
        .arg("--enrollment")
        .arg("operator-row")
        .arg("--identity-provider")
        .arg("spiffe")
        .arg("--bootstrap-token")
        .arg(&operator_token)
        .env("HOME", &user.home)
        .env("AH_HOME", &user.ah_home)
        .stdin(Stdio::null())
        .stdout(log.stdio()?)
        .stderr(log.stdio()?)
        .status()
        .context("run ah login --bootstrap-token-file")?;
    assert!(
        install.success(),
        "ah login --bootstrap-token-file must succeed; {}",
        log.context()
    );

    let mut operator_daemon = ChildGuard(Some(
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

    // --- The auto row, from signing in ------------------------------------
    let login = user.run_ah(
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
        .with_context(|| format!("the daemon must come up; {}", log.context()))?;

    // Both executors must be connected before the logout means anything.
    let deadline = Instant::now() + ENROLL_TIMEOUT;
    let mut auto_executor_id = None;
    while Instant::now() < deadline {
        let rows: Vec<GatewayRow> = sqlx::query_as(
            "SELECT executor_id, owner_node, svid_serial FROM executor_gateways
              WHERE owner_node IS NOT NULL ORDER BY executor_id",
        )
        .fetch_all(&pool)
        .await
        .context("query gateways")?;
        if rows.len() == 2 {
            auto_executor_id = rows
                .into_iter()
                .map(|row| row.executor_id)
                .find(|id| id != &operator_executor_id);
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let auto_executor_id = auto_executor_id.with_context(|| {
        format!(
            "both the operator row and the auto row must be connected before the \
             logout; {}",
            log.context()
        )
    })?;
    log.record(format!(
        "auto={auto_executor_id} operator={operator_executor_id}"
    ));

    let auto_name = user
        .registry()
        .enrollments
        .iter()
        .find(|row| row.source == EnrollmentSource::Auto)
        .map(|row| row.name.clone())
        .with_context(|| format!("the auto row must exist before logout; {}", log.context()))?;
    let auto_dir = user.enroll_state_dir().join(&auto_name);
    assert!(
        auto_dir.join(&auto_name).join("cert.pem").is_file(),
        "the auto enrollment must have redeemed identity material on disk before \
         the logout, or 'wipes identity' proves nothing; {}",
        log.context()
    );

    // --- Sign out ---------------------------------------------------------
    let logout = user.run_ah(&["logout", "--server", &proxy.base, "--json"], &mut log)?;
    assert!(
        logout.status.success(),
        "ah logout must succeed; {}",
        log.context()
    );

    // The row is gone and so is every byte of its identity material.
    let registry = user.registry();
    assert!(
        registry.enrollments.iter().all(|row| row.source != EnrollmentSource::Auto),
        "ah logout must remove this host's auto enrollment; registry={:?}; {}",
        registry.enrollments,
        log.context()
    );
    assert!(
        !auto_dir.exists(),
        "ah logout must wipe the auto enrollment's identity material at {}; {}",
        auto_dir.display(),
        log.context()
    );

    // The connection loop is down: the server released that gateway.
    let released = {
        let deadline = Instant::now() + Duration::from_secs(GATEWAY_LEASE_TTL_SECS * 3);
        let mut released = false;
        while Instant::now() < deadline {
            let owner: Option<Option<String>> = sqlx::query_scalar(
                "SELECT owner_node FROM executor_gateways WHERE executor_id = ?",
            )
            .bind(&auto_executor_id)
            .fetch_optional(&pool)
            .await
            .context("poll auto gateway ownership")?;
            if matches!(owner, Some(None)) {
                released = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        released
    };
    assert!(
        released,
        "ah logout must tear down the auto connection loop; {}",
        log.context()
    );

    // …and the operator row is untouched: still owned, still leased, and still
    // in the registry the operator's own daemon reads.
    let operator_owner: Option<Option<String>> =
        sqlx::query_scalar("SELECT owner_node FROM executor_gateways WHERE executor_id = ?")
            .bind(&operator_executor_id)
            .fetch_optional(&pool)
            .await
            .context("read operator gateway ownership")?;
    assert!(
        matches!(operator_owner, Some(Some(_))),
        "an operator row on the same host must stay connected across a logout \
         (owner={operator_owner:?}); {}",
        log.context()
    );
    assert!(
        registry
            .get("operator-row")
            .is_some_and(|row| row.source == EnrollmentSource::Operator),
        "the operator row must survive in the same registry the auto row was \
         removed from; rows={:?}; {}",
        registry.enrollments,
        log.context()
    );
    assert!(
        enroll_state
            .join("operator-row")
            .join("operator-row")
            .join("cert.pem")
            .is_file(),
        "the operator row's identity material must survive the logout; {}",
        log.context()
    );

    // Its lease keeps advancing, which is only true of a live connection.
    let before: Option<String> =
        sqlx::query_scalar("SELECT lease_deadline FROM executor_gateways WHERE executor_id = ?")
            .bind(&operator_executor_id)
            .fetch_optional(&pool)
            .await
            .context("read operator lease")?
            .flatten();
    let before = before.with_context(|| {
        format!(
            "the operator gateway must carry a lease deadline; {}",
            log.context()
        )
    })?;
    let deadline = Instant::now() + Duration::from_secs(GATEWAY_LEASE_TTL_SECS * 3);
    let mut advanced = false;
    while Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let now: Option<String> = sqlx::query_scalar(
            "SELECT lease_deadline FROM executor_gateways WHERE executor_id = ?",
        )
        .bind(&operator_executor_id)
        .fetch_optional(&pool)
        .await
        .context("poll operator lease")?
        .flatten();
        if now.is_some_and(|now| now > before) {
            advanced = true;
            break;
        }
    }
    assert!(
        advanced,
        "the operator executor must still be heartbeating after the logout \
         (lease stuck at {before}); {}",
        log.context()
    );

    if let Some(mut child) = operator_daemon.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    if let Some(mut child) = platform.server.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    proxy.stop();
    Ok(())
}

// =============================================================================
// e2e_a_hand_over_keeps_the_executor_on_the_server
// =============================================================================

/// Auto-Daemonization § Automatic fleet enrollment, step 4 (amended
/// 2026-12-08, operator): a daemon drained for a hand-over says nothing to
/// its servers. It sends no `Goodbye`, and it does not close its enrollment
/// connection, so the server never releases the executor because of the
/// hand-over; the successor's enrollment takes the executor over. A
/// successful hand-over therefore never drops the executor, or the sessions
/// the server holds for it, from the server
/// (`issues/2026-12-08-a-hand-over-drain-announces-goodbye-so-the-hub-drops-the-executor-even-when-a-successor-takes-over.org`).
///
/// The hand-over is a real `ah server activate-installed-version` of the
/// same build (an external-immutable package root whose `bin/ah` is the
/// binary under test), from the logged-in daemon to its successor. The
/// server's database is polled throughout: the executor's gateway row must
/// never be released (`owner_node` NULL). The server's own log must hold no
/// decoded `Goodbye` for the executor, and afterwards the successor serves
/// and owns the same executor id.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn e2e_a_hand_over_keeps_the_executor_on_the_server() -> Result<()> {
    let mut log = TestLog::create(SUITE, "e2e_a_hand_over_keeps_the_executor_on_the_server")?;
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;
    let mut platform = start_platform(&root, &mut log).await?;
    let proxy = start_auth_proxy(&platform.rest_base).await?;
    let user = UserHost::new(&root)?;

    let login = user.run_ah(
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
        .with_context(|| format!("the daemon must come up; {}", log.context()))?;
    let predecessor = user
        .daemon_pid()
        .with_context(|| format!("the daemon's PID file names no pid; {}", log.context()))?;

    let pool = server_db(&platform.db_path).await?;
    let gateway = wait_for_claimed_gateway(&pool, ENROLL_TIMEOUT, &log).await?;
    let executor_id = gateway.executor_id.clone();
    log.record(format!(
        "enrolled executor_id={executor_id}, predecessor pid {predecessor}"
    ));

    // Watch the gateway row from now until the successor owns it: any poll
    // that finds it released is a drop the hand-over caused.
    let watching = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let watcher = {
        let pool = pool.clone();
        let executor_id = executor_id.clone();
        let watching = watching.clone();
        tokio::spawn(async move {
            let mut released_polls = 0usize;
            let mut polls = 0usize;
            while watching.load(std::sync::atomic::Ordering::SeqCst) {
                let owner: Option<Option<String>> = sqlx::query_scalar(
                    "SELECT owner_node FROM executor_gateways WHERE executor_id = ?",
                )
                .bind(&executor_id)
                .fetch_optional(&pool)
                .await
                .unwrap_or(None);
                polls += 1;
                if !matches!(owner, Some(Some(_))) {
                    released_polls += 1;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            (polls, released_polls)
        })
    };

    // The package root the activation hands over to: this build, as an
    // immutable root (the shape a Nix store path has).
    let version_dir = root.join("installed/agent-harbor-handover");
    std::fs::create_dir_all(version_dir.join("bin"))?;
    std::os::unix::fs::symlink(ah_bin(), version_dir.join("bin/ah"))?;
    let activation_store = root.join("activation-store");
    let mut activate = user.command();
    activate
        .args([
            "server",
            "activate-installed-version",
            "--installed-version-dir",
        ])
        .arg(&version_dir)
        .args(["--storage-mode", "external-immutable", "--activation-store"])
        .arg(&activation_store)
        .args(["--runtime-channel", "nix", "--pid-file"])
        .arg(&user.pid_file)
        .arg("--control-sock")
        .arg(&user.control_sock)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let activated = tokio::task::spawn_blocking(move || activate.output())
        .await
        .context("join the activation")?
        .context("run ah server activate-installed-version")?;
    log.record(format!(
        "activation: {:?}\nstdout: {}\nstderr: {}",
        activated.status,
        String::from_utf8_lossy(&activated.stdout),
        String::from_utf8_lossy(&activated.stderr)
    ));
    assert!(
        activated.status.success(),
        "the hand-over must succeed; {}",
        log.context()
    );
    let successor = user
        .daemon_pid()
        .with_context(|| format!("no daemon serves after the hand-over; {}", log.context()))?;
    assert_ne!(
        successor,
        predecessor,
        "a successor must serve after the hand-over; {}",
        log.context()
    );

    // The successor's enrollment owns the executor again.
    let reclaim_deadline = Instant::now() + ENROLL_TIMEOUT;
    let mut reclaimed = false;
    while Instant::now() < reclaim_deadline {
        let owner: Option<Option<String>> =
            sqlx::query_scalar("SELECT owner_node FROM executor_gateways WHERE executor_id = ?")
                .bind(&executor_id)
                .fetch_optional(&pool)
                .await
                .context("poll gateway ownership after the hand-over")?;
        if matches!(owner, Some(Some(_))) {
            reclaimed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    // Keep watching until the predecessor is gone: its exit is when a closed
    // connection would release the row.
    let _ = wait_until(Duration::from_secs(60), || {
        !ah_cli::daemon::is_pid_alive(predecessor)
    })
    .await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    watching.store(false, std::sync::atomic::Ordering::SeqCst);
    let (polls, released_polls) = watcher.await.context("join the gateway watcher")?;
    log.record(format!(
        "gateway polls {polls}, released in {released_polls}"
    ));

    let goodbye = platform
        .server_log()
        .lines()
        .any(|line| line.contains("Executor sent Goodbye") && line.contains(&executor_id));
    assert!(
        !goodbye,
        "a daemon drained for a hand-over must send no Goodbye for {executor_id}; {}",
        log.context()
    );
    assert_eq!(
        released_polls,
        0,
        "the server released executor {executor_id}'s gateway during the hand-over \
         ({released_polls} of {polls} polls): the hand-over dropped the executor; {}",
        log.context()
    );
    assert!(
        reclaimed,
        "the successor must own executor {executor_id}; {}",
        log.context()
    );
    let rows: Vec<GatewayRow> =
        sqlx::query_as("SELECT executor_id, owner_node, svid_serial FROM executor_gateways")
            .fetch_all(&pool)
            .await
            .context("list gateways after the hand-over")?;
    assert_eq!(
        rows.len(),
        1,
        "the machine must stay one fleet entry across the hand-over; rows={rows:?}; {}",
        log.context()
    );

    let _ = signal_daemon_stop(&user);
    if let Some(mut child) = platform.server.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    proxy.stop();
    Ok(())
}
