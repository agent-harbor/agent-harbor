// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(unix)]

//! Fleet Connect M1's higher-layer verification entry,
//! `e2e_self_enroll_token_redeems_over_real_quic`.
//!
//! Per `Fleet-Connect.milestones.org §Testing posture`, only the LLM may be
//! mocked. Nothing in this test is faked:
//!
//! * The server is a real `ah server start` **process**, hosting the real REST
//!   listener and the real fleet QUIC service over one shared in-process SVID
//!   CA (the SC2/SC3 wiring).
//! * The capability is minted by the real
//!   `POST /api/v1/executors/self-enroll` route over real HTTP.
//! * The enrollment daemon is a real `ah server enrollment-agent` **process**,
//!   driving the production `EnrollmentPool` connector: it redeems the token at
//!   the real `POST /api/v1/executors/enroll`, writes the returned SVID to
//!   disk, and dials the real fleet QUIC endpoint with it.
//! * The connection is real QUIC with real mTLS: the server verifies the
//!   client certificate chain and reads the executor identity out of the
//!   **verified peer certificate**, not out of the cleartext `Hello`.
//!
//! The assertions are made against the **server's own database**, from outside
//! both processes, so nothing the test itself constructs can satisfy them:
//!
//! 1. `issued_svids` gains a row for the derived `executor_id`, carrying the
//!    owner binding the mint put on the token — the token was redeemed against
//!    the real server.
//! 2. `executor_gateways` gains a row whose `svid_serial` equals that row's
//!    serial. That column is written by `claim_authorized` from the serial the
//!    QUIC layer read off the **verified peer certificate**, so the row cannot
//!    exist unless a real mTLS QUIC handshake completed with the SVID the
//!    self-enroll token bought.
//! 3. The gateway lease deadline advances while the test watches. The renewal
//!    loop only ticks inside the live connection's service loop and closes the
//!    connection fail-closed if a renewal fails, so an advancing deadline is
//!    durable evidence that the connection is still up and being serviced —
//!    i.e. that the executor is heartbeating rather than having handshaked once
//!    and died.

use std::net::UdpSocket;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ah_cli::daemon::DaemonPidFile;
use anyhow::{Context, Result, bail};

/// Generous readiness budget: the server's first start opens SQLite, runs the
/// full migration set and binds three sockets. Matches the budget
/// `server_start_hosts_rest_and_fleet.rs` uses for the same work.
const READY_TIMEOUT: Duration = Duration::from_secs(180);

/// How long to wait for the daemon to redeem its token and complete the QUIC
/// handshake. Redemption is one HTTP round trip plus a handshake, but the pool
/// backs off between attempts.
const ENROLL_TIMEOUT: Duration = Duration::from_secs(120);

/// A well-formed §2.4.3 device id (32 lowercase hex characters).
const DEVICE_ID: &str = "3f5e7a9c1b2d4e6f8a0c2e4a6c8e0a2c";

fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

/// Reserve an ephemeral UDP port and release it.
///
/// The fleet gateway URL has to be known *before* the server starts (it is what
/// the mint hands the daemon), so the port cannot be `0`. There is a benign
/// race between the release and the server's bind; on loopback with an
/// ephemeral port the kernel will not hand the same port out again in that
/// window under any realistic test load.
fn reserve_udp_port() -> Result<u16> {
    let socket = UdpSocket::bind("127.0.0.1:0").context("reserve an ephemeral UDP port")?;
    let port = socket.local_addr().context("read reserved port")?.port();
    drop(socket);
    Ok(port)
}

struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn create(test_name: &str) -> Result<Self> {
        let dir = PathBuf::from("target")
            .join("test-logs")
            .join("ah-cli")
            .join("self-enroll-quic-e2e");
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

    /// The one-line pointer a failing assertion prints, per the project's
    /// test-writing guidelines: path plus size, never the log body.
    fn context(&self) -> String {
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        format!("log={} ({size} bytes)", self.path.display())
    }

    fn stdio(&self) -> Result<Stdio> {
        Ok(Stdio::from(
            self.file.try_clone().context("clone test log")?,
        ))
    }
}

