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
//! Per `Fleet-Connect.milestones.org §Testing posture`, only the LLM may be
//! mocked. Concretely, in this file:
//!
//! * The platform is a real `ah server start` **process**, hosting the real
//!   REST listener and the real fleet QUIC service over one shared in-process
//!   SVID CA, with a real SQLite database the assertions read from outside.
//! * The per-user daemon is a real `ah server start` **process** too — the one
//!   `ah login` spawns through `ensure_daemon_running`, exactly as any `ah`
//!   command would. It runs the production `EnrollmentPool` connector.
//! * The capability is minted by the real
//!   `POST /api/v1/executors/self-enroll` route over real HTTP, redeemed at the
//!   real `POST /api/v1/executors/enroll`, and the resulting SVID is used for a
//!   real mTLS QUIC handshake against the real fleet listener.
//! * `ah login`, `ah logout`, `ah enroll install` and `ah enroll status` are the
//!   real binary.
//!
//! **The one stand-in, stated plainly.** `ah login` speaks the RFC 8628
//! device-authorization grant, and those endpoints
//! (`/api/v1/auth/device/{code,token}`, `/api/v1/auth/refresh`) are implemented
//! in the hosted control plane (`platform/crates/ah-platform-api`), which is a
//! separate Cargo workspace and is not hosted by `ah server start` at all.
//! [`AuthProxy`] therefore answers those three routes itself and **reverse
//! proxies every other request verbatim to the real server** — so the platform
//! session `ah login` writes is a real session whose bearer token the daemon
//! then presents to the real mint, and every fleet-side byte in these tests is
//! real. The same stand-in pattern (and for the same reason) is what M1's
//! `test_enroll_share_widens_owner_scoped_executor_to_team` used for the tenant
//! middleware.

