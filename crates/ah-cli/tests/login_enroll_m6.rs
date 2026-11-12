// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(unix)]

//! Login-First-Onboarding M6: `ah enroll` folded into `ah login`
//! (`specs/CLI/login.md` § Planned Changes,
//! `milestones/2026-10-22-Login-First-Onboarding-and-Vault-Sync.milestones.org`).
//!
//! * `test_login_m6_an_unattended_bootstrap_token_enrolls_the_host` —
//!   `ah login --bootstrap-token-file` enrolls a host with no interactive
//!   sign-in (no session is stored, stdin is closed, no browser or device
//!   grant runs), the host's enrollment-agent connects to the hub with the
//!   redeemed SVID, and a second run with `--unless-enrolled` changes nothing:
//!   the registry, the certificate, the hub's issued SVIDs and the live
//!   connection are byte-for-byte and epoch-for-epoch the same, even with the
//!   spent token file gone.
//! * `test_login_m6_an_api_key_file_enrolls_the_host` — in the unattended
//!   form, `ah login --api-key-file` mints the bootstrap token itself against
//!   the hub with the operator's API key (Self-Hosted-Fleet.md §3.2), records
//!   the fleet URL the hub returned when no `--fleet-url` is given, and the
//!   host connects with the SVID that token redeems; a second run with
//!   `--unless-enrolled` keeps that identity. Neither the key nor the minted
//!   token appears in the command's output.
//! * `test_login_m6_an_enrollment_outlives_the_sign_in` — a person signs in
//!   (`ah login --server <name>`), so the per-user daemon enrolls the machine
//!   automatically; `ah login status` answers that automatic enrollment from
//!   the daemon that runs it. Two operator enrollments are then made with
//!   `ah login --bootstrap-token-file`: a fresh one, and one that promotes the
//!   automatic enrollment in place, keeping its SVID. Both stay connected
//!   through the enrollment-agent after `ah logout` signs the person out, and
//!   `ah logout --enrollment <NAME>` removes each and wipes its identity.
//! * `test_login_m6_status_reports_identity_and_dial_target_offline` —
//!   `ah login status --json` with no daemon running reports each
//!   enrollment's dialed address and its identity certificate's expiry, read
//!   from the registry and the certificate on disk, and says why there is no
//!   live status; an expired certificate is reported as expired.
//! * `test_login_m6_ah_enroll_is_unknown` — `ah enroll`, in every form, fails
//!   as an unknown command and writes nothing, and `ah --help` names
//!   `ah login` for enrollment.
//!
//! Nothing is mocked or faked. The hubs are real `ah server start` processes
//! (REST + fleet QUIC over one database, API-key authenticated, real SVID CA);
//! the per-user daemon is the one `ah login` itself spawns; the executor is a
//! real `ah server enrollment-agent` process; every command is the real `ah`
//! binary. Bootstrap tokens are minted through the hub's operator route
//! (`POST /api/v1/executors/bootstrap-token`), exactly as
//! `ah executors mint-token` does. "Connected" is read from the hub's own
//! database: the `executor_gateways` lease is written only after the access
//! point verified the QUIC peer's SVID.
//!
//! Each test writes its own log under `target/test-logs/ah-cli/<suite>/` and
//! names it (with its size) in every failure message.

use ah_process_output::ReliableOutput;
#[path = "common/fleet_connect_harness.rs"]
mod fleet_connect_harness;
#[path = "common/oss_hub_harness.rs"]
mod oss_hub_harness;

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use ah_enroll_config::{EnrollmentRegistry, EnrollmentSource};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;

const SUITE: &str = "login-enroll-m6";

/// The catalog name the sign-in test registers its hub under.
const SERVER_NAME: &str = "hub-m6";

/// How long a connection's state may take to settle (redemption, the QUIC
/// handshake, a reload, a hand-over between the two daemons).
const SETTLE_TIMEOUT: Duration = Duration::from_secs(180);

/// How long a connection must stay up, unchanged, after the sign-out to count
/// as having outlived it: longer than the hub's gateway lease (15 s), so a
/// connection that had silently ended would have let its lease lapse.
const OUTLIVE_WINDOW: Duration = Duration::from_secs(20);

// =============================================================================
// Shared helpers
// =============================================================================

/// Write `contents` to `path`, mode 0600 (a token file, as a deployment has it).
fn write_secret(path: &Path, contents: &str) -> Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("create {}", path.display()))?;
    file.write_all(contents.as_bytes())?;
    Ok(())
}

/// Every file named `name` under `root`.
fn find_files(root: &Path, name: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.file_name().is_some_and(|n| n == name) {
                found.push(path);
            }
        }
    }
    found
}

/// Mint an operator bootstrap token on a hub that authenticates with `api_key`;
/// returns `(token, executor_id)`.
async fn mint_token(rest_base: &str, api_key: &str, display_id: &str) -> Result<(String, String)> {
    let response = reqwest::Client::new()
        .post(format!("{rest_base}/api/v1/executors/bootstrap-token"))
        .header(reqwest::header::AUTHORIZATION, format!("ApiKey {api_key}"))
        .json(&serde_json::json!({ "executor_id": display_id, "expires_in_seconds": 900 }))
        .send()
        .await
        .context("POST bootstrap-token")?;
    ensure!(
        response.status().is_success(),
        "mint failed: {}",
        response.status()
    );
    let body: Value = response.json().await.context("decode mint")?;
    Ok((
        body["bootstrap_token"].as_str().context("bootstrap_token")?.to_string(),
        body["executor_id"].as_str().context("executor_id")?.to_string(),
    ))
}