/// Kill-on-drop guard so a panicking assertion never leaves a server or daemon
/// running against the test's temp directories.
struct ChildGuard(Option<std::process::Child>);

impl ChildGuard {
    fn take(&mut self) -> Option<std::process::Child> {
        self.0.take()
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

async fn wait_for_pid_file(path: &Path, timeout: Duration) -> Option<DaemonPidFile> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(raw) = std::fs::read_to_string(path) {
            if let Ok(parsed) = serde_json::from_str::<DaemonPidFile>(&raw) {
                if parsed.rest.is_some() && parsed.fleet.is_some() {
                    return Some(parsed);
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    None
}

async fn wait_for_health(base_url: &str, timeout: Duration) -> Result<()> {
    let url = format!("{base_url}/api/v1/healthz");
    let deadline = Instant::now() + timeout;
    let mut last = String::new();
    while Instant::now() < deadline {
        match reqwest::get(&url).await {
            Ok(response) if response.status().is_success() => return Ok(()),
            Ok(response) => last = format!("status {}", response.status()),
            Err(error) => last = error.to_string(),
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    bail!("REST health never succeeded at {url}: {last}")
}

/// The `executor_gateways` columns this test reads.
///
/// Named rather than a tuple because `owner_node` / `svid_serial` /
/// `lease_deadline` are all `Option<String>`, and a positional decode would let
/// a future column reordering silently swap the serial the assertions compare
/// against for the node name — which would turn the load-bearing mTLS-identity
/// check into one that always passes.
#[derive(Debug, sqlx::FromRow)]
struct GatewayRow {
    owner_node: Option<String>,
    svid_serial: Option<String>,
    lease_deadline: Option<String>,
    epoch: i64,
}

/// Open the **server's** SQLite database read-only and run one query.
///
/// The assertions deliberately read the server's durable state rather than
/// anything the test or the daemon reports about itself.
async fn server_db(db_path: &Path) -> Result<sqlx::AnyPool> {
    sqlx::any::install_default_drivers();
    sqlx::any::AnyPoolOptions::new()
        .max_connections(1)
        .connect(&format!("sqlite:{}?mode=ro", db_path.display()))
        .await
        .with_context(|| format!("open server database {}", db_path.display()))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn e2e_self_enroll_token_redeems_over_real_quic() -> Result<()> {
    let mut log = TestLog::create("e2e_self_enroll_token_redeems_over_real_quic")?;

    let tmp = tempfile::tempdir().context("create tempdir")?;
    let ah_home = tmp.path().join("ah-home");
    let enroll_state = tmp.path().join("enrollment-daemon");
    let socket_dir = ah_home.join("sockets");
    let server_pid_file = ah_home.join("daemon.pid");
    let server_control_sock = ah_home.join("daemon.sock");
    let server_db_path = ah_home.join("daemon.sqlite");
    let acp_uds = ah_home.join("acp.sock");
    let enroll_control_sock = tmp.path().join("enroll.sock");
    let enroll_pid_file = tmp.path().join("enroll.pid");
    std::fs::create_dir_all(&socket_dir).context("create socket dir")?;
    std::fs::create_dir_all(&enroll_state).context("create enrollment state dir")?;

    // ---------------------------------------------------------------------
    // (1) A real `ah server start`: real REST + real fleet QUIC, one shared CA.
    // ---------------------------------------------------------------------
    let fleet_port = reserve_udp_port()?;
    let fleet_url = format!("https://127.0.0.1:{fleet_port}");
    log.record(format!("fleet_url={fleet_url}"));

    let mut server_cmd = Command::new(ah_bin());
    server_cmd
        .arg("server")
        .arg("start")
        .arg("--rest-port")
        .arg("0")
        .arg("--fleet-listen")
        .arg(format!("127.0.0.1:{fleet_port}"))
        // The fleet QUIC service only gets a database when one is named on the
        // command line (`AccessPointArgs::open_fleet_database`); the REST side
        // reads `AH_DAEMON_DB_PATH` instead. Pointing both at the SAME file is
        // what makes `executor_gateways` and `issued_svids` two tables of one
        // database — and it is load-bearing for this test, because without it
        // `claim_authorized` is never called and assertion (4b) could not pass
        // however real the handshake was.
        .arg("--db-path")
        .arg(&server_db_path)
        .arg("--acp-standard-agents=false")
        .arg("--acp-agent-cmd")
        .arg("/bin/echo")
        .arg("--acp-uds")
        .arg(&acp_uds)
        .env("AH_HOME", &ah_home)
        .env("AH_DAEMON_PID_FILE", &server_pid_file)
        .env("AH_DAEMON_CONTROL_SOCK", &server_control_sock)
        .env("AH_DAEMON_DB_PATH", &server_db_path)
        .env("AH_SOCKET_DIR", &socket_dir)
        // Executor enrollment is opt-in; the self-enroll route is 503 without it.
        .env("AH_BYO_EXECUTOR_ENABLED", "1")
        .env("AH_EXECUTOR_GATEWAY_URL", &fleet_url)
        .env("AH_PREWARM_ENABLED", "false")
        .env_remove("AH_PLATFORM_BOT_TOKEN")
        .env_remove("AH_PLATFORM_BOT_TOKEN_FILE")
        .stdin(Stdio::null())
        .stdout(log.stdio()?)
        .stderr(log.stdio()?);
    let mut server =
        ChildGuard(Some(server_cmd.spawn().with_context(|| {
            format!("spawn ah server start; {}", log.context())
        })?));

    let pid = wait_for_pid_file(&server_pid_file, READY_TIMEOUT).await.with_context(|| {
        format!(
            "ah server start must publish REST + fleet endpoints; {}",
            log.context()
        )
    })?;
    let rest = pid.rest.clone().context("PID file carries a REST endpoint")?;
    let fleet = pid.fleet.clone().context("PID file carries a fleet endpoint")?;
    assert_eq!(
        fleet.port,
        fleet_port,
        "the fleet listener must be on the port the gateway URL advertises; {}",
        log.context()
    );
    let rest_base = format!("http://{}:{}", rest.host, rest.port);
    log.record(format!(
        "rest_base={rest_base} fleet={}:{}",
        fleet.host, fleet.port
    ));
    wait_for_health(&rest_base, Duration::from_secs(60))
        .await
        .with_context(|| format!("REST must be healthy; {}", log.context()))?;

    // ---------------------------------------------------------------------
    // (2) Mint through the REAL self-enroll route.
    // ---------------------------------------------------------------------
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .context("build HTTP client")?;
    let mint = http
        .post(format!("{rest_base}/api/v1/executors/self-enroll"))
        .json(&serde_json::json!({
            "device_id": DEVICE_ID,
            "device_name": "e2e-self-enroll-host",
            "platform": { "os": std::env::consts::OS, "arch": std::env::consts::ARCH },
        }))
        .send()
        .await
        .with_context(|| format!("POST /api/v1/executors/self-enroll; {}", log.context()))?;
    let mint_status = mint.status();
    let mint_body: serde_json::Value = mint
        .json()
        .await
        .with_context(|| format!("decode self-enroll response; {}", log.context()))?;
    log.record(format!("mint_status={mint_status} body_keys={:?}", {
        let mut keys: Vec<&String> =
            mint_body.as_object().map(|m| m.keys().collect()).unwrap_or_default();
        keys.sort();
        keys
    }));
    assert_eq!(
        mint_status.as_u16(),
        200,
        "the self-enroll mint must succeed; body={mint_body}; {}",
        log.context()
    );
    let executor_id = mint_body["executor_id"]
        .as_str()
        .with_context(|| format!("response carries executor_id; {}", log.context()))?
        .to_string();
    let bootstrap_token = mint_body["bootstrap_token"]
        .as_str()
        .with_context(|| format!("response carries bootstrap_token; {}", log.context()))?
        .to_string();
    let expires_at = mint_body["expires_at_unix"]
        .as_i64()
        .with_context(|| format!("response carries expires_at_unix; {}", log.context()))?;
    assert_eq!(
        mint_body["fleet_url"].as_str(),
        Some(fleet_url.as_str()),
        "the mint must hand back the configured fleet QUIC URL; {}",
        log.context()
    );
    let ttl = expires_at - chrono::Utc::now().timestamp();
    assert!(
        (0..=900).contains(&ttl),
        "the capability must be within the 15-minute budget, got {ttl}s; {}",
        log.context()
    );
    log.record(format!("executor_id={executor_id} ttl={ttl}s"));

    // The derived id is a pure function of (tenant, device_id): asking again
    // for the same device resolves to the same row rather than a second one.
    let second_mint = http
        .post(format!("{rest_base}/api/v1/executors/self-enroll"))
        .json(&serde_json::json!({ "device_id": DEVICE_ID }))
        .send()
        .await
        .context("second self-enroll mint")?;
    let second_body: serde_json::Value = second_mint.json().await.context("decode second mint")?;
    assert_eq!(
        second_body["executor_id"].as_str(),
        Some(executor_id.as_str()),
        "a repeat mint for the same device must resolve to the same executor id; {}",
        log.context()
    );

    // ---------------------------------------------------------------------
    // (3) Install the enrollment row with the real CLI, then start the real
    //     enrollment daemon. Nothing here fabricates identity material: the
    //     daemon redeems the token itself.
    // ---------------------------------------------------------------------
    let install = Command::new(ah_bin())
        .arg("login")
        .arg("--state-dir")
        .arg(&enroll_state)
        .arg("--control-socket")
        .arg(&enroll_control_sock)
        .arg("--server")
        .arg(&rest_base)
        .arg("--fleet-url")
        .arg(&fleet_url)
        .arg("--enrollment")
        .arg("selfenroll")
        .arg("--identity-provider")
        .arg("spiffe")
        .arg("--bootstrap-token")
        .arg(&bootstrap_token)
        .arg("--default")
        .env("AH_HOME", &ah_home)
        .stdin(Stdio::null())
        .stdout(log.stdio()?)
        .stderr(log.stdio()?)
        .status()
        .with_context(|| format!("run ah login --bootstrap-token-file; {}", log.context()))?;
    assert!(
        install.success(),
        "ah login --bootstrap-token-file must succeed; {}",
        log.context()
    );

    let mut daemon_cmd = Command::new(ah_bin());
    daemon_cmd
        .arg("server")
        .arg("enrollment-agent")
        .arg("--state-dir")
        .arg(&enroll_state)
        .arg("--control-socket")
        .arg(&enroll_control_sock)
        .arg("--dev-mode-allow-missing-groups")
        .arg("--pid-file")
        .arg(&enroll_pid_file)
        .arg("--idle-shutdown")
        .arg("never")
        .env("AH_HOME", &ah_home)
        // The server's fleet cert is minted by its own in-process CA, and the
        // daemon pins the CA bundle it received at redemption — but the
        // redemption itself is plain HTTP to loopback in this harness.
        .env("AH_INSECURE_TLS", "1")
        .stdin(Stdio::null())
        .stdout(log.stdio()?)
        .stderr(log.stdio()?);
    let mut daemon =
        ChildGuard(Some(daemon_cmd.spawn().with_context(|| {
            format!("spawn ah server enrollment-agent; {}", log.context())
        })?));

    // ---------------------------------------------------------------------
    // (4) Assert against the SERVER's durable state.
    // ---------------------------------------------------------------------
    let pool = server_db(&server_db_path).await?;

    // (4a) The token was redeemed at the real server: an SVID row exists for
    //      the derived executor id, and it carries the owner binding the mint
    //      put on the token rather than anything the daemon chose.
    let deadline = Instant::now() + ENROLL_TIMEOUT;
    let mut svid: Option<(String, Option<String>, String)> = None;
    while Instant::now() < deadline {
        let row: Option<(String, Option<String>, String)> = sqlx::query_as(
            "SELECT serial_hex, owner_user_id, tenant FROM issued_svids
             WHERE vm_id = ? AND revoked_at IS NULL ORDER BY issued_at DESC LIMIT 1",
        )
        .bind(&executor_id)
        .fetch_optional(&pool)
        .await
        .context("query issued_svids")?;
        if row.is_some() {
            svid = row;
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let (serial_hex, owner_user_id, tenant) = svid.with_context(|| {
        format!(
            "the enrollment daemon must redeem the self-enroll token against the real server; {}",
            log.context()
        )
    })?;
    log.record(format!(
        "issued_svid serial={serial_hex} owner={owner_user_id:?} tenant={tenant}"
    ));
    assert!(
        owner_user_id.is_some(),
        "a self-enrolled executor must be owner-scoped; {}",
        log.context()
    );

    // (4b) A real mTLS QUIC connection was accepted. `executor_gateways.svid_serial`
    //      is written from the serial the QUIC layer read off the VERIFIED PEER
    //      CERTIFICATE, so this row cannot exist unless the handshake completed
    //      with exactly the SVID the self-enroll token bought.
    let deadline = Instant::now() + ENROLL_TIMEOUT;
    let mut gateway: Option<GatewayRow> = None;
    while Instant::now() < deadline {
        let row: Option<GatewayRow> = sqlx::query_as(
            "SELECT owner_node, svid_serial, lease_deadline, epoch
               FROM executor_gateways WHERE executor_id = ?",
        )
        .bind(&executor_id)
        .fetch_optional(&pool)
        .await
        .context("query executor_gateways")?;
        // An unclaimed row can exist before the claim lands, so wait for the
        // two columns the claim writes rather than for the row itself.
        if row
            .as_ref()
            .is_some_and(|row| row.owner_node.is_some() && row.svid_serial.is_some())
        {
            gateway = row;
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let gateway = gateway.with_context(|| {
        format!(
            "the real fleet QUIC listener must accept the daemon's mTLS connection; {}",
            log.context()
        )
    })?;
    log.record(format!(
        "gateway owner={:?} serial={:?} epoch={} deadline={:?}",
        gateway.owner_node, gateway.svid_serial, gateway.epoch, gateway.lease_deadline
    ));
    assert_eq!(
        gateway.svid_serial.as_deref(),
        Some(serial_hex.as_str()),
        "the QUIC peer certificate must be the SVID the self-enroll token bought; {}",
        log.context()
    );
    let first_deadline = gateway.lease_deadline.with_context(|| {
        format!(
            "a claimed gateway carries a lease deadline; {}",
            log.context()
        )
    })?;

    // (4c) The connection is sustained, not a one-shot handshake. The gateway
    //      renewal loop runs only inside the live connection's service loop and
    //      closes the connection fail-closed when a renewal fails, so an
    //      advancing deadline is durable evidence of an executor that is still
    //      connected and heartbeating.
    let deadline = Instant::now() + Duration::from_secs(45);
    let mut advanced = None;
    while Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let current: Option<String> = sqlx::query_scalar(
            "SELECT lease_deadline FROM executor_gateways WHERE executor_id = ?",
        )
        .bind(&executor_id)
        .fetch_optional(&pool)
        .await
        .context("poll lease deadline")?
        .flatten();
        if let Some(current) = current {
            if current > first_deadline {
                advanced = Some(current);
                break;
            }
        }
    }
    let advanced = advanced.with_context(|| {
        format!(
            "the executor's QUIC connection must stay up and keep its gateway lease renewed \
             (first_deadline={first_deadline}); {}",
            log.context()
        )
    })?;
    log.record(format!("lease advanced {first_deadline} -> {advanced}"));

    // The daemon is still running: the connection was not traded for a crash.
    assert!(
        daemon.0.as_mut().and_then(|child| child.try_wait().ok()).flatten().is_none(),
        "the enrollment daemon must still be running; {}",
        log.context()
    );

    // Tear down explicitly so the temp dir can be removed cleanly.
    if let Some(mut child) = daemon.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    if let Some(mut child) = server.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    Ok(())
}
