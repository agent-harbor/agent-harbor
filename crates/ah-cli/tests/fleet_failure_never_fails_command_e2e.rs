// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(unix)]

//! Fleet Connect M2 verification entry
//! `e2e_enrollment_failure_never_fails_the_user_command`.
//!
//! Executor-Enrollment.md §2.4.2: "Steps 2-3 run in the background and never
//! block the `ah` command that spawned the daemon. A self-enrollment failure —
//! offline, expired login, server unreachable, permission denied — is recorded
//! on the enrollment row and surfaced by `ah login status`, but it **never**
//! fails the user's actual command. Local work does not depend on the fleet
//! being reachable."
//!
//! Only the LLM is mocked. The daemon is a real `ah server start` process
//! running the real background reconciliation pass; `ah task create` is the
//! real binary launching a real task through the real local task manager and a
//! real multiplexer; and the agent session is a real recorded `ah tui
//! acp-client` speaking real ACP over stdio to a real `mock-agent` process
//! replaying `tests/scenarios/basic/acp_echo.yaml`.
//!
//! The "unreachable server" is a **black hole**: a real TCP listener that
//! accepts the connection, reads the request, and never answers. That is
//! deliberately the worst case rather than the easiest one — a refused
//! connection fails in microseconds and would not discriminate a background
//! reconciliation from a blocking one, while a black hole holds the mint open
//! for its full 30-second budget. The daemon has to become ready, and the
//! user's work has to run to completion, while that mint is still outstanding.

use ah_process_output::ReliableOutput;
use std::io::Read as _;
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_cli::daemon::DaemonPidFile;
use ah_enroll_config::{EnrollmentRegistry, EnrollmentSource};
use anyhow::{Context, Result, bail};

/// The reconciler's own mint budget (`ah_cli::fleet`'s `MINT_TIMEOUT`). The
/// row's failure cannot be recorded before this elapses, and the daemon must be
/// ready long before it.
const MINT_TIMEOUT: Duration = Duration::from_secs(30);

/// Readiness budget for a cold daemon (SQLite migrations, three sockets).
const READY_TIMEOUT: Duration = Duration::from_secs(240);

/// The assistant text `tests/scenarios/basic/acp_echo.yaml` replays. Seeing it
/// come back out of the recorder is what makes "the agent session ran" a fact
/// rather than an inference from an exit code.
const SCENARIO_PROMPT: &str = "Hello from Scenario";
const SCENARIO_REPLY: &str = "Echo: Hello from Scenario";

fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

fn mock_agent_bin() -> PathBuf {
    ah_bin().parent().expect("cargo bin dir").join("mock-agent")
}

fn acp_echo_scenario() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/scenarios/basic/acp_echo.yaml")
        .canonicalize()
        .expect("canonicalize the acp_echo scenario path")
}

struct TestLog {
    path: PathBuf,
}

impl TestLog {
    fn create(test_name: &str) -> Self {
        let dir = PathBuf::from("target")
            .join("test-logs")
            .join("ah-cli")
            .join("fleet-failure-never-fails");
        std::fs::create_dir_all(&dir).expect("create test log directory");
        let path = dir.join(format!("{test_name}-{}.log", uuid::Uuid::new_v4()));
        std::fs::write(&path, b"").expect("create test log");
        Self { path }
    }

    fn record(&self, line: impl AsRef<str>) {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&self.path)
            .expect("open test log");
        let _ = writeln!(file, "{}", line.as_ref());
    }

    fn context(&self) -> String {
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        format!("log={} ({size} bytes)", self.path.display())
    }

    fn stdio(&self) -> Stdio {
        Stdio::from(
            std::fs::OpenOptions::new()
                .append(true)
                .open(&self.path)
                .expect("open test log"),
        )
    }
}

struct ChildGuard(Option<std::process::Child>);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

// =============================================================================
// The black hole
// =============================================================================

/// A TCP listener that completes the handshake, reads the request, and then
/// never writes a byte.
///
/// This is what a firewalled or packet-dropping platform looks like from the
/// daemon's side, and it is the case that actually discriminates "reconciliation
/// runs on a background task" from "reconciliation runs before the daemon is
/// ready": a refused connection returns instantly and proves nothing.
struct BlackHole {
    port: u16,
    requests: Arc<AtomicUsize>,
    /// Accepted connections are parked rather than dropped: dropping the socket
    /// sends a FIN and turns the black hole into a fast failure.
    _parked: Arc<Mutex<Vec<TcpStream>>>,
}

