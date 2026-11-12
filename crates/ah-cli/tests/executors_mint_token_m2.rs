// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(unix)]

//! Self-Hosted-Fleet M2 operator-enrollment ergonomics:
//! `test_executors_mint_token_then_enroll_install`.
//!
//! Nothing in this test is faked except the LLM (which never runs here at all):
//!
//! * The server is a real `ah server start` **process**, hosting the real REST
//!   listener and the real fleet QUIC service over one shared in-process SVID
//!   CA, and it is configured with an API key (`AH_API_KEY`) so the operator
//!   mint endpoint is actually authenticated.
//! * The capability is minted by the real `ah executors mint-token` **CLI**,
//!   which resolves a `[servers.<name>]` catalog entry (URL + ApiKey auth) and
//!   calls the real `POST /api/v1/executors/bootstrap-token`.
//! * The enrollment daemon is a real `ah server enrollment-agent` **process**,
//!   fed the minted token through the real `ah login --bootstrap-token
//!   --fleet-url`, redeeming it at the real `POST /api/v1/executors/enroll` and
//!   dialing the real fleet QUIC endpoint with the returned SVID.
//!
//! The assertions read the **server's own database**, from outside every
//! process, so nothing the test constructs can satisfy them: an `issued_svids`
//! row proves the minted token redeemed against the real server, and an
//! `executor_gateways` row whose `svid_serial` equals that row's serial proves a
//! real mTLS QUIC handshake completed — i.e. the executor connected.

use ah_process_output::ReliableOutput;
use std::net::UdpSocket;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ah_cli::daemon::DaemonPidFile;
use anyhow::{Context, Result, bail};

/// Generous readiness budget (matches the self-enroll e2e): first start opens
/// SQLite, runs the full migration set and binds three sockets.
const READY_TIMEOUT: Duration = Duration::from_secs(180);

/// How long to wait for the daemon to redeem its token and complete the QUIC
/// handshake.
const ENROLL_TIMEOUT: Duration = Duration::from_secs(120);

/// The API key the server requires and the catalog entry presents.
const API_KEY: &str = "sk-fleet-m2-operator-7c94f08cb49c4c5bb07974bf9179366a";

/// Operator-chosen executor id. The server namespaces it per tenant; the
/// response carries the namespaced id this test asserts against.
const EXECUTOR_DISPLAY_ID: &str = "op-fleet-m2";

fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

/// Reserve an ephemeral UDP port and release it (the fleet URL must be known
/// before the server binds it; see the self-enroll e2e for the benign race).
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
            .join("executors-mint-token-m2");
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

    fn stdio(&self) -> Result<Stdio> {
        Ok(Stdio::from(
            self.file.try_clone().context("clone test log")?,
        ))
    }
}

/// Kill-on-drop guard for the server + daemon processes.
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

/// The `executor_gateways` columns this test reads (named to defend against a
/// positional decode silently swapping the serial for the node name).
#[derive(Debug, sqlx::FromRow)]
struct GatewayRow {
    owner_node: Option<String>,
    svid_serial: Option<String>,
    lease_deadline: Option<String>,
    epoch: i64,
}