/// `(owner_node, svid_serial, epoch)` of the executor's gateway lease row.
async fn gateway_row(
    db_path: &Path,
    executor_id: &str,
) -> Result<Option<(Option<String>, Option<String>, i64)>> {
    let pool = fleet_connect_harness::server_db(db_path).await?;
    let row = sqlx::query_as(
        "SELECT owner_node, svid_serial, epoch FROM executor_gateways WHERE executor_id = ?",
    )
    .bind(executor_id)
    .fetch_optional(&pool)
    .await
    .context("query executor_gateways")?;
    pool.close().await;
    Ok(row)
}

/// Wait until `executor_id` holds a claimed lease with `epoch > after_epoch`;
/// returns `(serial, epoch)`.
async fn wait_connected(
    db_path: &Path,
    executor_id: &str,
    after_epoch: i64,
    context: &dyn Fn() -> String,
) -> Result<(String, i64)> {
    let deadline = Instant::now() + SETTLE_TIMEOUT;
    let mut last = None;
    while Instant::now() < deadline {
        if let Ok(row) = gateway_row(db_path, executor_id).await {
            if let Some((Some(_), Some(serial), epoch)) = &row {
                if *epoch > after_epoch {
                    return Ok((serial.clone(), *epoch));
                }
            }
            last = row;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    bail!(
        "executor {executor_id} never connected past epoch {after_epoch}; last row {last:?}; {}",
        context()
    )
}

/// Decode `ah login status --json` into its rows.
fn status_rows(output: &Output, context: &str) -> Result<Vec<Value>> {
    ensure!(
        output.status.success(),
        "ah login status --json failed: {}; {context}",
        String::from_utf8_lossy(&output.stderr)
    );
    let parsed: Value = serde_json::from_slice(&output.stdout).with_context(|| {
        format!(
            "ah login status --json must print JSON: {}; {context}",
            String::from_utf8_lossy(&output.stdout)
        )
    })?;
    parsed
        .as_array()
        .cloned()
        .with_context(|| format!("an array of rows: {parsed}; {context}"))
}

fn row_named<'a>(rows: &'a [Value], name: &str) -> Option<&'a Value> {
    rows.iter().find(|row| row["name"] == name)
}

// =============================================================================
// test_login_m6_an_unattended_bootstrap_token_enrolls_the_host
// =============================================================================

/// One executor host, driven through `ah login` with its own enrollment state
/// and no reachable per-user daemon.
struct UnattendedHost {
    host: oss_hub_harness::ExecutorHost,
    /// A PID file no daemon writes: `ah login status` must not find the
    /// developer's own per-user daemon and report its enrollments.
    no_daemon_pid_file: PathBuf,
}

impl UnattendedHost {
    fn command(&self) -> Command {
        let mut command = Command::new(oss_hub_harness::ah_bin());
        command
            .env("AH_HOME", &self.host.home)
            .env("HOME", &self.host.home)
            .env("AH_DAEMON_PID_FILE", &self.no_daemon_pid_file)
            .env_remove("AH_EXECUTOR_BOOTSTRAP_TOKEN")
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("AH_REST_BASE_URL")
            .stdin(Stdio::null());
        command
    }