impl BlackHole {
    fn start() -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").context("bind the black hole")?;
        let port = listener.local_addr().context("black hole addr")?.port();
        let requests = Arc::new(AtomicUsize::new(0));
        let parked: Arc<Mutex<Vec<TcpStream>>> = Arc::new(Mutex::new(Vec::new()));
        let thread_requests = requests.clone();
        let thread_parked = parked.clone();
        std::thread::Builder::new()
            .name("m2-black-hole".to_string())
            .spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else { break };
                    let mut buf = [0u8; 4096];
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                    let _ = stream.read(&mut buf);
                    thread_requests.fetch_add(1, Ordering::SeqCst);
                    if let Ok(mut parked) = thread_parked.lock() {
                        parked.push(stream);
                    }
                }
            })
            .context("spawn the black hole thread")?;
        Ok(Self {
            port,
            requests,
            _parked: parked,
        })
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn requests(&self) -> usize {
        self.requests.load(Ordering::SeqCst)
    }
}

// =============================================================================
// Fixture
// =============================================================================

struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    repo: PathBuf,
    ah_home: PathBuf,
    home: PathBuf,
    state: PathBuf,
    runtime: PathBuf,
    pid_file: PathBuf,
    control_sock: PathBuf,
    db_path: PathBuf,
}