use std::net::{SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use ah_cli::daemon::DaemonPidFile;
use ah_enroll_config::{EnrollmentRegistry, EnrollmentSource};
use anyhow::{Context, Result, bail};
use axum::body::Body;
use axum::extract::{Request, State};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{Value, json};

/// Generous readiness budget: the server's first start opens SQLite, runs the
/// full migration set and binds three sockets. Matches the budget M1's
/// `self_enroll_quic_e2e.rs` uses for the same work.
const READY_TIMEOUT: Duration = Duration::from_secs(240);

/// How long to wait for the daemon's enrollment to become visible server-side:
/// one mint, one redemption, one QUIC handshake, one gateway claim.
const ENROLL_TIMEOUT: Duration = Duration::from_secs(120);

/// The gateway lease TTL the access point renews on
/// (`access_point::GATEWAY_LEASE_TTL_SECS`). A Goodbye-driven release has to
/// land well inside this, because a release that merely waited out the lease
/// would be indistinguishable from the heartbeat timeout the milestone's
/// deliverable exists to avoid.
const GATEWAY_LEASE_TTL_SECS: u64 = 15;

fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

// =============================================================================
// Test log
// =============================================================================

struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn create(test_name: &str) -> Result<Self> {
        let dir = PathBuf::from("target")
            .join("test-logs")
            .join("ah-cli")
            .join("fleet-connect-m2-e2e");
        std::fs::create_dir_all(&dir).context("create test log directory")?;
        let path = dir.join(format!("{test_name}-{}.log", uuid::Uuid::new_v4()));
        let file = std::fs::OpenOptions::new()
            .create_new(true)
            .append(true)
            .open(&path)
            .with_context(|| format!("create test log {}", path.display()))?;
        Ok(Self { path, file })
    }

    fn record(&mut self, line: impl AsRef<str>) {
        use std::io::Write as _;
        let _ = writeln!(self.file, "{}", line.as_ref());
    }

    /// The one-line pointer a failing assertion prints: path plus size, never
    /// the log body.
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

/// Reserve an ephemeral UDP port and release it. The fleet gateway URL has to
/// be known before the server starts (it is what the mint hands the daemon), so
/// the port cannot be `0`.
fn reserve_udp_port() -> Result<u16> {
    let socket = UdpSocket::bind("127.0.0.1:0").context("reserve an ephemeral UDP port")?;
    let port = socket.local_addr().context("read reserved port")?.port();
    drop(socket);
    Ok(port)
}

/// The temp root, with every symlink resolved.
///
/// On macOS the platform temp root reaches the real directory through symlinks
/// (`/var` → `/private/var`), and the logger deliberately opens each component
/// of its directory with `O_NOFOLLOW`. Handing an `ah` child an uncanonicalized
/// `HOME` therefore makes it fail at startup with `Not a directory` — a failure
/// that has nothing to do with what any of these tests are about.
fn canonical_root(tmp: &tempfile::TempDir) -> Result<PathBuf> {
    tmp.path().canonicalize().context("canonicalize the temp root")
}

/// Wait for a daemon PID file that advertises the endpoints the caller needs.
///
/// `require_fleet` separates the two daemons this file runs: the platform must
/// have its QUIC listener bound before a test may assume the executor can dial
/// it, while the per-user daemon is started `--no-access-point-loop` and never
/// publishes one.
async fn wait_for_pid_file(
    path: &Path,
    timeout: Duration,
    require_fleet: bool,
) -> Option<DaemonPidFile> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(raw) = std::fs::read_to_string(path) {
            if let Ok(parsed) = serde_json::from_str::<DaemonPidFile>(&raw) {
                if parsed.rest.is_some() && (!require_fleet || parsed.fleet.is_some()) {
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

/// Open the **server's** SQLite database read-only.
async fn server_db(db_path: &Path) -> Result<sqlx::AnyPool> {
    sqlx::any::install_default_drivers();
    sqlx::any::AnyPoolOptions::new()
        .max_connections(1)
        .connect(&format!("sqlite:{}?mode=ro", db_path.display()))
        .await
        .with_context(|| format!("open server database {}", db_path.display()))
}

// =============================================================================
// The real platform: `ah server start` with REST + fleet QUIC over one database
// =============================================================================

struct Platform {
    rest_base: String,
    fleet_url: String,
    db_path: PathBuf,
    server: ChildGuard,
    /// The server's structured tracing log, so a test can assert on what the
    /// *server* observed (e.g. an executor's Goodbye). Its stdout/stderr carry
    /// only the listener banner; everything else `ah` emits goes through the
    /// file logger.
    server_log: PathBuf,
}

impl Platform {
    fn server_log(&self) -> String {
        std::fs::read_to_string(&self.server_log).unwrap_or_default()
    }
}

async fn start_platform(root: &Path, log: &mut TestLog) -> Result<Platform> {
    let home = root.join("server-home");
    let state = root.join("server-state");
    let socket_dir = home.join("sockets");
    let pid_file = home.join("server.pid");
    let control_sock = root.join("s.sock");
    let acp_sock = root.join("sacp.sock");
    let db_path = home.join("server.sqlite");
    std::fs::create_dir_all(&socket_dir).context("create server socket dir")?;
    std::fs::create_dir_all(&state).context("create server state dir")?;

    let server_log_path = log.path.with_extension("server.log");
    let tracing_log = root.join("server-tracing.log");
    let server_log = std::fs::OpenOptions::new()
        .create_new(true)
        .append(true)
        .open(&server_log_path)
        .context("create server log")?;

    let fleet_port = reserve_udp_port()?;
    let fleet_url = format!("https://127.0.0.1:{fleet_port}");
    log.record(format!("fleet_url={fleet_url}"));

    let mut cmd = Command::new(ah_bin());
    cmd
        // The server's own tracing goes to a file, not to stdout, so the
        // Goodbye-observation assertion needs a file it can read. Pinning the
        // level as well: a default that filtered INFO would make the assertion
        // silently unfalsifiable.
        .arg("--log-file")
        .arg(&tracing_log)
        .arg("--log-level")
        .arg("info")
        .arg("server")
        .arg("start")
        .arg("--rest-port")
        .arg("0")
        .arg("--fleet-listen")
        .arg(format!("127.0.0.1:{fleet_port}"))
        // M1's harness note, still load-bearing: the fleet QUIC service only
        // receives a database when one is named on the command line, while the
        // REST side reads `AH_DAEMON_DB_PATH`. Pointing both at the same file
        // is what makes `executor_gateways` and `issued_svids` two tables of
        // one database — without it `claim_authorized` is never called and
        // every assertion below would pass or fail for the wrong reason.
        .arg("--db-path")
        .arg(&db_path)
        .arg("--acp-standard-agents=false")
        .arg("--acp-agent-cmd")
        .arg("/bin/echo")
        .arg("--acp-uds")
        .arg(&acp_sock)
        // The platform process must not read the developer's own state: it now
        // runs a fleet-reconciliation pass of its own on start, and an
        // unisolated HOME/AH_HOME would hand it the developer's login session.
        .env("HOME", &home)
        .env("AH_HOME", &home)
        .env("XDG_STATE_HOME", &state)
        .env("AH_DAEMON_PID_FILE", &pid_file)
        .env("AH_DAEMON_CONTROL_SOCK", &control_sock)
        .env("AH_DAEMON_DB_PATH", &db_path)
        .env("AH_SOCKET_DIR", &socket_dir)
        // Executor enrollment is opt-in; the self-enroll route is 503 without it.
        .env("AH_BYO_EXECUTOR_ENABLED", "1")
        .env("AH_EXECUTOR_GATEWAY_URL", &fleet_url)
        .env("AH_PREWARM_ENABLED", "false")
        .env_remove("AH_PLATFORM_BOT_TOKEN")
        .env_remove("AH_PLATFORM_BOT_TOKEN_FILE")
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_REST_BASE_URL")
        .stdin(Stdio::null())
        .stdout(Stdio::from(
            server_log.try_clone().context("clone server log")?,
        ))
        .stderr(Stdio::from(server_log));
    let server =
        ChildGuard(Some(cmd.spawn().with_context(|| {
            format!("spawn ah server start; {}", log.context())
        })?));

    let pid = wait_for_pid_file(&pid_file, READY_TIMEOUT, true).await.with_context(|| {
        format!(
            "ah server start must publish its REST and fleet endpoints; {}",
            log.context()
        )
    })?;
    let rest = pid.rest.clone().context("PID file carries a REST endpoint")?;
    let fleet = pid.fleet.clone().context("PID file carries a fleet endpoint")?;
    anyhow::ensure!(
        fleet.port == fleet_port,
        "the fleet listener must be on the port the gateway URL advertises; {}",
        log.context()
    );
    let rest_base = format!("http://{}:{}", rest.host, rest.port);
    log.record(format!("rest_base={rest_base}"));
    wait_for_health(&rest_base, Duration::from_secs(120))
        .await
        .with_context(|| format!("REST must be healthy; {}", log.context()))?;

    Ok(Platform {
        rest_base,
        fleet_url,
        db_path,
        server,
        server_log: tracing_log,
    })
}

// =============================================================================
// The device-grant stand-in + reverse proxy
// =============================================================================

#[derive(Clone)]
struct ProxyState {
    upstream: String,
    client: reqwest::Client,
    /// How many self-enroll mints the daemon has asked for, across the whole
    /// life of the proxy. §2.4.2 step 4 says a mint happens on first enrollment
    /// and after a revocation, "never on every daemon start" — and a counter on
    /// the wire is the only way to hold the daemon to that.
    mints: Arc<AtomicUsize>,
    tokens_issued: Arc<AtomicUsize>,
}

struct AuthProxy {
    base: String,
    mints: Arc<AtomicUsize>,
    handle: tokio::task::JoinHandle<()>,
}

impl AuthProxy {
    fn mints(&self) -> usize {
        self.mints.load(Ordering::SeqCst)
    }

    fn stop(self) {
        self.handle.abort();
    }
}

async fn start_auth_proxy(upstream: &str) -> Result<AuthProxy> {
    let state = ProxyState {
        upstream: upstream.trim_end_matches('/').to_string(),
        client: reqwest::Client::builder()
            .timeout(Duration::from_secs(60))
            .build()
            .context("build proxy HTTP client")?,
        mints: Arc::new(AtomicUsize::new(0)),
        tokens_issued: Arc::new(AtomicUsize::new(0)),
    };
    let app = Router::new()
        .route("/api/v1/auth/device/code", post(device_code))
        .route("/api/v1/auth/device/token", post(device_token))
        .route("/api/v1/auth/refresh", post(refresh))
        .fallback(proxy_to_upstream)
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .context("bind the auth proxy")?;
    let addr: SocketAddr = listener.local_addr().context("auth proxy addr")?;
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok(AuthProxy {
        base: format!("http://{addr}"),
        mints: state.mints,
        handle,
    })
}

async fn device_code() -> Json<Value> {
    Json(json!({
        "device_code": "m2-device-code",
        "user_code": "M2-TEST",
        "verification_uri": "https://example.invalid/device",
        "expires_in": 120,
        // One second: the CLI sleeps `interval` before its first poll.
        "interval": 1,
    }))
}

async fn device_token(State(state): State<ProxyState>) -> Json<Value> {
    let n = state.tokens_issued.fetch_add(1, Ordering::SeqCst);
    Json(json!({
        "access_token": format!("m2-access-{n}"),
        "refresh_token": format!("m2-refresh-{n}"),
        "token_type": "Bearer",
        "expires_in": 3600,
    }))
}

async fn refresh(State(state): State<ProxyState>) -> Json<Value> {
    let n = state.tokens_issued.fetch_add(1, Ordering::SeqCst);
    Json(json!({
        "accessToken": format!("m2-access-{n}"),
        "refreshToken": format!("m2-refresh-{n}"),
    }))
}

/// Forward everything else to the real server, verbatim.
async fn proxy_to_upstream(State(state): State<ProxyState>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let path_and_query =
        parts.uri.path_and_query().map(|pq| pq.as_str()).unwrap_or("/").to_string();
    if parts.uri.path() == "/api/v1/executors/self-enroll" {
        state.mints.fetch_add(1, Ordering::SeqCst);
    }
    let bytes = match axum::body::to_bytes(body, 32 * 1024 * 1024).await {
        Ok(bytes) => bytes,
        Err(err) => {
            return (
                axum::http::StatusCode::BAD_REQUEST,
                format!("proxy could not read the request body: {err}"),
            )
                .into_response();
        }
    };
    let url = format!("{}{path_and_query}", state.upstream);
    let mut request = state.client.request(parts.method.clone(), &url).body(bytes);
    for (name, value) in parts.headers.iter() {
        if name == axum::http::header::HOST {
            continue;
        }
        request = request.header(name, value);
    }
    match request.send().await {
        Ok(response) => {
            let status = response.status();
            let headers = response.headers().clone();
            let body = response.bytes().await.unwrap_or_default();
            let mut out = Response::builder().status(status);
            for (name, value) in headers.iter() {
                if name == reqwest::header::TRANSFER_ENCODING
                    || name == reqwest::header::CONTENT_LENGTH
                {
                    continue;
                }
                out = out.header(name, value);
            }
            out.body(Body::from(body)).unwrap_or_else(|err| {
                (
                    axum::http::StatusCode::BAD_GATEWAY,
                    format!("proxy could not build a response: {err}"),
                )
                    .into_response()
            })
        }
        Err(err) => (
            axum::http::StatusCode::BAD_GATEWAY,
            format!("proxy could not reach the platform: {err}"),
        )
            .into_response(),
    }
}

// =============================================================================
// The user's machine
// =============================================================================

/// Everything the `ah` child processes are allowed to touch, plus an argv
/// recorder.
///
/// The recorder is not incidental: `e2e_login_enrolls_machine_without_ah_enroll`
/// has to assert that **no** `ah enroll` ran, and "the test did not type it" is
/// not that assertion — the daemon, or any child it spawns, could. Every `ah`
/// invocation in these tests goes through [`UserHost::shim`], a tiny script that
/// appends its argv and `exec`s the real binary, and the daemon spawner is
/// pointed at the same shim via `AH_BIN`, so a `ah enroll` from anywhere in the
/// process tree lands in the log.
struct UserHost {
    ah_home: PathBuf,
    home: PathBuf,
    state: PathBuf,
    runtime: PathBuf,
    pid_file: PathBuf,
    control_sock: PathBuf,
    db_path: PathBuf,
    shim: PathBuf,
    invocations: PathBuf,
}

impl UserHost {
    fn new(root: &Path) -> Result<Self> {
        let ah_home = root.join("user-ah-home");
        let home = root.join("user-home");
        let state = root.join("user-state");
        let runtime = root.join("user-run");
        for dir in [&ah_home, &home, &state, &runtime] {
            std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        }
        let shim = root.join("ah-shim");
        let invocations = root.join("ah-invocations.log");
        std::fs::write(
            &shim,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$AH_INVOCATION_LOG\"\nexec \"{}\" \"$@\"\n",
                ah_bin().display()
            ),
        )
        .context("write the ah shim")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755))
                .context("chmod the ah shim")?;
        }
        std::fs::write(&invocations, b"").context("create the invocation log")?;

        Ok(Self {
            ah_home,
            home,
            state,
            runtime,
            pid_file: root.join("client.pid"),
            control_sock: root.join("c.sock"),
            db_path: root.join("client.sqlite"),
            shim,
            invocations,
        })
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(&self.shim);
        cmd.env("HOME", &self.home)
            .env("AH_HOME", &self.ah_home)
            .env("XDG_STATE_HOME", &self.state)
            .env("XDG_RUNTIME_DIR", &self.runtime)
            .env("AH_DAEMON_PID_FILE", &self.pid_file)
            .env("AH_DAEMON_CONTROL_SOCK", &self.control_sock)
            .env("AH_DAEMON_DB_PATH", &self.db_path)
            // Let the daemon's REST listener take an ephemeral port instead of
            // racing the developer's own daemon for 3001.
            .env("AH_REST_PORT", "0")
            .env("AH_PREWARM_ENABLED", "false")
            // The daemon spawner uses AH_BIN when set; pointing it at the shim
            // is what makes the invocation log cover the daemon's own children.
            .env("AH_BIN", &self.shim)
            .env("AH_INVOCATION_LOG", &self.invocations)
            // Redemption is plain HTTP to loopback in this harness; the fleet
            // cert is minted by the server's own in-process CA and the daemon
            // pins the bundle it received at redemption.
            .env("AH_INSECURE_TLS", "1")
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("AH_REST_BASE_URL")
            .stdin(Stdio::null());
        cmd
    }

    fn run_ah(&self, args: &[&str], log: &mut TestLog) -> Result<std::process::Output> {
        let output = self
            .command()
            .args(args)
            .output()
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

    fn enroll_state_dir(&self) -> PathBuf {
        self.state.join("agent-harbor").join("enrollment-daemon")
    }

    fn registry(&self) -> EnrollmentRegistry {
        EnrollmentRegistry::load_or_default(&self.enroll_state_dir().join("enrollments.toml"))
            .unwrap_or_default()
    }

    fn invocations(&self) -> Vec<String> {
        std::fs::read_to_string(&self.invocations)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// The daemon's PID, if it is running.
    fn daemon_pid(&self) -> Option<u32> {
        let raw = std::fs::read_to_string(&self.pid_file).ok()?;
        let parsed: DaemonPidFile = serde_json::from_str(&raw).ok()?;
        ah_cli::daemon::is_pid_alive(parsed.pid).then_some(parsed.pid)
    }
}

/// Assert that nothing in the process tree ran `ah enroll`.
fn assert_no_enroll_invocation(user: &UserHost, log: &TestLog) {
    let invocations = user.invocations();
    assert!(
        invocations.iter().any(|line| line.starts_with("login ")),
        "the invocation recorder must have seen the login that drives this test \
         (otherwise its negative assertion proves nothing); recorded={invocations:?}; {}",
        log.context()
    );
    let enroll: Vec<&String> = invocations
        .iter()
        .filter(|line| line.split_whitespace().next() == Some("enroll"))
        .collect();
    assert!(
        enroll.is_empty(),
        "signing in must be the whole act: no `ah enroll` may run anywhere in the \
         process tree, but these did: {enroll:?}; {}",
        log.context()
    );
}

// =============================================================================
// Server-side observations
// =============================================================================

#[derive(Debug, sqlx::FromRow)]
struct GatewayRow {
    executor_id: String,
    owner_node: Option<String>,
    svid_serial: Option<String>,
}

/// Wait until exactly one claimed gateway row exists, and return it.
async fn wait_for_claimed_gateway(
    pool: &sqlx::AnyPool,
    timeout: Duration,
    log: &TestLog,
) -> Result<GatewayRow> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let rows: Vec<GatewayRow> = sqlx::query_as(
            "SELECT executor_id, owner_node, svid_serial FROM executor_gateways
              WHERE owner_node IS NOT NULL AND svid_serial IS NOT NULL
              ORDER BY executor_id",
        )
        .fetch_all(pool)
        .await
        .context("query executor_gateways")?;
        if let Some(row) = rows.into_iter().next() {
            return Ok(row);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    bail!(
        "no executor ever claimed a fleet gateway; {}",
        log.context()
    )
}

/// The executors the REST fleet view reports.
async fn list_executors(rest_base: &str) -> Result<Vec<Value>> {
    let body: Value = reqwest::get(format!("{rest_base}/api/v1/executors"))
        .await
        .context("GET /api/v1/executors")?
        .json()
        .await
        .context("decode /api/v1/executors")?;
    Ok(body.get("items").and_then(Value::as_array).cloned().unwrap_or_default())
}

/// Poll `GET /api/v1/executors` until an item with `source == "auto"` appears.
async fn wait_for_auto_executor(
    rest_base: &str,
    timeout: Duration,
    log: &TestLog,
) -> Result<Value> {
    let deadline = Instant::now() + timeout;
    let mut last = Vec::new();
    while Instant::now() < deadline {
        last = list_executors(rest_base).await.unwrap_or_default();
        if let Some(found) = last
            .iter()
            .find(|item| item.get("source").and_then(Value::as_str) == Some("auto"))
        {
            return Ok(found.clone());
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    bail!(
        "GET /api/v1/executors never listed a source=auto executor; last={last:?}; {}",
        log.context()
    )
}

async fn wait_until<F>(timeout: Duration, mut predicate: F) -> bool
where
    F: FnMut() -> bool,
{
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if predicate() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    predicate()
}

/// SIGTERM the per-user daemon and return its pid, without waiting for it to
/// exit.
///
/// The wait is the caller's because the interesting window opens at the signal,
/// not at the exit: the daemon announces Goodbye early in its drain and then
/// spends several more seconds flushing recordings and joining loops. A test
/// that waited for the process to disappear before it started watching the
/// server would be measuring the drain, not the announcement.
fn signal_daemon_stop(user: &UserHost) -> Result<u32> {
    let pid = user.daemon_pid().context("the per-user daemon must be running")?;
    // SAFETY: `kill(2)` with a pid this process just read from the daemon's own
    // PID file and confirmed alive.
    unsafe {
        libc::kill(pid as libc::pid_t, libc::SIGTERM);
    }
    Ok(pid)
}

// =============================================================================
// e2e_login_enrolls_machine_without_ah_enroll
// =============================================================================

/// Fleet Connect M2 verification entry.
///
/// Against a real server and daemon, an executor appears in
/// `GET /api/v1/executors` after `ah login` alone, with `source=auto`, and the
/// test asserts no `ah enroll` was invoked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn e2e_login_enrolls_machine_without_ah_enroll() -> Result<()> {
    let mut log = TestLog::create("e2e_login_enrolls_machine_without_ah_enroll")?;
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
    let mut log = TestLog::create("e2e_daemon_stop_marks_executor_offline_promptly")?;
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
    let daemon_log = user.home.join("Library").join("Logs").join("daemon.log");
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
    let mut log = TestLog::create("e2e_logout_removes_enrollment_and_wipes_identity")?;
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;
    let mut platform = start_platform(&root, &mut log).await?;
    let proxy = start_auth_proxy(&platform.rest_base).await?;
    let user = UserHost::new(&root)?;
    let pool = server_db(&platform.db_path).await?;

    // --- An operator row on the same host, connected by the §2.3 daemon ----
    //
    // Installed with the real `ah enroll install` into **the same registry**
    // the daemon's auto row will land in, and run by a real
    // `ah server enrollment-agent` — the per-host multiplexer an operator
    // installs. One `enrollments.toml`, two rows, two owners: this is the row
    // the logout must not touch, and having it share the file is what makes
    // "must not touch" a claim about provenance rather than about paths.
    //
    // Its capability comes from the self-enroll route under a different
    // `device_id` purely because that is the mint this harness can reach
    // without an administrator principal; what makes the row an operator row is
    // that `ah enroll install` wrote it (§2.4.4), which is what reconciliation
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
        .arg("enroll")
        .arg("--state-dir")
        .arg(&enroll_state)
        .arg("--control-socket")
        .arg(&enroll_sock)
        .arg("install")
        .arg("--remote-server")
        .arg(&platform.rest_base)
        .arg("--fleet-url")
        .arg(&platform.fleet_url)
        .arg("--name")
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
        .context("run ah enroll install")?;
    assert!(
        install.success(),
        "ah enroll install must succeed; {}",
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
            .env("AH_INSECURE_TLS", "1")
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
