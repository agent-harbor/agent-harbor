// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(unix)]

//! Self-Hosted-Fleet M3 durable OSS hub identity:
//! `test_oss_hub_restart_keeps_enrollments`.
//!
//! Nothing is faked: the hub is a real `ah server start` **process** (REST +
//! fleet QUIC over one SVID CA, API-key authenticated, file-backed SQLite), the
//! executor a real `ah server enrollment-agent` **process** enrolled through
//! the real `ah enroll install --bootstrap-token-file`. The hub is stopped and
//! started three times on the same database and identity paths:
//!
//! 1. **Pre-M3 durable configuration** — `--server-identity files` with an
//!    operator-provisioned CA pair (`--server-ca-cert/--server-ca-key`), the
//!    shared `AH_API_KEY`, no token key. An operator mints a token, the
//!    executor redeems it and connects over mTLS.
//! 2. **Upgrade to the M3 configuration** — the pre-M3 hub is stopped the way
//!    systemd stops it (SIGTERM) and restarted in the default identity mode
//!    with the same CA paths plus `--server-token-key` (absent, so generated).
//!    The CA files are reused byte-for-byte, the token key is created `0600`,
//!    and the executor **reconnects with its original SVID**: same certificate
//!    serial, still exactly one `issued_svids` row, its bootstrap token long
//!    spent. The enrollment daemon keeps running: the pre-M3 hub had a
//!    per-process QUIC stateless-reset key, so only the application close the
//!    hub sends every executor on an orderly shutdown tells the executor its
//!    connection is gone (otherwise it would wait out the hours-long QUIC idle
//!    timeout).
//!    Re-running the same declarative install is a no-op. A second token and
//!    an `ah login`-style session are minted.
//! 3. **Crash restart** — the hub is SIGKILLed (no orderly shutdown, so no
//!    application close) and restarted while the daemon keeps running. The
//!    restarted hub's stateless resets carry the same reset key (derived from
//!    the persistent hub key), so the executor learns its connection is gone
//!    and reconnects on its own; the token minted before the restart redeems
//!    after it (persistent token key) and the session stays valid (session
//!    secret derived from that key).
//!
//! "Reconnects" is proven from the server's own database: the
//! `executor_gateways` row's epoch increases past its pre-restart value with
//! `svid_serial` still equal to the one issued in phase 1, and that column is
//! written from the serial on the *verified* QUIC peer certificate.

use std::net::{TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ah_cli::daemon::DaemonPidFile;
use anyhow::{Context, Result, bail, ensure};

/// First start opens SQLite and runs every migration; the host may be loaded.
const READY_TIMEOUT: Duration = Duration::from_secs(240);
/// Redemption + the QUIC handshake, including the daemon's reconnect backoff
/// after a hub restart.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(240);

/// How long an orderly (SIGTERM) hub stop may take, closing the fleet
/// connections included; systemd's default stop timeout is 90 s.
const HUB_STOP_GRACE: Duration = Duration::from_secs(90);

const EXECUTOR_DISPLAY_ID: &str = "hub-m3-executor";
const SECOND_EXECUTOR_DISPLAY_ID: &str = "hub-m3-second";

fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

fn reserve_udp_port() -> Result<u16> {
    let socket = UdpSocket::bind("127.0.0.1:0").context("reserve a UDP port")?;
    Ok(socket.local_addr()?.port())
}

fn reserve_tcp_port() -> Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0").context("reserve a TCP port")?;
    Ok(listener.local_addr()?.port())
}

struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn create(test_name: &str) -> Result<Self> {
        let dir = std::env::current_dir()
            .context("current dir")?
            .join("target")
            .join("test-logs")
            .join("ah-cli")
            .join("oss-hub-durable-identity-m3");
        std::fs::create_dir_all(&dir).context("create test log directory")?;
        let path = dir.join(format!("{test_name}-{}.log", uuid::Uuid::new_v4()));
        let file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .with_context(|| format!("create test log {}", path.display()))?;
        Ok(Self { path, file })
    }

    fn record(&mut self, line: impl AsRef<str>) {
        use std::io::Write as _;
        let _ = writeln!(self.file, "{}", line.as_ref());
    }

    fn context(&self) -> String {
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        format!("log={} ({size} bytes)", self.path.display())
    }

    /// A sibling log file for one process (`AH_LOG_FILE`), recorded in the
    /// test log so a failure points at it.
    fn process_log(&mut self, label: &str) -> PathBuf {
        let stem = self
            .path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let path = self.path.with_file_name(format!("{stem}-{label}.log"));
        self.record(format!("process log {label}: {}", path.display()));
        path
    }

    fn stdio(&self) -> Result<Stdio> {
        Ok(Stdio::from(
            self.file.try_clone().context("clone test log")?,
        ))
    }
}