fn git(repo: &Path, args: &[&str]) -> Result<()> {
    let output = Command::new("git")
        .args(args)
        .current_dir(repo)
        .reliable_output()
        .with_context(|| format!("run git {args:?}"))?;
    anyhow::ensure!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

impl Fixture {
    fn new() -> Result<Self> {
        let tmp = tempfile::tempdir().context("create tempdir")?;
        // Canonicalize: on macOS the platform temp root reaches the real
        // directory through symlinks (`/var` → `/private/var`), and the
        // logger's directory handling deliberately walks each component with
        // `O_NOFOLLOW`. Handing it an uncanonicalized HOME makes every `ah`
        // child fail at startup for a reason that has nothing to do with this
        // test.
        let root = tmp.path().canonicalize().context("canonicalize the temp root")?;
        let repo = root.join("repo");
        let ah_home = root.join("ah-home");
        let home = root.join("home");
        let state = root.join("state");
        let runtime = root.join("run");
        for dir in [&repo, &ah_home, &home, &state, &runtime] {
            std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        }
        git(&repo, &["init", "-b", "main"])?;
        git(&repo, &["config", "user.email", "tester@example.com"])?;
        git(&repo, &["config", "user.name", "Tester"])?;
        std::fs::write(repo.join("README.md"), "initial").context("seed README")?;
        git(&repo, &["add", "README.md"])?;
        git(&repo, &["commit", "-m", "initial"])?;

        Ok(Self {
            repo,
            ah_home,
            home,
            state,
            runtime,
            pid_file: root.join("daemon.pid"),
            control_sock: root.join("c.sock"),
            db_path: root.join("daemon.sqlite"),
            root,
            _tmp: tmp,
        })
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(ah_bin());
        cmd.current_dir(&self.repo)
            .env("HOME", &self.home)
            .env("AH_HOME", &self.ah_home)
            .env("XDG_STATE_HOME", &self.state)
            .env("XDG_RUNTIME_DIR", &self.runtime)
            .env("AH_DAEMON_PID_FILE", &self.pid_file)
            .env("AH_DAEMON_CONTROL_SOCK", &self.control_sock)
            .env("AH_DAEMON_DB_PATH", &self.db_path)
            .env("AH_REST_PORT", "0")
            .env("AH_PREWARM_ENABLED", "false")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("AH_CMDTRACE_LOG", "0")
            .env("STACKABLE_HOOKS_LOG", "0")
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("AH_REST_BASE_URL")
            .stdin(Stdio::null());
        cmd
    }

    fn run_ah(&self, args: &[&str], log: &TestLog) -> Result<std::process::Output> {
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

    /// Write the session store `ah login` would have left behind, pointing at
    /// `server`. Written directly because the point of this test is a platform
    /// that cannot be reached — including by `ah login` itself.
    fn write_platform_session(&self, server: &str) -> Result<()> {
        let path = self.ah_home.join("credentials").join("vault").join("session.json");
        std::fs::create_dir_all(path.parent().expect("vault dir")).context("create vault dir")?;
        let body = serde_json::json!({
            "sessions": {
                server: {
                    "server": server,
                    "access_token": "m2-offline-access",
                    "refresh_token": "m2-offline-refresh",
                    "device_name": "m2-offline-host",
                }
            }
        });
        std::fs::write(&path, serde_json::to_vec(&body).context("encode sessions")?)
            .context("write session store")?;
        Ok(())
    }

    fn enroll_state_dir(&self) -> PathBuf {
        self.state.join("agent-harbor").join("enrollment-daemon")
    }

    fn registry(&self) -> EnrollmentRegistry {
        EnrollmentRegistry::load_or_default(&self.enroll_state_dir().join("enrollments.toml"))
            .unwrap_or_default()
    }
}

async fn wait_for_pid_file(path: &Path, timeout: Duration) -> Option<DaemonPidFile> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(raw) = std::fs::read_to_string(path) {
            if let Ok(parsed) = serde_json::from_str::<DaemonPidFile>(&raw) {
                if parsed.rest.is_some() {
                    return Some(parsed);
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    None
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
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    predicate()
}

// =============================================================================
// The test
// =============================================================================

/// Fleet Connect M2 verification entry.
///
/// With the platform session pointing at an unreachable server, `ah task` still
/// drives a real agent session to completion; the failure appears only in
/// `ah login status`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn e2e_enrollment_failure_never_fails_the_user_command() -> Result<()> {
    let log = TestLog::create("e2e_enrollment_failure_never_fails_the_user_command");
    let fixture = Fixture::new()?;
    let black_hole = BlackHole::start()?;
    fixture.write_platform_session(&black_hole.url())?;
    log.record(format!("unreachable platform = {}", black_hole.url()));

    // --- The daemon comes up while the mint is still hanging ---------------
    //
    // Spawned with the same argv `ensure_daemon_running` uses for the per-user
    // daemon, so its startup path — including the background
    // fleet-reconciliation pass — is the production one.
    //
    // Readiness is observed through the **readiness channel**, exactly the way
    // `ensure_daemon_running` observes it, and deliberately not through the PID
    // file. The PID file is published in phase 4a, *before* the daemon reaches
    // the fleet-reconciliation step, so a reconciliation that blocked startup
    // outright would still produce a PID file promptly and a PID-file timing
    // assertion would be vacuous. (Measured: with the startup pass changed from
    // `tokio::spawn` to an inline `await`, the PID-file version of this test
    // still passed.) The readiness signal is emitted in phase 4b, after the
    // pass is launched, so it is the one observation that can tell "spawned"
    // from "awaited" — and it is also the observation a real `ah` command waits
    // on, which is what the deliverable is about.
    let readiness =
        ah_ipc::ReadinessChannel::new().context("create the daemon readiness channel")?;
    let mut daemon = ChildGuard(Some(
        fixture
            .command()
            .env(ah_server::client::READY_TOKEN_ENV, readiness.token())
            .arg("server")
            .arg("start")
            .arg("--no-access-point-loop")
            .arg("--acp-uds")
            .arg(fixture.root.join("acp.sock"))
            .stdout(log.stdio())
            .stderr(log.stdio())
            .spawn()
            .context("spawn the per-user daemon")?,
    ));

    let started = Instant::now();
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
            "the daemon must signal readiness even with the fleet unreachable; {}",
            log.context()
        )
    })?;
    let ready_after = started.elapsed();
    let pid = wait_for_pid_file(&fixture.pid_file, READY_TIMEOUT).await.with_context(|| {
        format!(
            "a daemon that signalled readiness must have published its PID file; {}",
            log.context()
        )
    })?;
    log.record(format!(
        "daemon pid={} signalled readiness after {ready_after:?}",
        pid.pid
    ));

    // The mint really is outstanding: the black hole has the daemon's request
    // and has answered nothing. Readiness having already happened is the
    // deliverable "reconciliation runs on a background task and never blocks".
    let attempted = wait_until(Duration::from_secs(30), || black_hole.requests() > 0).await;
    assert!(
        attempted,
        "the daemon must actually have attempted the self-enroll mint, or this \
         test proves nothing about failures; {}",
        log.context()
    );
    assert!(
        ready_after < MINT_TIMEOUT,
        "the daemon signalled readiness only after {ready_after:?}, at or past the \
         mint's own timeout ({MINT_TIMEOUT:?}) — reconciliation is blocking startup; {}",
        log.context()
    );

    // --- `ah task` is unaffected ------------------------------------------
    let create = fixture.run_ah(
        &[
            "task",
            "create",
            "m2-offline",
            "--prompt",
            SCENARIO_PROMPT,
            "--model",
            "mock",
            "--push-to-remote",
            "false",
            "--non-interactive",
            "--fs-snapshots",
            "disable",
            "--working-copy",
            "in-place",
        ],
        &log,
    )?;
    assert!(
        create.status.success(),
        "a fleet this host cannot reach must not fail `ah task create`; {}",
        log.context()
    );
    let create_output = format!(
        "{}{}",
        String::from_utf8_lossy(&create.stdout),
        String::from_utf8_lossy(&create.stderr)
    );
    for leak in ["self-enroll", "enrollment failed", "fleet reconciliation"] {
        assert!(
            !create_output.contains(leak),
            "the enrollment failure must not surface on the user's command \
             (found {leak:?}); {}",
            log.context()
        );
    }

    // --- …and a real agent session runs to completion ---------------------
    //
    // `ah task create` hands the pane off to the multiplexer and returns, so the
    // session it launched cannot be awaited in-band. This drives the same
    // recorded-agent path it launches — `ah agent record` around a real ACP
    // client — directly, so the test can watch it reach `completed` and read
    // the agent's own reply back out of the recorder.
    let recording = fixture.root.join("offline-session.ahr");
    let agent_cmd = format!(
        "{} --scenario {}",
        mock_agent_bin().display(),
        acp_echo_scenario().display()
    );
    let session = fixture.run_ah(
        &[
            "agent",
            "record",
            "--out-file",
            &recording.to_string_lossy(),
            "--headless",
            "--session-id",
            "m2-offline-session",
            "--",
            &ah_bin().to_string_lossy(),
            "tui",
            "acp-client",
            "--acp-agent-cmd",
            &agent_cmd,
            "--prompt",
            SCENARIO_PROMPT,
        ],
        &log,
    )?;
    assert!(
        session.status.success(),
        "the agent session must run with the fleet unreachable; {}",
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

    // --- …and the failure is recorded where the spec says it is -----------
    let recorded = wait_until(MINT_TIMEOUT + Duration::from_secs(90), || {
        fixture.registry().enrollments.iter().any(|row| {
            row.source == EnrollmentSource::Auto
                && row.last_error.as_deref().is_some_and(|err| !err.is_empty())
        })
    })
    .await;
    let registry = fixture.registry();
    assert!(
        recorded,
        "the self-enrollment failure must be recorded ON THE ROW so it survives \
         the daemon that saw it; registry={:?}; {}",
        registry.enrollments,
        log.context()
    );

    let status_out = fixture.run_ah(
        &[
            "login",
            "--state-dir",
            &fixture.enroll_state_dir().to_string_lossy(),
            "status",
        ],
        &log,
    )?;
    assert!(
        status_out.status.success(),
        "ah login status must succeed; {}",
        log.context()
    );
    let rendered = String::from_utf8_lossy(&status_out.stdout);
    assert!(
        rendered.contains("last-error=") && rendered.contains("not-connected-because="),
        "ah login status must name the failure: got {rendered:?}; {}",
        log.context()
    );

    if let Some(mut child) = daemon.0.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    Ok(())
}

/// Guard: the black hole must really black-hole. If it ever answered, the
/// timing assertion in the test above would be vacuous.
#[test]
fn black_hole_never_answers() -> Result<()> {
    use std::io::Write as _;
    let hole = BlackHole::start()?;
    let mut stream = TcpStream::connect(("127.0.0.1", hole.port)).context("connect")?;
    stream.write_all(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n").context("write")?;
    stream
        .set_read_timeout(Some(Duration::from_millis(750)))
        .context("set timeout")?;
    let mut buf = [0u8; 16];
    match stream.read(&mut buf) {
        Ok(0) => bail!("the black hole closed the connection instead of holding it"),
        Ok(n) => bail!("the black hole answered {n} bytes"),
        Err(err)
            if matches!(
                err.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ) => {}
        Err(err) => bail!("unexpected error from the black hole: {err}"),
    }
    Ok(())
}