/// Open the server's SQLite database read-only.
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
async fn test_executors_mint_token_then_enroll_install() -> Result<()> {
    let mut log = TestLog::create("test_executors_mint_token_then_enroll_install")?;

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
    std::fs::create_dir_all(&ah_home).context("create ah home")?;
    std::fs::create_dir_all(&socket_dir).context("create socket dir")?;
    std::fs::create_dir_all(&enroll_state).context("create enrollment state dir")?;

    // ---------------------------------------------------------------------
    // (1) A real `ah server start`: real REST (api-key-authenticated) + real
    //     fleet QUIC, one shared CA.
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
        // Require REST authentication so the operator mint path is actually
        // exercised against an authenticated server (the enroll redemption route
        // is tenant-exempt and authenticates with the bootstrap token itself).
        .env("AH_API_KEY", API_KEY)
        // Executor enrollment is opt-in; the mint route is 503 without it.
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
    // (2) A `[servers.hub]` catalog entry the mint CLI resolves: URL + the
    //     matching API key. Written under the CLI's AH_HOME-resolved config.
    // ---------------------------------------------------------------------
    let config_toml = ah_home.join("config.toml");
    std::fs::write(
        &config_toml,
        format!(
            "[servers.hub]\nurl = \"{rest_base}\"\nauth_mode = \"api_key\"\napi_key = \"{API_KEY}\"\nenabled = true\n"
        ),
    )
    .context("write servers catalog entry")?;

    // ---------------------------------------------------------------------
    // (3) Mint through the real `ah executors mint-token` CLI.
    // ---------------------------------------------------------------------
    let mint_out = Command::new(ah_bin())
        .arg("--json")
        .arg("executors")
        .arg("mint-token")
        .arg("--server")
        .arg("hub")
        .arg("--executor-id")
        .arg(EXECUTOR_DISPLAY_ID)
        .arg("--ttl")
        .arg("15m")
        .env("AH_HOME", &ah_home)
        // Must not leak an ambient server key into the CLI's auth resolver; the
        // key must come from the catalog entry.
        .env_remove("AH_API_KEY")
        .stdin(Stdio::null())
        .reliable_output()
        .with_context(|| format!("run ah executors mint-token; {}", log.context()))?;
    log.record(format!(
        "mint-token status={} stdout={} stderr={}",
        mint_out.status,
        String::from_utf8_lossy(&mint_out.stdout),
        String::from_utf8_lossy(&mint_out.stderr),
    ));
    assert!(
        mint_out.status.success(),
        "ah executors mint-token must succeed; stderr={}; {}",
        String::from_utf8_lossy(&mint_out.stderr),
        log.context()
    );
    let mint: serde_json::Value = serde_json::from_slice(&mint_out.stdout)
        .with_context(|| format!("decode mint-token JSON; {}", log.context()))?;
    let executor_id = mint["executor_id"]
        .as_str()
        .with_context(|| format!("mint output carries executor_id; {}", log.context()))?
        .to_string();
    let bootstrap_token = mint["bootstrap_token"]
        .as_str()
        .with_context(|| format!("mint output carries bootstrap_token; {}", log.context()))?
        .to_string();
    assert_eq!(
        mint["fleet_url"].as_str(),
        Some(fleet_url.as_str()),
        "the mint must hand back the configured fleet QUIC URL; {}",
        log.context()
    );
    let expires_at = mint["expires_at_unix"]
        .as_i64()
        .with_context(|| format!("mint output carries expires_at_unix; {}", log.context()))?;
    let ttl = expires_at - chrono::Utc::now().timestamp();
    assert!(
        (0..=900).contains(&ttl),
        "the capability must be within the 15-minute budget, got {ttl}s; {}",
        log.context()
    );
    assert!(
        executor_id.ends_with(EXECUTOR_DISPLAY_ID),
        "the namespaced executor id must carry the operator display id; got {executor_id}; {}",
        log.context()
    );
    log.record(format!("executor_id={executor_id} ttl={ttl}s"));

    // ---------------------------------------------------------------------
    // (4) Install the enrollment row with the minted token via the real CLI,
    //     then start the real enrollment daemon. The daemon redeems the token
    //     itself; nothing here fabricates identity material.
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
        .arg("hubop")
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
        // The server's fleet cert is minted by its own in-process CA, which the
        // daemon pins from the redemption; the redemption itself is plain HTTP
        // to loopback in this harness.
        .env("AH_INSECURE_TLS", "1")
        .stdin(Stdio::null())
        .stdout(log.stdio()?)
        .stderr(log.stdio()?);
    let mut daemon =
        ChildGuard(Some(daemon_cmd.spawn().with_context(|| {
            format!("spawn ah server enrollment-agent; {}", log.context())
        })?));

    // ---------------------------------------------------------------------
    // (5) Assert against the SERVER's durable state.
    // ---------------------------------------------------------------------
    let pool = server_db(&server_db_path).await?;

    // (5a) The minted token was redeemed at the real server: an SVID row exists
    //      for the namespaced executor id.
    let deadline = Instant::now() + ENROLL_TIMEOUT;
    let mut svid: Option<(String, String)> = None;
    while Instant::now() < deadline {
        let row: Option<(String, String)> = sqlx::query_as(
            "SELECT serial_hex, tenant FROM issued_svids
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
    let (serial_hex, tenant) = svid.with_context(|| {
        format!(
            "the enrollment daemon must redeem the minted token against the real server; {}",
            log.context()
        )
    })?;
    log.record(format!("issued_svid serial={serial_hex} tenant={tenant}"));

    // (5b) A real mTLS QUIC connection was accepted: `executor_gateways.svid_serial`
    //      is written from the serial the QUIC layer read off the VERIFIED PEER
    //      CERTIFICATE, so this row cannot exist unless the handshake completed
    //      with exactly the SVID the minted token bought — i.e. the executor
    //      connected.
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
        "the QUIC peer certificate must be the SVID the minted token bought; {}",
        log.context()
    );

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
