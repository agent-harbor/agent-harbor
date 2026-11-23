// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The real end-to-end fleet harness: a real `ah server start` platform, a real
//! per-user daemon, a real mint over real HTTP, and a real mTLS QUIC handshake.
//!
//! Per `Fleet-Connect.milestones.org §Testing posture`, only the LLM may be
//! mocked. Concretely, in every suite built on this module:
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
//! * `ah login` (signing in, its unattended form and `ah login status`) and
//!   `ah logout` are the real binary.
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
//!
//! One module, two suites (`fleet_connect_m2_e2e.rs`, `fleet_connect_m3_e2e.rs`):
//! the harness is where "what is real in these tests" is decided, and two copies
//! of that decision is one copy too many.

#![allow(dead_code)]
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]

use ah_process_output::ReliableOutput;
use std::net::{SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use ah_cli::daemon::DaemonPidFile;
use ah_enroll_config::EnrollmentRegistry;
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
pub const READY_TIMEOUT: Duration = Duration::from_secs(240);

/// How long to wait for the daemon's enrollment to become visible server-side:
/// one mint, one redemption, one QUIC handshake, one gateway claim.
pub const ENROLL_TIMEOUT: Duration = Duration::from_secs(120);

/// The gateway lease TTL the access point renews on
/// (`access_point::GATEWAY_LEASE_TTL_SECS`). A Goodbye-driven release has to
/// land well inside this, because a release that merely waited out the lease
/// would be indistinguishable from the heartbeat timeout the milestone's
/// deliverable exists to avoid.
pub const GATEWAY_LEASE_TTL_SECS: u64 = 15;

pub fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

// =============================================================================
// Test log
// =============================================================================

pub struct TestLog {
    pub path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    pub fn create(suite: &str, test_name: &str) -> Result<Self> {
        let dir = PathBuf::from("target").join("test-logs").join("ah-cli").join(suite);
        std::fs::create_dir_all(&dir).context("create test log directory")?;
        let path = dir.join(format!("{test_name}-{}.log", uuid::Uuid::new_v4()));
        let file = std::fs::OpenOptions::new()
            .create_new(true)
            .append(true)
            .open(&path)
            .with_context(|| format!("create test log {}", path.display()))?;
        Ok(Self { path, file })
    }

    pub fn record(&mut self, line: impl AsRef<str>) {
        use std::io::Write as _;
        let _ = writeln!(self.file, "{}", line.as_ref());
    }

    /// The one-line pointer a failing assertion prints: path plus size, never
    /// the log body.
    pub fn context(&self) -> String {
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        format!("log={} ({size} bytes)", self.path.display())
    }

    pub fn stdio(&self) -> Result<Stdio> {
        Ok(Stdio::from(
            self.file.try_clone().context("clone test log")?,
        ))
    }
}

/// Kill-on-drop guard so a panicking assertion never leaves a server or daemon
/// running against the test's temp directories.
pub struct ChildGuard(pub Option<std::process::Child>);

impl ChildGuard {
    pub fn take(&mut self) -> Option<std::process::Child> {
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
pub fn reserve_udp_port() -> Result<u16> {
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
pub fn canonical_root(tmp: &tempfile::TempDir) -> Result<PathBuf> {
    tmp.path().canonicalize().context("canonicalize the temp root")
}

/// Wait for a daemon PID file that advertises the endpoints the caller needs.
///
/// `require_fleet` separates the two daemons this file runs: the platform must
/// have its QUIC listener bound before a test may assume the executor can dial
/// it, while the per-user daemon is started `--no-access-point-loop` and never
/// publishes one.
pub async fn wait_for_pid_file(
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

pub async fn wait_for_health(base_url: &str, timeout: Duration) -> Result<()> {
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
pub async fn server_db(db_path: &Path) -> Result<sqlx::AnyPool> {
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

pub struct Platform {
    pub rest_base: String,
    pub fleet_url: String,
    pub db_path: PathBuf,
    pub server: ChildGuard,
    /// The server's structured tracing log, so a test can assert on what the
    /// *server* observed (e.g. an executor's Goodbye). Its stdout/stderr carry
    /// only the listener banner; everything else `ah` emits goes through the
    /// file logger.
    pub server_log: PathBuf,
    /// The JWT signing secret, when one was required to bind.
    ///
    /// The auth proxy has to sign its session tokens with THIS value, or the
    /// token host B presents to `self-enroll` is rejected as malformed.
    pub jwt_secret: Option<String>,
    /// The REST API key, when one was required to bind.
    ///
    /// `ah server start` refuses to expose an unauthenticated REST listener on
    /// a non-loopback host, so a run whose second machine must reach the server
    /// has to carry a key — and every client then has to present it. `None` on
    /// loopback, where the daemon allows unauthenticated REST and the
    /// single-machine suites expect no key.
    pub api_key: Option<String>,
}

impl Platform {
    pub fn server_log(&self) -> String {
        std::fs::read_to_string(&self.server_log).unwrap_or_default()
    }
}

/// Which addresses the platform binds, and which it tells executors to dial.
///
/// These are the same thing for a single-machine suite and necessarily
/// different for M13's two-machine walk, which is the only reason the
/// distinction exists.
///
/// * `bind_host` is what the listeners bind. `0.0.0.0` when a second machine
///   must reach them.
/// * `advertise_host` is what goes into `AH_EXECUTOR_GATEWAY_URL`, i.e. the
///   address an executor dials. It must be reachable from EVERY host in the
///   fleet, so for a two-machine run it is the host's LAN address rather than
///   loopback (which host B cannot reach) or the guest's view of the host
///   (which host A cannot reach).
#[derive(Clone, Debug)]
pub struct PlatformBind {
    pub bind_host: String,
    pub advertise_host: String,
}

impl PlatformBind {
    /// Whether this bind obliges the server to have a REST credential.
    ///
    /// Mirrors the daemon's own test (`!rest_host.is_loopback()`), parsed the
    /// same way: `0.0.0.0` is not loopback, and neither is a LAN address, so
    /// both require a key. A hostname that does not parse is treated as
    /// non-loopback, which errs toward configuring auth that is not needed
    /// rather than omitting auth that is.
    pub fn requires_rest_auth(&self) -> bool {
        match self.bind_host.parse::<std::net::IpAddr>() {
            Ok(ip) => !ip.is_loopback(),
            Err(_) => self.bind_host != "localhost",
        }
    }
}

impl Default for PlatformBind {
    /// Loopback: the right answer for every suite whose machines are this one.
    fn default() -> Self {
        Self {
            bind_host: "127.0.0.1".to_string(),
            advertise_host: "127.0.0.1".to_string(),
        }
    }
}

/// Start the platform on loopback.
///
/// Delegates to [`start_platform_bound`] so that the two-machine walk and the
/// single-machine suites cannot drift in what "a real platform" means.
pub async fn start_platform(root: &Path, log: &mut TestLog) -> Result<Platform> {
    start_platform_bound(root, log, &PlatformBind::default()).await
}

/// Start the platform on loopback with REST auth (API key + JWT secret) forced
/// on, even though a loopback bind would not otherwise require it.
///
/// Self-Hosted-Fleet §3.1's OSS API-key login needs both: a key the client
/// exchanges, and a session secret the server signs the exchanged JWT with (and
/// then validates on `/executors/self-enroll`). Returns the `Platform` with
/// `api_key` / `jwt_secret` populated so the test can seed a `[servers.<name>]`
/// catalog entry and read the authenticated fleet view.
pub async fn start_platform_authenticated(root: &Path, log: &mut TestLog) -> Result<Platform> {
    start_platform_bound_forced(root, log, &PlatformBind::default(), true, None).await
}

/// The state a bootstrap-token hub (One-Click-Cloud-Launchers.md) is started
/// over: the directories standing in for `/var/lib/ah` and
/// `/run/ah-bootstrap`, which the test has already initialised with the real
/// `ah server bootstrap-token --init`.
pub struct BootstrapHub<'a> {
    pub state_dir: &'a Path,
    pub runtime_dir: &'a Path,
    /// Further environment of the hub process, as the appliance unit's
    /// `environment` would set it (the single-owner PostgreSQL selector, for
    /// one). Empty for the ordinary SQLite hub.
    pub extra_env: &'a [(&'a str, &'a str)],
}

/// Start the platform as the appliance's `ah-fleet-hub` unit does: no API key
/// and no session secret in the environment, the identity under
/// `<state>/identity` that `--init` created, and `AH_HUB_STATE_DIR` naming the
/// state, so the hub is claimable only through its bootstrap token.
pub async fn start_platform_bootstrap_hub(
    root: &Path,
    log: &mut TestLog,
    hub: &BootstrapHub<'_>,
) -> Result<Platform> {
    start_platform_bound_forced(root, log, &PlatformBind::default(), false, Some(hub)).await
}

pub async fn start_platform_bound(
    root: &Path,
    log: &mut TestLog,
    bind: &PlatformBind,
) -> Result<Platform> {
    start_platform_bound_forced(root, log, bind, false, None).await
}

async fn start_platform_bound_forced(
    root: &Path,
    log: &mut TestLog,
    bind: &PlatformBind,
    force_rest_auth: bool,
    bootstrap_hub: Option<&BootstrapHub<'_>>,
) -> Result<Platform> {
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
    // Beside the test log, NOT inside the temp root: the root is a `tempdir`
    // that is removed when the test ends, so a failure took its own explanation
    // with it and every diagnosis started by re-running the test.
    let tracing_log = log.path.with_extension("server-tracing.log");
    let server_log = std::fs::OpenOptions::new()
        .create_new(true)
        .append(true)
        .open(&server_log_path)
        .context("create server log")?;

    let fleet_port = reserve_udp_port()?;
    let fleet_url = format!("https://{}:{fleet_port}", bind.advertise_host);
    log.record(format!("fleet_url={fleet_url} bind={bind:?}"));

    // `ah server start` refuses a non-loopback REST listener without auth:
    //
    //   refusing to bind unauthenticated daemon REST to non-loopback host
    //   0.0.0.0; set AH_API_KEY or AH_JWT_SECRET, or bind REST to 127.0.0.1/::1
    //
    // That guard is correct, and it is a real difference between one machine
    // and two: a second machine can only reach the server over a non-loopback
    // address, so a two-machine deployment MUST configure a credential, while
    // every single-machine suite gets away without one. So the key is minted
    // exactly when the bind requires it, rather than always — setting one on
    // loopback would hide the unauthenticated path the other suites cover.
    // BOTH credentials, because the bind guard and the enrollment path do not
    // want the same one. The guard is satisfied by either
    // (`env_jwt_secret.is_some() || env_api_key.is_some()`), but self-enrollment
    // presents the JWT that `ah login` obtained, so with only an API key set the
    // second machine signs in, reaches `source=auto`, and is then refused:
    //
    //   self-enroll refused: HTTP 401 Unauthorized: {"error":"unauthorized",
    //   "message":"Invalid JWT token: Authentication error: JWT authentication
    //   not configured"}
    //
    // The API key is still minted because the harness's own REST reads use
    // `Authorization: ApiKey`, which is not a session and has no JWT to present.
    // Both are unique per run: a fixed secret shared between two concurrent runs
    // would let one run's client authenticate against the other's server.
    let (api_key, jwt_secret) = if force_rest_auth || bind.requires_rest_auth() {
        (
            Some(format!("walk-key-{}", uuid::Uuid::new_v4())),
            Some(format!("walk-jwt-{}", uuid::Uuid::new_v4())),
        )
    } else {
        (None, None)
    };
    if api_key.is_some() {
        log.record(
            "rest auth: AH_API_KEY + AH_JWT_SECRET minted (forced, or required by a \
             non-loopback bind; the guard takes either, self-enroll needs the JWT)",
        );
    }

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
        .arg(format!("{}:{fleet_port}", bind.bind_host))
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
        // Where the REST listener binds. Loopback for single-machine suites;
        // `0.0.0.0` when a second machine has to reach it.
        .env("AH_REST_HOST", &bind.bind_host)
        // The fleet QUIC server's certificate must be valid for the name the
        // client actually dials. `build_server_tls_from_shared_issuer_inner`
        // gives it `localhost`, `127.0.0.1`, `10.0.2.2` and the hostname, and it
        // adds the `--fleet-listen` host EXCEPT when that host is `0.0.0.0` or
        // `::` — which is exactly this bind. Without this the advertised LAN
        // address has no SAN, the client's rustls `ServerName` check fails, and
        // the CLIENT aborts the handshake; the server then logs
        // `Failed to establish fleet connection error=aborted by peer` from its
        // accept loop, which reads like a server-side rejection and is not one.
        // `AH_FLEET_SERVER_EXTRA_SANS` is the documented escape hatch for dev
        // wildcard binds, so the harness uses it rather than inventing one.
        .env("AH_FLEET_SERVER_EXTRA_SANS", &bind.advertise_host)
        .env("AH_PREWARM_ENABLED", "false")
        // `RUST_LOG` overrides `--log-level` (`ah_logging`'s `EnvFilter`), so
        // an ambient `RUST_LOG=error` in the developer's shell would empty the
        // tracing log above and turn every assertion that reads it into a
        // silent miss.
        .env_remove("RUST_LOG")
        .env_remove("AH_PLATFORM_BOT_TOKEN")
        .env_remove("AH_PLATFORM_BOT_TOKEN_FILE")
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_REST_BASE_URL")
        .stdin(Stdio::null())
        .stdout(Stdio::from(
            server_log.try_clone().context("clone server log")?,
        ))
        .stderr(Stdio::from(server_log));
    if let Some(hub) = bootstrap_hub {
        // The hub's own credentials come from its state directory, never from
        // the environment: a stray AH_API_KEY would make the hub claimable
        // without the token and defeat what the test is about.
        let identity = hub.state_dir.join("identity");
        cmd.env_remove("AH_API_KEY")
            .env_remove("AH_API_KEY_FILE")
            .env_remove("AH_API_KEYS_DIR")
            .env_remove("AH_JWT_SECRET")
            .env("AH_HUB_STATE_DIR", hub.state_dir)
            .env("AH_BOOTSTRAP_RUNTIME_DIR", hub.runtime_dir)
            .envs(hub.extra_env.iter().copied())
            .arg("--server-ca-cert")
            .arg(identity.join("ca.crt"))
            .arg("--server-ca-key")
            .arg(identity.join("ca.key"))
            .arg("--server-token-key")
            .arg(identity.join("token.key"));
    }
    if let Some(key) = &api_key {
        cmd.env("AH_API_KEY", key);
    }
    if let Some(secret) = &jwt_secret {
        cmd.env("AH_JWT_SECRET", secret);
    }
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
    // The PID file reports what the listener BOUND to, which for a wildcard
    // bind is `0.0.0.0` — fine to listen on, not a thing to dial, and useless
    // to a second machine. Substitute the advertised host in that case; a
    // loopback bind is unchanged, so the single-machine suites see exactly what
    // they saw before.
    let rest_host = match rest.host.parse::<std::net::IpAddr>() {
        Ok(ip) if ip.is_unspecified() => bind.advertise_host.clone(),
        _ => rest.host.clone(),
    };
    let rest_base = format!("http://{}:{}", rest_host, rest.port);
    log.record(format!("rest_base={rest_base}"));
    wait_for_health(&rest_base, Duration::from_secs(120))
        .await
        .with_context(|| format!("REST must be healthy; {}", log.context()))?;

    Ok(Platform {
        api_key,
        jwt_secret,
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
    /// Set when the server validates JWTs, i.e. when it bound non-loopback.
    jwt_secret: Option<String>,
}

pub struct AuthProxy {
    pub base: String,
    mints: Arc<AtomicUsize>,
    handle: tokio::task::JoinHandle<()>,
}

impl AuthProxy {
    pub fn mints(&self) -> usize {
        self.mints.load(Ordering::SeqCst)
    }

    pub fn stop(self) {
        self.handle.abort();
    }
}

pub async fn start_auth_proxy(upstream: &str) -> Result<AuthProxy> {
    start_auth_proxy_bound(upstream, &PlatformBind::default()).await
}

/// Start the auth proxy on a given bind.
///
/// Host B signs in THROUGH this proxy, not directly against the platform, so a
/// loopback-only proxy is unreachable from a second machine however well the
/// platform itself is bound — the walk's `ah login` on B would dial
/// `127.0.0.1` and hit its own loopback. The bind therefore has to match the
/// platform's, and `base` has to carry the advertised address rather than the
/// bound one.
pub async fn start_auth_proxy_bound(upstream: &str, bind: &PlatformBind) -> Result<AuthProxy> {
    start_auth_proxy_signed(upstream, bind, None).await
}

/// Start the auth proxy, signing its session tokens with `jwt_secret`.
///
/// The device-code flow this proxy stands in for returns an opaque string in
/// the single-machine suites, and nothing ever validates it there. A server
/// bound non-loopback DOES validate it: host B signs in, presents the token to
/// `/executors/self-enroll`, and is refused with
/// `Invalid JWT token: Authentication error: JWT token is malformed` unless the
/// token is a real HS256 JWT signed with the secret the server was given. So
/// when there is a secret, the proxy mints properly signed tokens.
pub async fn start_auth_proxy_signed(
    upstream: &str,
    bind: &PlatformBind,
    jwt_secret: Option<&str>,
) -> Result<AuthProxy> {
    let state = ProxyState {
        upstream: upstream.trim_end_matches('/').to_string(),
        client: reqwest::Client::builder()
            .timeout(Duration::from_secs(60))
            .build()
            .context("build proxy HTTP client")?,
        mints: Arc::new(AtomicUsize::new(0)),
        tokens_issued: Arc::new(AtomicUsize::new(0)),
        jwt_secret: jwt_secret.map(str::to_string),
    };
    let app = Router::new()
        .route("/api/v1/auth/device/code", post(device_code))
        .route("/api/v1/auth/device/token", post(device_token))
        .route("/api/v1/auth/refresh", post(refresh))
        .fallback(proxy_to_upstream)
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind(format!("{}:0", bind.bind_host))
        .await
        .with_context(|| format!("bind the auth proxy on {}", bind.bind_host))?;
    let addr: SocketAddr = listener.local_addr().context("auth proxy addr")?;
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok(AuthProxy {
        // The advertised host, not the bound one: a wildcard bind reports
        // `0.0.0.0`, which is an address to listen on and not one to dial.
        base: format!("http://{}:{}", bind.advertise_host, addr.port()),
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

/// The access token to hand back: a signed JWT when the server validates one,
/// otherwise the opaque string the single-machine suites have always seen.
///
/// Kept as one function so the two shapes cannot drift, and so a run that
/// should be signing cannot quietly fall back to the opaque form.
fn mint_access_token(state: &ProxyState, n: usize) -> String {
    let Some(secret) = &state.jwt_secret else {
        return format!("m2-access-{n}");
    };
    #[derive(serde::Serialize)]
    struct Claims {
        sub: String,
        exp: usize,
        org_id: Option<String>,
        roles: Vec<String>,
    }
    let claims = Claims {
        // One subject for the whole walk: both machines are the SAME user
        // signing in twice, which is the premise of "both appear in one fleet".
        sub: "walk-user".to_string(),
        exp: (chrono::Utc::now().timestamp() + 3600) as usize,
        org_id: None,
        roles: Vec::new(),
    };
    jsonwebtoken::encode(
        &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256),
        &claims,
        &jsonwebtoken::EncodingKey::from_secret(secret.as_bytes()),
    )
    .unwrap_or_else(|_| format!("m2-access-{n}"))
}

async fn device_token(State(state): State<ProxyState>) -> Json<Value> {
    let n = state.tokens_issued.fetch_add(1, Ordering::SeqCst);
    Json(json!({
        "access_token": mint_access_token(&state, n),
        "refresh_token": format!("m2-refresh-{n}"),
        "token_type": "Bearer",
        "expires_in": 3600,
    }))
}

async fn refresh(State(state): State<ProxyState>) -> Json<Value> {
    let n = state.tokens_issued.fetch_add(1, Ordering::SeqCst);
    Json(json!({
        "accessToken": mint_access_token(&state, n),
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
/// has to assert that **no** enrollment by hand ran ([`is_enrollment_by_hand`]),
/// and "the test did not type it" is not that assertion — the daemon, or any
/// child it spawns, could. Every `ah` invocation in these tests goes through
/// [`UserHost::shim`], a tiny script that appends its argv and `exec`s the
/// real binary, and the daemon spawner is
/// pointed at the same shim via `AH_BIN`, so such an `ah` from anywhere in the
/// process tree lands in the log.
pub struct UserHost {
    pub ah_home: PathBuf,
    pub home: PathBuf,
    pub state: PathBuf,
    pub runtime: PathBuf,
    /// Isolated `%APPDATA%` (Windows): the daemon resolves its log under it,
    /// and the ambient value would both pollute the developer's real roaming
    /// profile and hide the log from the test.
    pub appdata: PathBuf,
    /// Isolated `$XDG_CONFIG_HOME`. The user configuration file is
    /// `$AH_HOME/config.toml` (`AH_HOME` wins), but the ambient value would
    /// still reach every other XDG config lookup, such as the `systemd --user`
    /// unit directory.
    pub config_home: PathBuf,
    pub pid_file: PathBuf,
    pub control_sock: PathBuf,
    pub db_path: PathBuf,
    pub shim: PathBuf,
    pub invocations: PathBuf,
    /// The REST API key to present, when the server required one.
    api_key: Option<String>,
    /// Working directory for `ah` invocations, when the command must not run in
    /// the developer's own checkout.
    workspace: Option<PathBuf>,
    /// Further environment every `ah` this host runs gets ([`Self::with_env`]).
    extra_env: Vec<(String, std::ffi::OsString)>,
}

impl UserHost {
    /// Where the daemon this host spawns writes `daemon.log`: inside the
    /// host's `AH_HOME`, the state root it isolates the daemon in
    /// (`ah_logging::daemon_log_path`), on every platform and in dev mode
    /// alike.
    pub fn daemon_log_path(&self) -> PathBuf {
        self.ah_home.join("daemon.log")
    }
}

impl UserHost {
    pub fn new(root: &Path) -> Result<Self> {
        let ah_home = root.join("user-ah-home");
        let home = root.join("user-home");
        let state = root.join("user-state");
        let runtime = root.join("user-run");
        let appdata = root.join("user-appdata");
        let config_home = root.join("user-config");
        for dir in [&ah_home, &home, &state, &runtime, &appdata, &config_home] {
            std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        }
        let shim = root.join("ah-shim");
        let invocations = root.join("ah-invocations.log");
        let shim_script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$AH_INVOCATION_LOG\"\nexec \"{}\" \"$@\"\n",
            ah_bin().display()
        );
        #[cfg(unix)]
        ah_test_process_tree::write_executable(&shim, shim_script).context("write the ah shim")?;
        #[cfg(not(unix))]
        std::fs::write(&shim, shim_script).context("write the ah shim")?;
        std::fs::write(&invocations, b"").context("create the invocation log")?;

        Ok(Self {
            ah_home,
            home,
            state,
            runtime,
            appdata,
            config_home,
            pid_file: root.join("client.pid"),
            control_sock: root.join("c.sock"),
            db_path: root.join("client.sqlite"),
            shim,
            invocations,
            api_key: None,
            workspace: None,
            extra_env: Vec::new(),
        })
    }

    /// Present this REST API key on every `ah` this host runs.
    ///
    /// Needed only when the server had to bind non-loopback, which obliges it
    /// to require a credential — see `Platform::api_key`. Returns `self` so a
    /// caller can build the host in one expression.
    pub fn with_api_key(mut self, key: Option<String>) -> Self {
        self.api_key = key;
        self
    }

    /// Run `ah` from `dir` rather than from the test's own working directory.
    ///
    /// `ah task create` operates on the repository it is invoked in, so without
    /// this the walk would create branches and worktrees in the developer's
    /// checkout — a test that edits the repository it is testing.
    pub fn with_workspace(mut self, dir: PathBuf) -> Self {
        self.workspace = Some(dir);
        self
    }

    /// Give every `ah` this host runs — the daemon included — `key=value`, as a
    /// service manager's `Environment=` would (the managed configuration file,
    /// `AH_MANAGED_CONFIG`, say).
    pub fn with_env(mut self, key: &str, value: impl Into<std::ffi::OsString>) -> Self {
        self.extra_env.push((key.to_string(), value.into()));
        self
    }

    pub fn command(&self) -> Command {
        let mut cmd = Command::new(&self.shim);
        if let Some(dir) = &self.workspace {
            cmd.current_dir(dir);
        }
        if let Some(key) = &self.api_key {
            cmd.env("AH_API_KEY", key);
        }
        cmd.env("HOME", &self.home)
            .env("AH_HOME", &self.ah_home)
            .env("XDG_STATE_HOME", &self.state)
            .env("XDG_RUNTIME_DIR", &self.runtime)
            .env("XDG_CONFIG_HOME", &self.config_home)
            // `ah`'s own logs resolve under XDG_DATA_HOME when set and under
            // $HOME/.local/share otherwise (Linux), and under %APPDATA%
            // (Windows). Strip the ambient XDG override so the Linux path is
            // a pure function of the isolated HOME, and isolate APPDATA so a
            // Windows `ah` cannot pollute the real roaming profile.
            .env_remove("XDG_DATA_HOME")
            .env("APPDATA", &self.appdata)
            // The daemon's log lives in this host's AH_HOME
            // (`daemon_log_path`); a suite-level `AH_LOG_FILE` would move it
            // to the run's shared log instead.
            .env_remove("AH_LOG_FILE")
            // Nor may an ambient `RUST_LOG` filter it: it overrides the
            // daemon's default level, and an assertion that reads the daemon
            // log would then pass or fail on the developer's shell.
            .env_remove("RUST_LOG")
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
            // pins the bundle it received at redemption. No certificate
            // verification is switched off anywhere (there is no such toggle).
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("AH_REST_BASE_URL")
            .stdin(Stdio::null());
        // The developer's own managed file (`/etc/agent-harbor/users/…`)
        // must not reach the test (`ah_test_private_daemon::no_managed_config`
        // says why the named file must not exist); a test that wants one
        // names it through `with_env`, applied below.
        ah_test_private_daemon::apply_env(
            &mut cmd,
            &[ah_test_private_daemon::no_managed_config(&self.ah_home)],
        );
        for (key, value) in &self.extra_env {
            cmd.env(key, value);
        }
        cmd
    }

    pub fn run_ah(&self, args: &[&str], log: &mut TestLog) -> Result<std::process::Output> {
        let output = self
            .command()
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

    /// The user configuration file every `ah` this host runs reads
    /// (`$AH_HOME/config.toml`, because the host exports `AH_HOME`).
    pub fn user_config_path(&self) -> PathBuf {
        self.ah_home.join("config.toml")
    }

    pub fn enroll_state_dir(&self) -> PathBuf {
        self.state.join("agent-harbor").join("enrollment-daemon")
    }

    pub fn registry(&self) -> EnrollmentRegistry {
        EnrollmentRegistry::load_or_default(&self.enroll_state_dir().join("enrollments.toml"))
            .unwrap_or_default()
    }

    pub fn invocations(&self) -> Vec<String> {
        std::fs::read_to_string(&self.invocations)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// The daemon's PID, if it is running.
    pub fn daemon_pid(&self) -> Option<u32> {
        let raw = std::fs::read_to_string(&self.pid_file).ok()?;
        let parsed: DaemonPidFile = serde_json::from_str(&raw).ok()?;
        ah_cli::daemon::is_pid_alive(parsed.pid).then_some(parsed.pid)
    }
}

/// The `ah login` options that select its unattended (operator) form
/// (CLI/login.md § Unattended enrollment and enrollment management).
const UNATTENDED_LOGIN_OPTIONS: &[&str] = &[
    "--bootstrap-token",
    "--bootstrap-token-file",
    "--identity-provider",
    "--identity-spiffe-socket",
    "--identity-cert",
    "--identity-key",
    "--identity-vault-addr",
    "--identity-vault-mount",
    "--identity-vault-role",
    "--identity-vault-token",
    "--identity-exec-command",
    "--fleet-url",
    "--unless-enrolled",
    "--enrollment",
    "--default",
];

/// The `ah login` subcommands that manage enrollments.
const LOGIN_SUBCOMMANDS: &[&str] = &[
    "list",
    "status",
    "pause",
    "resume",
    "set-default",
    "reload",
    "share",
    "service",
];

/// The `ah login` subcommand a walk may use to observe what the daemon did.
/// Only `status`, which is all the walks have ever been allowed.
const READ_ONLY_LOGIN_SUBCOMMANDS: &[&str] = &["status"];

/// Whether the word at `index` is the `--bootstrap-token` of a hub claim
/// (`ah login --server <url> --bootstrap-token bootstrap_v1_...`,
/// One-Click-Cloud-Launchers.md), which is a sign-in that claims the hub for
/// its owner and not an enrollment by hand. The two forms share the flag and
/// differ by the token's prefix (CLI/login.md § Claiming a new hub).
fn is_hub_claim_token(words: &[&str], index: usize) -> bool {
    const HUB_TOKEN_PREFIX: &str = "bootstrap_v1_";
    match words[index].split_once('=') {
        Some(("--bootstrap-token", value)) => value.starts_with(HUB_TOKEN_PREFIX),
        Some(_) => false,
        None => {
            words[index] == "--bootstrap-token"
                && words.get(index + 1).is_some_and(|value| value.starts_with(HUB_TOKEN_PREFIX))
        }
    }
}

/// Whether one recorded invocation (its argv joined by spaces, subcommand
/// first) enrolls or manages an enrollment by hand rather than by signing in:
/// the retired `ah enroll`, the unattended form of `ah login`
/// (`--bootstrap-token[-file]`, the identity-provider options, `--fleet-url`,
/// `--unless-enrolled`, `--enrollment`, `--default`), or an `ah login`
/// enrollment subcommand. With `allow_read_only`, `ah login status`, the query
/// a test may legitimately make, is not counted.
pub fn is_enrollment_by_hand(invocation: &str, allow_read_only: bool) -> bool {
    let words: Vec<&str> = invocation.split_whitespace().collect();
    match words.first().copied() {
        Some("enroll") => true,
        Some("login") => {
            let unattended = words.iter().enumerate().any(|(index, word)| {
                let flag = word.split('=').next().unwrap_or(word);
                UNATTENDED_LOGIN_OPTIONS.contains(&flag) && !is_hub_claim_token(&words, index)
            });
            let subcommand =
                words.iter().skip(1).copied().find(|word| LOGIN_SUBCOMMANDS.contains(word));
            let manages = subcommand.is_some_and(|sub| {
                !(allow_read_only && READ_ONLY_LOGIN_SUBCOMMANDS.contains(&sub))
            });
            unattended || manages
        }
        _ => false,
    }
}

/// Assert that nothing in the process tree enrolled this machine by hand: no
/// `ah enroll`, no unattended `ah login`, no `ah login` enrollment subcommand.
pub fn assert_no_enroll_invocation(user: &UserHost, log: &TestLog) {
    let invocations = user.invocations();
    assert!(
        invocations.iter().any(|line| line.starts_with("login ")),
        "the invocation recorder must have seen the login that drives this test \
         (otherwise its negative assertion proves nothing); recorded={invocations:?}; {}",
        log.context()
    );
    let enroll: Vec<&String> =
        invocations.iter().filter(|line| is_enrollment_by_hand(line, false)).collect();
    assert!(
        enroll.is_empty(),
        "signing in must be the whole act: no enrollment by hand (`ah enroll`, an \
         unattended `ah login` or an `ah login` enrollment subcommand) may run \
         anywhere in the process tree, but these did: {enroll:?}; {}",
        log.context()
    );
}

// =============================================================================
// Server-side observations
// =============================================================================

#[derive(Debug, sqlx::FromRow)]
pub struct GatewayRow {
    pub executor_id: String,
    pub owner_node: Option<String>,
    pub svid_serial: Option<String>,
}

/// Wait until exactly one claimed gateway row exists, and return it.
pub async fn wait_for_claimed_gateway(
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
pub async fn list_executors(rest_base: &str) -> Result<Vec<Value>> {
    list_executors_authed(rest_base, None).await
}

/// `GET /api/v1/executors`, presenting an API key when the server requires one.
///
/// A non-loopback server rejects unauthenticated reads, and a rejection
/// deserializes to a body with no `items` — i.e. it is indistinguishable from
/// "the fleet is empty" unless the status is checked. So the status is checked:
/// an auth failure must not be reportable as a fleet that never filled.
pub async fn list_executors_authed(rest_base: &str, api_key: Option<&str>) -> Result<Vec<Value>> {
    let mut req = reqwest::Client::new().get(format!("{rest_base}/api/v1/executors"));
    if let Some(key) = api_key {
        req = req.header("authorization", format!("ApiKey {key}"));
    }
    let response = req.send().await.context("GET /api/v1/executors")?;
    let status = response.status();
    let body = response.text().await.context("read /api/v1/executors")?;
    anyhow::ensure!(
        status.is_success(),
        "GET /api/v1/executors returned {status}: {body}"
    );
    let body: Value =
        serde_json::from_str(&body).with_context(|| format!("decode /api/v1/executors: {body}"))?;
    Ok(body.get("items").and_then(Value::as_array).cloned().unwrap_or_default())
}

/// Poll `GET /api/v1/executors` until an item with `source == "auto"` appears.
pub async fn wait_for_auto_executor(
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

pub async fn wait_until<F>(timeout: Duration, mut predicate: F) -> bool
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
///
/// Unix-only because SIGTERM is: `libc` is a `cfg(unix)` dependency of `ah-cli`.
/// Its callers (the M2 and M3 suites) are unix-only targets already. The gate is
/// on this one function rather than on every target that includes the harness
/// so that the portable M13 `RemoteHostConfig` tests still build and run on
/// Windows.
#[cfg(unix)]
pub fn signal_daemon_stop(user: &UserHost) -> Result<u32> {
    let pid = user.daemon_pid().context("the per-user daemon must be running")?;
    // SAFETY: `kill(2)` with a pid this process just read from the daemon's own
    // PID file and confirmed alive.
    unsafe {
        libc::kill(pid as libc::pid_t, libc::SIGTERM);
    }
    Ok(pid)
}

/// Bring the per-user daemon up the way `ensure_daemon_running` does, and wait
/// for it on the signal `ensure_daemon_running` waits on.
///
/// Two details are load-bearing and both were paid for by earlier suites:
///
/// * The argv is the production one (`rest_cli::local_daemon_ensure_options_with`):
///   `server start --acp-uds <sock> --no-access-point-loop`. A daemon started
///   any other way would not run the startup fleet-reconciliation pass this
///   module's tests are about.
/// * Readiness is observed through [`ah_ipc::ReadinessChannel`], **not** the PID
///   file. The PID file is published before the daemon reaches the
///   fleet-reconciliation step, so a PID-file wait returns while the fleet work
///   is still unstarted and any assertion made against it races.
pub async fn spawn_user_daemon(user: &UserHost, log: &mut TestLog) -> Result<ChildGuard> {
    spawn_user_daemon_with(user, log, &[]).await
}

/// [`spawn_user_daemon`] with `extra` appended to the production argv, for a
/// daemon some other path starts with more flags (the VM-session path adds
/// `--fleet-listen`).
pub async fn spawn_user_daemon_with(
    user: &UserHost,
    log: &mut TestLog,
    extra: &[&str],
) -> Result<ChildGuard> {
    let readiness = ah_ipc::ReadinessChannel::new().context("create the readiness channel")?;
    let daemon = ChildGuard(Some(
        user.command()
            .env(ah_server::client::READY_TOKEN_ENV, readiness.token())
            .arg("server")
            .arg("start")
            .arg("--acp-uds")
            .arg(user.home.join("daemon-acp.sock"))
            .arg("--no-access-point-loop")
            .args(extra)
            .stdout(log.stdio()?)
            .stderr(log.stdio()?)
            .spawn()
            .context("spawn the per-user daemon")?,
    ));

    let mut waiter = readiness.into_waiter();
    if let Some(child) = daemon.0.as_ref() {
        // Turns "the daemon died during init" into an immediate error instead
        // of a silent wait to the backstop.
        let _ = waiter.watch_child(child);
    }
    let ready = tokio::task::spawn_blocking(move || waiter.wait(READY_TIMEOUT))
        .await
        .context("join the readiness wait")?;
    ready.map_err(|err| anyhow::anyhow!("{err:?}")).with_context(|| {
        format!(
            "the per-user daemon must signal readiness; {}",
            log.context()
        )
    })?;
    Ok(daemon)
}

/// One `issued_svids` row, as the assertions need it. Ordered oldest-first by
/// [`issued_svids_for`].
#[derive(Debug, sqlx::FromRow)]
pub struct IssuedSvid {
    pub serial_hex: String,
    pub vm_id: String,
    pub owner_user_id: Option<String>,
    pub revoked_at: Option<i64>,
}

/// Read `issued_svids` for one executor straight out of the server's database,
/// from outside the server process.
pub async fn issued_svids_for(pool: &sqlx::AnyPool, vm_id: &str) -> Result<Vec<IssuedSvid>> {
    sqlx::query_as(
        "SELECT serial_hex, vm_id, owner_user_id, revoked_at FROM issued_svids
          WHERE vm_id = ? ORDER BY issued_at ASC, serial_hex ASC",
    )
    .bind(vm_id)
    .fetch_all(pool)
    .await
    .context("query issued_svids")
}

/// Every gateway row the server holds, so a test can assert the fleet has not
/// grown a second entry for one machine.
pub async fn all_gateways(pool: &sqlx::AnyPool) -> Result<Vec<GatewayRow>> {
    sqlx::query_as(
        "SELECT executor_id, owner_node, svid_serial FROM executor_gateways ORDER BY executor_id",
    )
    .fetch_all(pool)
    .await
    .context("list executor_gateways")
}