/// Kill-on-drop guard for the processes this test starts (and only those).
struct ChildGuard(Option<std::process::Child>);

impl ChildGuard {
    fn stop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// Stop the process the way a service manager does: SIGTERM, then wait up
    /// to `grace` for it to exit on its own. Fails (after SIGKILLing it) if it
    /// does not, or if it exits unsuccessfully.
    fn terminate(&mut self, grace: Duration, log: &TestLog) -> Result<()> {
        let Some(child) = self.0.as_mut() else {
            return Ok(());
        };
        let pid = libc::pid_t::try_from(child.id()).context("pid fits pid_t")?;
        // SAFETY: `kill` takes no pointers; `pid` is our own live child.
        ensure!(
            unsafe { libc::kill(pid, libc::SIGTERM) } == 0,
            "SIGTERM failed: {}",
            std::io::Error::last_os_error()
        );
        let deadline = Instant::now() + grace;
        loop {
            if let Some(status) = child.try_wait().context("wait for child")? {
                self.0 = None;
                ensure!(
                    status.success(),
                    "process exited with {status} after SIGTERM; {}",
                    log.context()
                );
                return Ok(());
            }
            if Instant::now() >= deadline {
                self.stop();
                bail!("process ignored SIGTERM for {grace:?}; {}", log.context());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn is_running(&mut self) -> bool {
        self.0.as_mut().is_some_and(|child| child.try_wait().ok().flatten().is_none())
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Everything one hub start needs; identical across restarts except the
/// identity flags.
struct Hub {
    ah_home: PathBuf,
    db_path: PathBuf,
    rest_port: u16,
    fleet_port: u16,
    api_key: String,
}

impl Hub {
    fn rest_base(&self) -> String {
        format!("http://127.0.0.1:{}", self.rest_port)
    }

    fn fleet_url(&self) -> String {
        format!("https://127.0.0.1:{}", self.fleet_port)
    }

    async fn start(
        &self,
        identity_args: &[String],
        log: &mut TestLog,
        phase: &str,
    ) -> Result<ChildGuard> {
        let pid_file = self.ah_home.join("daemon.pid");
        let _ = std::fs::remove_file(&pid_file);
        log.record(format!("=== {phase}: ah server start {identity_args:?}"));
        let mut command = Command::new(ah_bin());
        command
            .env(
                "AH_LOG_FILE",
                log.process_log(&format!(
                    "server-{}",
                    phase.split_whitespace().take(2).collect::<Vec<_>>().join("-")
                )),
            )
            .env("RUST_LOG", "info")
            .args(["server", "start", "--rest-port"])
            .arg(self.rest_port.to_string())
            .arg("--fleet-listen")
            .arg(format!("127.0.0.1:{}", self.fleet_port))
            .arg("--db-path")
            .arg(&self.db_path)
            .args([
                "--acp-standard-agents=false",
                "--acp-agent-cmd",
                "/bin/echo",
                "--acp-uds",
            ])
            .arg(self.ah_home.join("acp.sock"))
            .args(identity_args)
            .env("AH_HOME", &self.ah_home)
            .env("AH_DAEMON_PID_FILE", &pid_file)
            .env("AH_DAEMON_CONTROL_SOCK", self.ah_home.join("daemon.sock"))
            .env("AH_DAEMON_DB_PATH", &self.db_path)
            .env("AH_SOCKET_DIR", self.ah_home.join("sockets"))
            .env("AH_API_KEY", &self.api_key)
            .env("AH_BYO_EXECUTOR_ENABLED", "1")
            .env("AH_EXECUTOR_GATEWAY_URL", self.fleet_url())
            .env("AH_PREWARM_ENABLED", "false")
            .env_remove("AH_JWT_SECRET")
            .env_remove("AH_API_KEY_FILE")
            .env_remove("AH_API_KEYS_DIR")
            .env_remove("AH_PLATFORM_BOT_TOKEN")
            .env_remove("AH_PLATFORM_BOT_TOKEN_FILE")
            .stdin(Stdio::null())
            .stdout(log.stdio()?)
            .stderr(log.stdio()?);
        let mut guard =
            ChildGuard(Some(command.spawn().with_context(|| {
                format!("spawn ah server start; {}", log.context())
            })?));

        let deadline = Instant::now() + READY_TIMEOUT;
        loop {
            ensure!(
                guard.is_running(),
                "{phase}: ah server start exited early; {}",
                log.context()
            );
            let ready = std::fs::read_to_string(&pid_file)
                .ok()
                .and_then(|raw| serde_json::from_str::<DaemonPidFile>(&raw).ok())
                .is_some_and(|pid| pid.rest.is_some() && pid.fleet.is_some());
            if ready
                && reqwest::get(format!("{}/api/v1/healthz", self.rest_base()))
                    .await
                    .is_ok_and(|r| r.status().is_success())
            {
                return Ok(guard);
            }
            ensure!(
                Instant::now() < deadline,
                "{phase}: hub never became ready; {}",
                log.context()
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn mint_token(&self, executor_display_id: &str) -> Result<(String, String)> {
        let response = reqwest::Client::new()
            .post(format!("{}/api/v1/executors/bootstrap-token", self.rest_base()))
            .header(reqwest::header::AUTHORIZATION, format!("ApiKey {}", self.api_key))
            .json(&serde_json::json!({ "executor_id": executor_display_id, "expires_in_seconds": 900 }))
            .send()
            .await
            .context("POST bootstrap-token")?;
        ensure!(
            response.status().is_success(),
            "mint failed: {}",
            response.status()
        );
        let body: serde_json::Value = response.json().await.context("decode mint")?;
        let token = body["bootstrap_token"].as_str().context("bootstrap_token")?.to_string();
        let executor_id = body["executor_id"].as_str().context("executor_id")?.to_string();
        Ok((token, executor_id))
    }
}

async fn server_db(db_path: &Path) -> Result<sqlx::AnyPool> {
    sqlx::any::install_default_drivers();
    sqlx::any::AnyPoolOptions::new()
        .max_connections(1)
        .connect(&format!("sqlite:{}?mode=ro", db_path.display()))
        .await
        .with_context(|| format!("open server database {}", db_path.display()))
}

/// `(serial, count)` of the executor's live issued SVIDs.
async fn issued_svids(db_path: &Path, executor_id: &str) -> Result<(Option<String>, i64)> {
    let pool = server_db(db_path).await?;
    let rows: Vec<(String,)> = sqlx::query_as(
        "SELECT serial_hex FROM issued_svids WHERE vm_id = ? AND revoked_at IS NULL ORDER BY issued_at",
    )
    .bind(executor_id)
    .fetch_all(&pool)
    .await
    .context("query issued_svids")?;
    pool.close().await;
    Ok((rows.first().map(|row| row.0.clone()), rows.len() as i64))
}

/// Wait until the executor holds a gateway lease with `epoch > after_epoch`
/// on the given SVID serial (any serial when `serial` is `None`); returns
/// `(serial, epoch)`.
async fn wait_for_connection(
    db_path: &Path,
    executor_id: &str,
    serial: Option<&str>,
    after_epoch: i64,
    log: &mut TestLog,
) -> Result<(String, i64)> {
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    let mut last = None;
    while Instant::now() < deadline {
        if let Ok(pool) = server_db(db_path).await {
            let row: Option<(Option<String>, Option<String>, i64)> = sqlx::query_as(
                "SELECT owner_node, svid_serial, epoch FROM executor_gateways WHERE executor_id = ?",
            )
            .bind(executor_id)
            .fetch_optional(&pool)
            .await
            .ok()
            .flatten();
            pool.close().await;
            if let Some((Some(_owner), Some(row_serial), epoch)) = &row {
                if *epoch > after_epoch && serial.is_none_or(|expected| expected == row_serial) {
                    log.record(format!("connected: serial={row_serial} epoch={epoch}"));
                    return Ok((row_serial.clone(), *epoch));
                }
            }
            last = row;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    bail!(
        "executor never (re)connected past epoch {after_epoch}; last row {last:?}; {}",
        log.context()
    )
}

/// Write a CA pair the way an operator provisioned one for the pre-M3
/// `--server-identity files` setup (generated here, never printed).
fn provision_operator_ca(cert_path: &Path, key_path: &Path) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut params = rcgen::CertificateParams::new(Vec::<String>::new())?;
    params.distinguished_name = rcgen::DistinguishedName::new();
    params.distinguished_name.push(rcgen::DnType::CommonName, "Operator Fleet CA");
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    params.key_usages = vec![
        rcgen::KeyUsagePurpose::KeyCertSign,
        rcgen::KeyUsagePurpose::CrlSign,
        rcgen::KeyUsagePurpose::DigitalSignature,
    ];
    let key = rcgen::KeyPair::generate()?;
    let cert = params.self_signed(&key)?;
    for (path, contents) in [(key_path, key.serialize_pem()), (cert_path, cert.pem())] {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(contents.as_bytes())?;
    }
    Ok(())
}

fn ca_spki(pem: &str) -> Result<Vec<u8>> {
    let der = rustls_pemfile::certs(&mut pem.as_bytes()).next().context("CA PEM")??;
    let (_, cert) =
        x509_parser::parse_x509_certificate(der.as_ref()).map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(cert.public_key().raw.to_vec())
}

fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path).map(|m| m.permissions().mode() & 0o777).unwrap_or(0)
}

/// Run `ah enroll install` for the executor from a token file.
fn enroll_install(
    enroll_state: &Path,
    control_sock: &Path,
    hub: &Hub,
    token_file: &Path,
    log: &TestLog,
) -> Result<String> {
    let output = Command::new(ah_bin())
        .arg("enroll")
        .arg("--state-dir")
        .arg(enroll_state)
        .arg("--control-socket")
        .arg(control_sock)
        .arg("install")
        .arg("--remote-server")
        .arg(hub.rest_base())
        .arg("--fleet-url")
        .arg(hub.fleet_url())
        .args([
            "--name",
            "hub",
            "--identity-provider",
            "spiffe",
            "--default",
            "--unless-enrolled",
        ])
        .arg("--bootstrap-token-file")
        .arg(token_file)
        .env("AH_HOME", &hub.ah_home)
        .env_remove("AH_EXECUTOR_BOOTSTRAP_TOKEN")
        .stdin(Stdio::null())
        .output()
        .context("run ah enroll install")?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    ensure!(
        output.status.success(),
        "ah enroll install failed: {}; {}",
        String::from_utf8_lossy(&output.stderr),
        log.context()
    );
    Ok(stdout)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_oss_hub_restart_keeps_enrollments() -> Result<()> {
    let mut log = TestLog::create("test_oss_hub_restart_keeps_enrollments")?;
    let tmp = tempfile::tempdir().context("tempdir")?;
    let ah_home = tmp.path().join("hub-home");
    let identity_dir = tmp.path().join("hub-identity");
    let enroll_state = tmp.path().join("enrollment-daemon");
    let enroll_sock = tmp.path().join("enroll.sock");
    for dir in [
        &ah_home,
        &ah_home.join("sockets"),
        &identity_dir,
        &enroll_state,
    ] {
        std::fs::create_dir_all(dir)?;
    }
    let ca_cert = identity_dir.join("executor-ca.crt");
    let ca_key = identity_dir.join("executor-ca.key");
    let token_key = identity_dir.join("token-signing.key");
    let hub = Hub {
        db_path: ah_home.join("daemon.sqlite"),
        ah_home: ah_home.clone(),
        rest_port: reserve_tcp_port()?,
        fleet_port: reserve_udp_port()?,
        api_key: format!("sk-hub-m3-{}", uuid::Uuid::new_v4().simple()),
    };
    log.record(format!(
        "rest={} fleet={}",
        hub.rest_base(),
        hub.fleet_url()
    ));

    // ------------------------------------------------------------------
    // (1) Pre-M3 durable configuration: files mode, operator CA, no token key.
    // ------------------------------------------------------------------
    provision_operator_ca(&ca_cert, &ca_key)?;
    let (ca_cert_bytes, ca_key_bytes) = (std::fs::read(&ca_cert)?, std::fs::read(&ca_key)?);
    let original_spki = ca_spki(&String::from_utf8(ca_cert_bytes.clone())?)?;
    let path = |p: &Path| p.display().to_string();
    let legacy_identity = vec![
        "--server-identity".to_string(),
        "files".to_string(),
        "--server-ca-cert".to_string(),
        path(&ca_cert),
        "--server-ca-key".to_string(),
        path(&ca_key),
    ];
    let mut server = hub.start(&legacy_identity, &mut log, "phase 1 (pre-M3 files mode)").await?;

    let (token, executor_id) = hub.mint_token(EXECUTOR_DISPLAY_ID).await?;
    let token_file = tmp.path().join("bootstrap-token");
    std::fs::write(&token_file, format!("{token}\n"))?;
    enroll_install(&enroll_state, &enroll_sock, &hub, &token_file, &log)?;

    let spawn_daemon = |log: &mut TestLog, label: &str| -> Result<ChildGuard> {
        Ok(ChildGuard(Some(
            Command::new(ah_bin())
                .args(["server", "enrollment-agent", "--state-dir"])
                .arg(&enroll_state)
                .arg("--control-socket")
                .arg(&enroll_sock)
                .args([
                    "--dev-mode-allow-missing-groups",
                    "--idle-shutdown",
                    "never",
                    "--pid-file",
                ])
                .arg(tmp.path().join("enroll.pid"))
                .env("AH_HOME", &ah_home)
                .env("AH_INSECURE_TLS", "1")
                .env("AH_LOG_FILE", log.process_log(label))
                .env("RUST_LOG", "info")
                .stdin(Stdio::null())
                .stdout(log.stdio()?)
                .stderr(log.stdio()?)
                .spawn()
                .context("spawn ah server enrollment-agent")?,
        )))
    };
    let mut daemon = spawn_daemon(&mut log, "enrollment-agent-1")?;

    let (serial, epoch1) =
        wait_for_connection(&hub.db_path, &executor_id, None, 0, &mut log).await?;
    let (first_serial, count) = issued_svids(&hub.db_path, &executor_id).await?;
    assert_eq!(
        first_serial.as_deref(),
        Some(serial.as_str()),
        "the QUIC peer is the issued SVID; {}",
        log.context()
    );
    assert_eq!(count, 1);
    let executor_cert = enroll_state.join("hub").join("hub").join("cert.pem");
    let executor_cert_before = std::fs::read(&executor_cert).with_context(|| {
        format!(
            "the executor stores its SVID at {}; {}",
            executor_cert.display(),
            log.context()
        )
    })?;
    assert!(
        !std::fs::read_to_string(enroll_state.join("hub").join("bootstrap.json"))
            .unwrap_or_default()
            .contains(&token),
        "the redeemed token is scrubbed, so re-enrollment is impossible; {}",
        log.context()
    );

    // ------------------------------------------------------------------
    // (2) Upgrade to the M3 configuration: default mode, same CA paths, a
    //     token key generated on this first start.
    // ------------------------------------------------------------------
    // An orderly stop (what systemd does on upgrade). The pre-M3 hub has a
    // per-process QUIC stateless-reset key, so its successor cannot reset the
    // executor's connection; only the application close this hub sends on
    // shutdown tells the executor (otherwise it waits out the hours-long QUIC
    // idle timeout). The enrollment daemon is NOT restarted: the same process
    // must reconnect with the SVID it already holds — no token, no
    // re-enrollment.
    server.terminate(HUB_STOP_GRACE, &log)?;
    let m3_identity = vec![
        "--server-ca-cert".to_string(),
        path(&ca_cert),
        "--server-ca-key".to_string(),
        path(&ca_key),
        "--server-token-key".to_string(),
        path(&token_key),
    ];
    let mut server = hub
        .start(
            &m3_identity,
            &mut log,
            "phase 2 (upgrade to M3 configuration)",
        )
        .await?;
    assert_eq!(
        std::fs::read(&ca_cert)?,
        ca_cert_bytes,
        "the existing CA certificate is reused unchanged"
    );
    assert_eq!(
        std::fs::read(&ca_key)?,
        ca_key_bytes,
        "the existing CA key is reused unchanged"
    );
    assert_eq!(
        mode(&token_key),
        0o600,
        "the generated token key is private"
    );
    let token_key_bytes = std::fs::read(&token_key)?;

    let (_, epoch2) =
        wait_for_connection(&hub.db_path, &executor_id, Some(&serial), epoch1, &mut log).await?;
    assert_eq!(
        issued_svids(&hub.db_path, &executor_id).await?.1,
        1,
        "no re-enrollment; {}",
        log.context()
    );
    assert_eq!(
        std::fs::read(&executor_cert)?,
        executor_cert_before,
        "the executor kept its SVID"
    );
    assert!(
        daemon.is_running(),
        "the same daemon process reconnected after the orderly hub stop; {}",
        log.context()
    );

    // The declarative install (what the NixOS module runs at every boot) does
    // not touch an enrolled identity, even with a spent token.
    let rerun = enroll_install(&enroll_state, &enroll_sock, &hub, &token_file, &log)?;
    assert!(rerun.contains("left unchanged"), "{rerun}");
    assert_eq!(std::fs::read(&executor_cert)?, executor_cert_before);

    let (second_token, second_executor_id) = hub.mint_token(SECOND_EXECUTOR_DISPLAY_ID).await?;
    let session: serde_json::Value = reqwest::Client::new()
        .post(format!("{}/api/v1/auth/api-key/session", hub.rest_base()))
        .header(
            reqwest::header::AUTHORIZATION,
            format!("ApiKey {}", hub.api_key),
        )
        .json(&serde_json::json!({ "device_name": "m3-test", "scopes": [] }))
        .send()
        .await?
        .error_for_status()
        .context("the API-key exchange works without AH_JWT_SECRET once a token key is configured")?
        .json()
        .await?;
    let access_token = session["access_token"].as_str().context("access_token")?.to_string();

    // ------------------------------------------------------------------
    // (3) Plain restart with the same paths.
    // ------------------------------------------------------------------
    server.stop();
    let mut server = hub.start(&m3_identity, &mut log, "phase 3 (restart)").await?;
    assert_eq!(
        std::fs::read(&token_key)?,
        token_key_bytes,
        "the token key is kept across restarts"
    );
    wait_for_connection(&hub.db_path, &executor_id, Some(&serial), epoch2, &mut log).await?;
    assert!(
        daemon.is_running(),
        "the same daemon process reconnected across the hub restart; {}",
        log.context()
    );
    assert_eq!(
        issued_svids(&hub.db_path, &executor_id).await?.1,
        1,
        "no re-enrollment; {}",
        log.context()
    );

    // A token minted before the restart redeems after it.
    let redeemed = reqwest::Client::new()
        .post(format!("{}/api/v1/executors/enroll", hub.rest_base()))
        .json(&serde_json::json!({
            "method": "jwt_token",
            "proof": { "token": second_token },
            "vm_id": second_executor_id,
        }))
        .send()
        .await?;
    let status = redeemed.status();
    let body: serde_json::Value = redeemed.json().await.unwrap_or_default();
    assert!(
        status.is_success(),
        "pre-restart token must redeem after the restart, got {status}; {}",
        log.context()
    );
    let issued_ca = body["ca_cert_pem"].as_str().context("ca_cert_pem")?;
    assert_eq!(
        ca_spki(issued_ca)?,
        original_spki,
        "new SVIDs still chain to the original CA"
    );

    // A session exchanged before the restart is still accepted.
    let probe = reqwest::Client::new()
        .get(format!("{}/api/v1/executors", hub.rest_base()))
        .bearer_auth(&access_token)
        .send()
        .await?;
    assert!(
        probe.status().is_success(),
        "pre-restart session rejected: {}; {}",
        probe.status(),
        log.context()
    );

    daemon.stop();
    server.stop();
    log.record("passed");
    Ok(())
}