    /// `ah login --bootstrap-token-file …`: the declarative, headless form.
    fn login_unattended(
        &self,
        hub: &oss_hub_harness::Hub,
        token_file: &Path,
        log: &mut oss_hub_harness::TestLog,
    ) -> Result<Output> {
        let output = self
            .command()
            .arg("login")
            .arg("--state-dir")
            .arg(&self.host.state_dir)
            .arg("--control-socket")
            .arg(&self.host.control_sock)
            .arg("--server")
            .arg(hub.rest_base())
            .arg("--fleet-url")
            .arg(hub.fleet_url())
            .args(["--enrollment", "hub", "--default", "--unless-enrolled"])
            .arg("--bootstrap-token-file")
            .arg(token_file)
            .reliable_output()
            .context("run ah login --bootstrap-token-file")?;
        log.record(format!(
            "$ ah login --bootstrap-token-file …\nstatus={:?}\nstdout={}\nstderr={}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
        Ok(output)
    }

    /// `ah login --api-key-file … --unless-enrolled`, with no `--fleet-url`:
    /// the unattended form minting its own bootstrap token.
    fn login_with_api_key(
        &self,
        hub: &oss_hub_harness::Hub,
        key_file: &Path,
        log: &mut oss_hub_harness::TestLog,
    ) -> Result<Output> {
        let output = self
            .command()
            .arg("login")
            .arg("--state-dir")
            .arg(&self.host.state_dir)
            .arg("--control-socket")
            .arg(&self.host.control_sock)
            .arg("--server")
            .arg(hub.rest_base())
            .args(["--enrollment", "hub", "--default", "--unless-enrolled"])
            .arg("--api-key-file")
            .arg(key_file)
            .env_remove("AH_API_KEY")
            .reliable_output()
            .context("run ah login --api-key-file")?;
        log.record(format!(
            "$ ah login --api-key-file …\nstatus={:?}\nstdout={}\nstderr={}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
        Ok(output)
    }

    fn login_status_json(&self, log: &mut oss_hub_harness::TestLog) -> Result<Vec<Value>> {
        let output = self
            .command()
            .args(["login", "status", "--json", "--state-dir"])
            .arg(&self.host.state_dir)
            .arg("--control-socket")
            .arg(&self.host.control_sock)
            .reliable_output()
            .context("run ah login status --json")?;
        log.record(format!(
            "$ ah login status --json\nstatus={:?}\nstdout={}\nstderr={}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
        status_rows(&output, &log.context())
    }

    fn registry_bytes(&self) -> Vec<u8> {
        std::fs::read(self.host.state_dir.join("enrollments.toml")).unwrap_or_default()
    }

    fn cert_path(&self) -> PathBuf {
        self.host.state_dir.join("hub").join("hub").join("cert.pem")
    }
}

async fn issued_svid_count(db_path: &Path, executor_id: &str) -> Result<i64> {
    let pool = oss_hub_harness::server_db(db_path).await?;
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM issued_svids WHERE vm_id = ? AND revoked_at IS NULL",
    )
    .bind(executor_id)
    .fetch_one(&pool)
    .await
    .context("count issued_svids")?;
    pool.close().await;
    Ok(count)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_login_m6_an_unattended_bootstrap_token_enrolls_the_host() -> Result<()> {
    let mut log = oss_hub_harness::TestLog::create(
        SUITE,
        "test_login_m6_an_unattended_bootstrap_token_enrolls_the_host",
    )?;
    let tmp = tempfile::tempdir().context("tempdir")?;
    let hub = oss_hub_harness::Hub::new(tmp.path().join("hub-home"), "m6-unattended")?;
    let _server = hub.start(&[], &mut log, "hub start").await?;

    let host = UnattendedHost {
        host: oss_hub_harness::ExecutorHost::under(tmp.path(), "executor")?,
        no_daemon_pid_file: tmp.path().join("no-daemon.pid"),
    };
    let (token, executor_id) = hub.mint_token("m6-unattended-executor").await?;
    let token_file = tmp.path().join("bootstrap.token");
    write_secret(&token_file, &format!("{token}\n"))?;

    // --- The unattended form enrolls, and signs nobody in -----------------
    let first = host.login_unattended(&hub, &token_file, &mut log)?;
    let stdout = String::from_utf8_lossy(&first.stdout).to_string();
    ensure!(
        first.status.success() && stdout.contains("enrollment 'hub' installed"),
        "ah login --bootstrap-token-file must install the enrollment: {stdout}; {}",
        log.context()
    );
    let sessions = find_files(&host.host.home, "session.json");
    ensure!(
        sessions.is_empty(),
        "an unattended enrollment must not store a sign-in session: {sessions:?}; {}",
        log.context()
    );
    let registry =
        EnrollmentRegistry::load_or_default(&host.host.state_dir.join("enrollments.toml"))?;
    let row = registry.get("hub").context("the registry holds the enrollment")?;
    ensure!(
        row.source == EnrollmentSource::Operator
            && row.remote_server == hub.rest_base()
            && row.fleet_url.as_deref() == Some(hub.fleet_url().as_str())
            && registry.default.as_deref() == Some("hub"),
        "the row is the operator enrollment the flags describe: {row:?}; {}",
        log.context()
    );

    // --- The host's enrollment-agent connects with the redeemed SVID -------
    let _agent = host.host.spawn_daemon(&mut log, "enrollment-agent", &[])?;
    let (serial, epoch) =
        oss_hub_harness::wait_for_connection(&hub.db_path, &executor_id, None, 0, &mut log).await?;
    ensure!(
        host.cert_path().is_file(),
        "the redeemed SVID is on disk at {}; {}",
        host.cert_path().display(),
        log.context()
    );

    // `ah login status` reports the connection from the enrollment-agent.
    let deadline = Instant::now() + SETTLE_TIMEOUT;
    let status = loop {
        let rows = host.login_status_json(&mut log)?;
        if let Some(row) = row_named(&rows, "hub").filter(|row| row["connection"] == "connected") {
            break row.clone();
        }
        ensure!(
            Instant::now() < deadline,
            "ah login status never reported the enrollment connected: {rows:?}; {}",
            log.context()
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    };
    ensure!(
        status["source"] == "operator"
            && status["dialed_address"] == hub.fleet_url().as_str()
            && status["expired"] == false
            && status["not_after"].as_str().is_some()
            && status.get("connecting_since").is_none()
            && status["attempt"].as_u64().is_some_and(|n| n >= 1)
            && status.get("no_live_status").is_none(),
        "ah login status reports the live connection's fields: {status}; {}",
        log.context()
    );

    // --- A second run with --unless-enrolled changes nothing ---------------
    let registry_before = host.registry_bytes();
    let cert_before = std::fs::read(host.cert_path())?;
    let svids_before = issued_svid_count(&hub.db_path, &executor_id).await?;
    ensure!(svids_before == 1, "one SVID was issued; {}", log.context());

    let second = host.login_unattended(&hub, &token_file, &mut log)?;
    // The declarative re-run of a later boot, after the spent token is gone.
    std::fs::remove_file(&token_file)?;
    let third = host.login_unattended(&hub, &token_file, &mut log)?;
    for (label, output) in [("second", &second), ("third", &third)] {
        let stdout = String::from_utf8_lossy(&output.stdout);
        ensure!(
            output.status.success()
                && stdout.contains("enrollment 'hub' already holds an identity; left unchanged"),
            "the {label} run must leave the enrollment as it is: {stdout}; {}",
            log.context()
        );
    }
    ensure!(
        host.registry_bytes() == registry_before,
        "--unless-enrolled must not rewrite the registry; {}",
        log.context()
    );
    ensure!(
        std::fs::read(host.cert_path())? == cert_before,
        "--unless-enrolled must keep the identity; {}",
        log.context()
    );
    ensure!(
        issued_svid_count(&hub.db_path, &executor_id).await? == 1,
        "--unless-enrolled must not redeem another SVID; {}",
        log.context()
    );
    let row = gateway_row(&hub.db_path, &executor_id).await?;
    ensure!(
        matches!(&row, Some((Some(_), Some(s), e)) if *s == serial && *e == epoch),
        "the live connection is untouched (serial {serial}, epoch {epoch}): {row:?}; {}",
        log.context()
    );
    Ok(())
}

// =============================================================================
// test_login_m6_an_api_key_file_enrolls_the_host
// =============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_login_m6_an_api_key_file_enrolls_the_host() -> Result<()> {
    let mut log =
        oss_hub_harness::TestLog::create(SUITE, "test_login_m6_an_api_key_file_enrolls_the_host")?;
    let tmp = tempfile::tempdir().context("tempdir")?;
    let hub = oss_hub_harness::Hub::new(tmp.path().join("hub-home"), "m6-api-key")?;
    let _server = hub.start(&[], &mut log, "hub start").await?;

    let host = UnattendedHost {
        host: oss_hub_harness::ExecutorHost::under(tmp.path(), "executor")?,
        no_daemon_pid_file: tmp.path().join("no-daemon.pid"),
    };
    let key_file = tmp.path().join("operator.apikey");
    write_secret(&key_file, &format!("{}\n", hub.api_key))?;

    // --- The unattended form mints, enrolls, and signs nobody in ----------
    let first = host.login_with_api_key(&hub, &key_file, &mut log)?;
    let stdout = String::from_utf8_lossy(&first.stdout).to_string();
    let stderr = String::from_utf8_lossy(&first.stderr).to_string();
    ensure!(
        first.status.success() && stdout.contains("enrollment 'hub' installed"),
        "ah login --api-key-file must install the enrollment: {stdout}; {}",
        log.context()
    );
    let sessions = find_files(&host.host.home, "session.json");
    ensure!(
        sessions.is_empty(),
        "an unattended enrollment must not store a sign-in session: {sessions:?}; {}",
        log.context()
    );
    let registry =
        EnrollmentRegistry::load_or_default(&host.host.state_dir.join("enrollments.toml"))?;
    let row = registry.get("hub").context("the registry holds the enrollment")?;
    ensure!(
        row.source == EnrollmentSource::Operator
            && row.remote_server == hub.rest_base()
            && row.fleet_url.as_deref() == Some(hub.fleet_url().as_str())
            && registry.default.as_deref() == Some("hub"),
        "with no --fleet-url the row records the fleet URL the hub's mint returned: {row:?}; {}",
        log.context()
    );

    // The executor id is the one the minted token names; read it from the
    // staged payload before the agent redeems it.
    let staged: Value = serde_json::from_slice(&std::fs::read(
        host.host.state_dir.join("hub").join("bootstrap.json"),
    )?)?;
    let executor_id = staged["vm_id"].as_str().context("staged vm_id")?.to_string();
    let token = staged["enrollment"]["token"].as_str().context("staged token")?.to_string();
    for secret in [hub.api_key.as_str(), token.as_str()] {
        ensure!(
            !stdout.contains(secret) && !stderr.contains(secret),
            "neither the API key nor the minted token may be printed; {}",
            log.context()
        );
    }

    // --- The host's enrollment-agent connects with the redeemed SVID -------
    let _agent = host.host.spawn_daemon(&mut log, "enrollment-agent", &[])?;
    let (serial, epoch) =
        oss_hub_harness::wait_for_connection(&hub.db_path, &executor_id, None, 0, &mut log).await?;

    // --- A second run keeps the identity ------------------------------------
    let registry_before = host.registry_bytes();
    let cert_before = std::fs::read(host.cert_path())?;
    ensure!(
        issued_svid_count(&hub.db_path, &executor_id).await? == 1,
        "one SVID was issued; {}",
        log.context()
    );
    let second = host.login_with_api_key(&hub, &key_file, &mut log)?;
    let stdout = String::from_utf8_lossy(&second.stdout);
    ensure!(
        second.status.success()
            && stdout.contains("enrollment 'hub' already holds an identity; left unchanged"),
        "the second run must leave the enrollment as it is: {stdout}; {}",
        log.context()
    );
    ensure!(
        host.registry_bytes() == registry_before && std::fs::read(host.cert_path())? == cert_before,
        "--unless-enrolled must keep the registry and the identity; {}",
        log.context()
    );
    ensure!(
        issued_svid_count(&hub.db_path, &executor_id).await? == 1,
        "--unless-enrolled must not redeem another SVID; {}",
        log.context()
    );
    let row = gateway_row(&hub.db_path, &executor_id).await?;
    ensure!(
        matches!(&row, Some((Some(_), Some(s), e)) if *s == serial && *e == epoch),
        "the live connection is untouched (serial {serial}, epoch {epoch}): {row:?}; {}",
        log.context()
    );
    Ok(())
}

// =============================================================================
// test_login_m6_an_enrollment_outlives_the_sign_in
// =============================================================================

/// Stops the per-user daemon `ah login` spawned when the test ends.
struct DaemonStop<'a>(&'a fleet_connect_harness::UserHost);

impl Drop for DaemonStop<'_> {
    fn drop(&mut self) {
        if self.0.daemon_pid().is_some() {
            let _ = fleet_connect_harness::signal_daemon_stop(self.0);
        }
    }
}

/// Run `ah login status --json` on `user`'s machine and wait until `check`
/// accepts the rows; returns them.
async fn wait_for_status(
    user: &fleet_connect_harness::UserHost,
    log: &mut fleet_connect_harness::TestLog,
    what: &str,
    check: impl Fn(&[Value]) -> bool,
) -> Result<Vec<Value>> {
    let deadline = Instant::now() + SETTLE_TIMEOUT;
    loop {
        let output = user.run_ah(&["login", "status", "--json"], log)?;
        let rows = status_rows(&output, &log.context())?;
        if check(&rows) {
            return Ok(rows);
        }
        ensure!(
            Instant::now() < deadline,
            "ah login status never showed {what}: {rows:?}; {}",
            log.context()
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

fn connected_operator(rows: &[Value], name: &str) -> bool {
    row_named(rows, name)
        .is_some_and(|row| row["source"] == "operator" && row["connection"] == "connected")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_login_m6_an_enrollment_outlives_the_sign_in() -> Result<()> {
    let mut log = fleet_connect_harness::TestLog::create(
        SUITE,
        "test_login_m6_an_enrollment_outlives_the_sign_in",
    )?;
    let tmp = tempfile::tempdir().context("tempdir")?;
    let root = fleet_connect_harness::canonical_root(&tmp)?;
    let mut platform = fleet_connect_harness::start_platform_authenticated(&root, &mut log).await?;
    let api_key = platform.api_key.clone().context("the platform carries an API key")?;
    let user = fleet_connect_harness::UserHost::new(&root)?;
    let _daemon_stop = DaemonStop(&user);

    // --- A person signs in; the per-user daemon enrolls the machine -------
    let key_file = user.home.join("hub.apikey");
    std::fs::write(&key_file, format!("{api_key}\n"))?;
    let add = user.run_ah(
        &[
            "servers",
            "add",
            SERVER_NAME,
            &platform.rest_base,
            "--api-key-file",
            &key_file.to_string_lossy(),
        ],
        &mut log,
    )?;
    ensure!(add.status.success(), "ah servers add; {}", log.context());
    let login = user.run_ah(&["login", "--server", SERVER_NAME], &mut log)?;
    ensure!(login.status.success(), "ah login; {}", log.context());

    let pool = fleet_connect_harness::server_db(&platform.db_path).await?;
    let auto_gateway = fleet_connect_harness::wait_for_claimed_gateway(
        &pool,
        fleet_connect_harness::ENROLL_TIMEOUT,
        &log,
    )
    .await?;
    pool.close().await;
    let auto_executor = auto_gateway.executor_id.clone();
    let auto_serial = auto_gateway.svid_serial.clone().context("a claimed lease has a serial")?;
    let auto_name = url::Url::parse(&platform.rest_base)?
        .host_str()
        .context("the hub URL has a host")?
        .to_string();
    let ctx = log.context();
    let (_, auto_epoch) =
        wait_connected(&platform.db_path, &auto_executor, 0, &|| ctx.clone()).await?;

    // `ah login status` answers the automatic enrollment from the daemon that
    // runs it: no enrollment-agent is running yet, so a live `connection` can
    // only have come from the per-user daemon.
    let rows = wait_for_status(
        &user,
        &mut log,
        "the automatic enrollment connected",
        |rows| {
            row_named(rows, &auto_name)
                .is_some_and(|row| row["source"] == "auto" && row["connection"] == "connected")
        },
    )
    .await?;
    let auto_row = row_named(&rows, &auto_name).expect("just matched");
    ensure!(
        auto_row["dialed_address"] == platform.fleet_url.as_str()
            && auto_row["expired"] == false
            && auto_row.get("no_live_status").is_none(),
        "the daemon reports the automatic enrollment's dial target and identity: {auto_row}; {}",
        log.context()
    );

    // --- The host's enrollment-agent, for operator enrollments -------------
    let agent_log = log.path.with_extension("enrollment-agent.log");
    let _agent = fleet_connect_harness::ChildGuard(Some(
        user.command()
            .args([
                "server",
                "enrollment-agent",
                "--dev-mode-allow-missing-groups",
                "--idle-shutdown",
                "never",
                "--pid-file",
            ])
            .arg(root.join("enroll-agent.pid"))
            .env("AH_LOG_FILE", &agent_log)
            .env("RUST_LOG", "info")
            .stdout(log.stdio()?)
            .stderr(log.stdio()?)
            .spawn()
            .context("spawn ah server enrollment-agent")?,
    ));
    log.record(format!("enrollment-agent log: {}", agent_log.display()));
    // The agent loads the registry and only then binds its control socket; a
    // reload sent in between would be lost, so wait until it answers.
    let agent_socket = user.runtime.join("agent-harbor").join("enrollment-daemon.ctl.sock");
    let deadline = Instant::now() + SETTLE_TIMEOUT;
    while std::os::unix::net::UnixStream::connect(&agent_socket).is_err() {
        ensure!(
            Instant::now() < deadline,
            "the enrollment-agent never bound {}; {}",
            agent_socket.display(),
            log.context()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // --- A fresh operator enrollment ---------------------------------------
    let (ops_token, ops_executor) =
        mint_token(&platform.rest_base, &api_key, "m6-operator-executor").await?;
    let ops_token_file = root.join("ops.token");
    write_secret(&ops_token_file, &ops_token)?;
    let ops = user.run_ah(
        &[
            "login",
            "--server",
            &platform.rest_base,
            "--fleet-url",
            &platform.fleet_url,
            "--enrollment",
            "ops",
            "--bootstrap-token-file",
            &ops_token_file.to_string_lossy(),
        ],
        &mut log,
    )?;
    ensure!(
        ops.status.success()
            && String::from_utf8_lossy(&ops.stdout).contains("enrollment 'ops' installed"),
        "ah login --bootstrap-token-file must install 'ops'; {}",
        log.context()
    );

    // --- Promoting the automatic enrollment, with a bootstrap token --------
    // Named by the hub's host, as the automatic one is, so this is the
    // promotion of §2.4.4; it keeps the SVID the daemon's self-enrollment
    // obtained, and the token goes unused.
    let (promote_token, _) =
        mint_token(&platform.rest_base, &api_key, "m6-promotion-token").await?;
    let promote_token_file = root.join("promote.token");
    write_secret(&promote_token_file, &promote_token)?;
    let promote = user.run_ah(
        &[
            "login",
            "--server",
            SERVER_NAME,
            "--bootstrap-token-file",
            &promote_token_file.to_string_lossy(),
        ],
        &mut log,
    )?;
    let promote_stdout = String::from_utf8_lossy(&promote.stdout).to_string();
    ensure!(
        promote.status.success()
            && promote_stdout.contains(&format!("enrollment '{auto_name}' promoted to operator"))
            && promote_stdout.contains("the bootstrap token was not used"),
        "a bootstrap token for the signed-in hub must promote its enrollment: {promote_stdout}; {}",
        log.context()
    );
    let registry = user.registry();
    let promoted = registry.get(&auto_name).context("the promoted row")?;
    ensure!(
        promoted.source == EnrollmentSource::Operator
            && promoted.fleet_url.as_deref() == Some(platform.fleet_url.as_str()),
        "the promoted row is operator-owned and keeps its fleet URL: {promoted:?}; {}",
        log.context()
    );

    // Both are connected through the enrollment-agent; the promoted one is the
    // same executor with the same SVID, on a new lease.
    let ctx = log.context();
    let (ops_serial, ops_epoch) =
        wait_connected(&platform.db_path, &ops_executor, 0, &|| ctx.clone()).await?;
    let (promoted_serial, promoted_epoch) =
        wait_connected(&platform.db_path, &auto_executor, auto_epoch, &|| {
            ctx.clone()
        })
        .await?;
    ensure!(
        promoted_serial == auto_serial,
        "the promotion keeps the automatic enrollment's SVID ({auto_serial} -> \
         {promoted_serial}); {}",
        log.context()
    );
    wait_for_status(
        &user,
        &mut log,
        "both operator enrollments connected",
        |rows| connected_operator(rows, "ops") && connected_operator(rows, &auto_name),
    )
    .await?;

    // --- The person signs out; the operator enrollments stay ---------------
    let logout = user.run_ah(&["logout", "--server", SERVER_NAME], &mut log)?;
    let logout_stdout = String::from_utf8_lossy(&logout.stdout).to_string();
    ensure!(
        logout.status.success() && !logout_stdout.contains("Removed this computer from the fleet"),
        "ah logout signs out and removes no operator enrollment: {logout_stdout}; {}",
        log.context()
    );
    let sessions = find_files(&user.ah_home, "session.json")
        .into_iter()
        .chain(find_files(&user.home, "session.json"))
        .filter(|path| {
            std::fs::read_to_string(path).is_ok_and(|raw| raw.contains(platform.rest_base.as_str()))
        })
        .collect::<Vec<_>>();
    ensure!(
        sessions.is_empty(),
        "ah logout removes the sign-in session: {sessions:?}; {}",
        log.context()
    );
    tokio::time::sleep(OUTLIVE_WINDOW).await;
    for (name, executor, serial, epoch) in [
        ("ops", &ops_executor, &ops_serial, ops_epoch),
        (
            auto_name.as_str(),
            &auto_executor,
            &promoted_serial,
            promoted_epoch,
        ),
    ] {
        let row = gateway_row(&platform.db_path, executor).await?;
        ensure!(
            matches!(&row, Some((Some(_), Some(s), e)) if s == serial && *e == epoch),
            "'{name}' stays connected on the same lease across the sign-out \
             (serial {serial}, epoch {epoch}): {row:?}; {}",
            log.context()
        );
    }
    let rows = wait_for_status(
        &user,
        &mut log,
        "the operator enrollments after logout",
        |rows| connected_operator(rows, "ops") && connected_operator(rows, &auto_name),
    )
    .await?;
    log.record(format!("status after logout: {rows:?}"));
    let registry = user.registry();
    ensure!(
        registry.get("ops").is_some() && registry.get(&auto_name).is_some(),
        "the operator rows outlive the sign-out: {:?}; {}",
        registry.enrollments,
        log.context()
    );

    // --- ah logout --enrollment removes each and wipes its identity --------
    for (name, executor) in [("ops", &ops_executor), (auto_name.as_str(), &auto_executor)] {
        let removed = user.run_ah(&["logout", "--enrollment", name], &mut log)?;
        ensure!(
            removed.status.success(),
            "ah logout --enrollment {name}; {}",
            log.context()
        );
        ensure!(
            user.registry().get(name).is_none(),
            "ah logout --enrollment {name} removes the row; {}",
            log.context()
        );
        let identity = user.enroll_state_dir().join(name);
        ensure!(
            !identity.exists(),
            "ah logout --enrollment {name} wipes {}; {}",
            identity.display(),
            log.context()
        );
        // The enrollment-agent let the connection go: the hub's lease is
        // released (or lapses).
        let deadline = Instant::now() + SETTLE_TIMEOUT;
        loop {
            let row = gateway_row(&platform.db_path, executor).await?;
            let listed =
                fleet_connect_harness::list_executors_authed(&platform.rest_base, Some(&api_key))
                    .await
                    .unwrap_or_default();
            let healthy = listed
                .iter()
                .any(|item| item["id"] == executor.as_str() && item["health"] == "healthy");
            if matches!(&row, None | Some((None, _, _))) || !healthy {
                break;
            }
            ensure!(
                Instant::now() < deadline,
                "'{name}' must disconnect once removed: {row:?}; {}",
                log.context()
            );
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
    let output = user.run_ah(&["login", "status", "ops"], &mut log)?;
    ensure!(
        !output.status.success()
            && String::from_utf8_lossy(&output.stderr).contains("enrollment 'ops' not found"),
        "a removed enrollment is gone from ah login status; {}",
        log.context()
    );

    if let Some(mut child) = platform.server.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    Ok(())
}

// =============================================================================
// test_login_m6_status_reports_identity_and_dial_target_offline
// =============================================================================

/// A self-signed certificate valid until `not_after`, as the `files`
/// identity provider would read it; returns `(cert_path, key_path)`.
fn write_identity(dir: &Path, label: &str, not_after: (i32, u8, u8)) -> Result<(PathBuf, PathBuf)> {
    let mut params = rcgen::CertificateParams::new(vec!["executor.example".to_string()])?;
    params.not_before = rcgen::date_time_ymd(2020, 1, 1);
    params.not_after = rcgen::date_time_ymd(not_after.0, not_after.1, not_after.2);
    let key = rcgen::KeyPair::generate()?;
    let cert = params.self_signed(&key)?;
    let cert_path = dir.join(format!("{label}.crt"));
    let key_path = dir.join(format!("{label}.key"));
    std::fs::write(&cert_path, cert.pem())?;
    write_secret(&key_path, &key.serialize_pem())?;
    Ok((cert_path, key_path))
}

#[test]
#[serial_test::serial]
fn test_login_m6_status_reports_identity_and_dial_target_offline() -> Result<()> {
    let mut log = fleet_connect_harness::TestLog::create(
        SUITE,
        "test_login_m6_status_reports_identity_and_dial_target_offline",
    )?;
    let tmp = tempfile::tempdir().context("tempdir")?;
    let state = tmp.path().join("enrollment-daemon");
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home)?;
    let run = |args: &[&str], log: &mut fleet_connect_harness::TestLog| -> Result<Output> {
        let output = Command::new(fleet_connect_harness::ah_bin())
            .args(args)
            .arg("--state-dir")
            .arg(&state)
            .arg("--control-socket")
            .arg(tmp.path().join("no-agent.sock"))
            .env("HOME", &home)
            .env("AH_HOME", &home)
            .env("AH_DAEMON_PID_FILE", tmp.path().join("no-daemon.pid"))
            .env_remove("AH_EXECUTOR_BOOTSTRAP_TOKEN")
            .stdin(Stdio::null())
            .reliable_output()
            .context("run ah")?;
        log.record(format!(
            "$ ah {}\nstatus={:?}\nstdout={}\nstderr={}",
            args.join(" "),
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
        Ok(output)
    };

    let (valid_cert, valid_key) = write_identity(tmp.path(), "valid", (2099, 1, 1))?;
    let (expired_cert, expired_key) = write_identity(tmp.path(), "expired", (2021, 1, 1))?;
    for (name, cert, key) in [
        ("valid", &valid_cert, &valid_key),
        ("expired", &expired_cert, &expired_key),
    ] {
        let output = run(
            &[
                "login",
                "--server",
                "https://ops.example:8443",
                "--fleet-url",
                "https://ops.example:4433",
                "--enrollment",
                name,
                "--identity-provider",
                "files",
                "--identity-cert",
                &cert.to_string_lossy(),
                "--identity-key",
                &key.to_string_lossy(),
            ],
            &mut log,
        )?;
        ensure!(
            output.status.success(),
            "ah login --identity-provider files; {}",
            log.context()
        );
    }
    // A row with no fleet URL dials its server.
    let output = run(
        &[
            "login",
            "--server",
            "https://plain.example:8443",
            "--enrollment",
            "plain",
            "--identity-provider",
            "exec",
            "--identity-exec-command",
            "/bin/false",
        ],
        &mut log,
    )?;
    ensure!(
        output.status.success(),
        "ah login --identity-provider exec; {}",
        log.context()
    );

    let output = run(&["login", "status", "--json"], &mut log)?;
    let rows = status_rows(&output, &log.context())?;
    let valid = row_named(&rows, "valid").context("the valid row")?;
    let expired = row_named(&rows, "expired").context("the expired row")?;
    let plain = row_named(&rows, "plain").context("the plain row")?;
    ensure!(
        valid["dialed_address"] == "https://ops.example:4433"
            && valid["not_after"] == "2099-01-01T00:00:00Z"
            && valid["expired"] == false
            && valid["no_live_status"] == "daemon_offline"
            && valid["source"] == "operator",
        "the valid row: {valid}; {}",
        log.context()
    );
    ensure!(
        expired["not_after"] == "2021-01-01T00:00:00Z" && expired["expired"] == true,
        "the expired row: {expired}; {}",
        log.context()
    );
    ensure!(
        plain["dialed_address"] == "https://plain.example:8443"
            && plain.get("not_after").is_none()
            && plain.get("expired").is_none(),
        "a row with no fleet URL dials its server, and an exec identity has no \
         certificate on disk: {plain}; {}",
        log.context()
    );

    let output = run(&["login", "status", "expired"], &mut log)?;
    let line = String::from_utf8_lossy(&output.stdout).to_string();
    ensure!(
        output.status.success()
            && line.contains("dialed=https://ops.example:4433")
            && line.contains("identity-not-after=2021-01-01T00:00:00Z identity-expired=true")
            && line.contains("(daemon offline)"),
        "the text form carries the same fields: {line}; {}",
        log.context()
    );

    // An automatic row is not removed by `ah logout --enrollment`: signing out
    // is what removes it.
    let registry_path = state.join("enrollments.toml");
    let body = std::fs::read_to_string(&registry_path)?;
    std::fs::write(
        &registry_path,
        format!(
            "{body}\n[[enrollment]]\nname = \"fleet\"\nremote-server = \"https://fleet.example\"\n\
             source = \"auto\"\n"
        ),
    )?;
    let output = run(&["logout", "--enrollment", "fleet"], &mut log)?;
    ensure!(
        !output.status.success()
            && String::from_utf8_lossy(&output.stderr).contains("ah logout --server"),
        "ah logout --enrollment refuses an automatic enrollment and names the sign-out; {}",
        log.context()
    );
    let output = run(&["logout", "--enrollment", "valid"], &mut log)?;
    ensure!(
        output.status.success(),
        "ah logout --enrollment valid; {}",
        log.context()
    );
    let registry = EnrollmentRegistry::load_or_default(&registry_path)?;
    ensure!(
        registry.get("valid").is_none() && registry.get("fleet").is_some(),
        "only the named operator row is removed: {:?}; {}",
        registry.enrollments,
        log.context()
    );
    Ok(())
}

// =============================================================================
// test_login_m6_ah_enroll_is_unknown
// =============================================================================

/// Phase B: `ah enroll` is gone. Every form of it — the bare command, the
/// unattended `install` a declarative deployment ran, and a management verb —
/// fails as an unknown command and writes nothing, and `ah --help` sends the
/// reader to `ah login` for enrollment instead.
#[test]
fn test_login_m6_ah_enroll_is_unknown() -> Result<()> {
    let mut log =
        fleet_connect_harness::TestLog::create(SUITE, "test_login_m6_ah_enroll_is_unknown")?;
    let tmp = tempfile::tempdir().context("tempdir")?;
    let home = tmp.path().join("home");
    let state = tmp.path().join("enrollment-daemon");
    std::fs::create_dir_all(&home)?;
    let token_file = tmp.path().join("token");
    write_secret(&token_file, "not-a-real-token")?;
    let run = |args: &[&str], log: &mut fleet_connect_harness::TestLog| -> Result<Output> {
        let output = Command::new(fleet_connect_harness::ah_bin())
            .args(args)
            .env("HOME", &home)
            .env("AH_HOME", &home)
            .env("XDG_STATE_HOME", tmp.path().join("xdg-state"))
            .env("XDG_RUNTIME_DIR", tmp.path().join("xdg-runtime"))
            .env("AH_DAEMON_PID_FILE", tmp.path().join("no-daemon.pid"))
            .env_remove("AH_EXECUTOR_BOOTSTRAP_TOKEN")
            .stdin(Stdio::null())
            .reliable_output()
            .context("run ah")?;
        log.record(format!(
            "$ ah {}\nstatus={:?}\nstdout={}\nstderr={}",
            args.join(" "),
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
        Ok(output)
    };

    let token = token_file.to_string_lossy().into_owned();
    let state_dir = state.to_string_lossy().into_owned();
    let retired: [&[&str]; 4] = [
        &["enroll"],
        &[
            "enroll",
            "--state-dir",
            &state_dir,
            "install",
            "--remote-server",
            "https://hub.example",
            "--name",
            "hub",
            "--bootstrap-token-file",
            &token,
            "--unless-enrolled",
        ],
        &["enroll", "list"],
        &["enroll", "daemon", "status"],
    ];
    for args in retired {
        let output = run(args, &mut log)?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        ensure!(
            output.status.code() == Some(2),
            "`ah {}` must fail as a usage error (exit 2); {}",
            args.join(" "),
            log.context()
        );
        ensure!(
            stderr.contains("unrecognized subcommand 'enroll'"),
            "`ah {}` must be refused as an unknown command, not parsed further; {}",
            args.join(" "),
            log.context()
        );
    }
    ensure!(
        !state.exists() && find_files(tmp.path(), "enrollments.toml").is_empty(),
        "a refused `ah enroll install` must write no enrollment; {}",
        log.context()
    );

    // `ah --help` lists no `enroll` command, and its `login` entry names
    // enrollment.
    let output = run(&["--help"], &mut log)?;
    ensure!(output.status.success(), "ah --help; {}", log.context());
    let help = String::from_utf8_lossy(&output.stdout).to_string();
    let command_names: Vec<&str> = help
        .lines()
        .filter_map(|line| line.strip_prefix("  "))
        .filter(|line| !line.starts_with(' ') && !line.starts_with('-'))
        .filter_map(|line| line.split_whitespace().next())
        .collect();
    ensure!(
        command_names.contains(&"login") && !command_names.contains(&"enroll"),
        "`ah --help` must list `login` and no `enroll` command: {command_names:?}; {}",
        log.context()
    );
    let login_entry = help
        .lines()
        .skip_while(|line| line.split_whitespace().next() != Some("login"))
        .take_while(|line| {
            line.split_whitespace().next() == Some("login") || line.starts_with("     ")
        })
        .flat_map(str::split_whitespace)
        .collect::<Vec<_>>()
        .join(" ");
    ensure!(
        login_entry.contains("enroll this host")
            && login_entry.contains("ah login --bootstrap-token-file"),
        "`ah --help` must name `ah login` for enrollment; its login entry is {login_entry:?}; {}",
        log.context()
    );
    Ok(())
}
