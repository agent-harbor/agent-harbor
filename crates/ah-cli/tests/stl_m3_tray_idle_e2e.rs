// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(unix)]

//! STL-M3 (Q4, decided A, 2026-11-18), end to end: a resident tray does not
//! keep the per-user daemon awake (Auto-Daemonization.md §_Activity and idle
//! shutdown_).
//!
//! * `e2e_daemon_idles_out_with_a_resident_tray_client` — a real daemon with a
//!   one-second idle window; a tray-class client holds the activity stream and
//!   polls the feedback feed, both marked as tray traffic. The daemon stops,
//!   removes its PID file, and the client (which, like the Background
//!   Process, only ever reads the PID file) does not bring it back.
//! * `e2e_daemon_stays_up_with_an_ordinary_stream_client` — the negative
//!   control: the same run with the tag left off, an ordinary REST client
//!   holding the same stream. The daemon stays up for as long as the stream is
//!   open and idles out only after it is dropped.
//!
//! Mocks: none in the daemon path (a real `ah server start
//! --no-access-point-loop` with REST on, its timeout from the user's
//! configuration file, "exited" read from the process table). The tray client
//! is this test's own HTTP client sending the requests the Background Process
//! sends, with the header names the two share from `ah-rest-api-contract`; the
//! real Background Process code is not linked here because it drags the Slint
//! renderer into this crate's tests. That the real feed threads send the tag,
//! and never start a daemon, is `crates/ah-background/tests/stl_m3_tray_traffic.rs`.

use std::time::{Duration, Instant};

use ah_rest_api_contract::tray_traffic::{
    TRAY_ACTIVITY_PATH, TRAY_CLIENT_HEADER, TRAY_CLIENT_VALUE, TRAY_FEEDBACK_PATH,
};
use anyhow::{Context, Result};

#[path = "common/fleet_connect_harness.rs"]
mod fleet_connect_harness;
use fleet_connect_harness::{
    READY_TIMEOUT, TestLog, UserHost, canonical_root, spawn_user_daemon_with, wait_for_pid_file,
};

const SUITE: &str = "stl-m3-tray-idle-e2e";
const IDLE_TIMEOUT_SECS: u64 = 1;
/// How long past the window a daemon may take to notice it and finish its
/// shutdown (bounded by the 15 s shutdown watchdog).
const EXIT_BUDGET: Duration = Duration::from_secs(45);

/// What the client has seen of its stream.
#[derive(Default)]
struct StreamState {
    frames: std::sync::atomic::AtomicUsize,
    ended: std::sync::atomic::AtomicBool,
}

struct Client {
    state: std::sync::Arc<StreamState>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Client {
    /// Connect to the daemon's REST endpoint as the tray does (tagged) or as
    /// an ordinary client does (`tagged == false`): one open activity stream
    /// and a feedback poll every 500 ms.
    async fn connect(host: &str, port: u16, tagged: bool) -> Result<Self> {
        let http = reqwest::Client::new();
        let base = format!("http://{host}:{port}");
        let with_tag = move |request: reqwest::RequestBuilder| {
            if tagged {
                request.header(TRAY_CLIENT_HEADER, TRAY_CLIENT_VALUE)
            } else {
                request
            }
        };
        let mut stream = with_tag(
            http.get(format!("{base}{TRAY_ACTIVITY_PATH}"))
                .header("accept", "text/event-stream"),
        )
        .send()
        .await
        .context("open the activity stream")?;
        anyhow::ensure!(
            stream.status().is_success(),
            "the activity stream answered {}",
            stream.status()
        );
        let state = std::sync::Arc::new(StreamState::default());
        let reader_state = state.clone();
        let reader = tokio::spawn(async move {
            while let Ok(Some(chunk)) = stream.chunk().await {
                if chunk.starts_with(b"data:") || chunk.windows(5).any(|w| w == b"data:") {
                    reader_state.frames.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
            }
            reader_state.ended.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        let poll_http = http.clone();
        let poller = tokio::spawn(async move {
            loop {
                let request =
                    with_tag(poll_http.get(format!("{base}{TRAY_FEEDBACK_PATH}?channel=tray")));
                let _ = request.send().await;
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        });
        Ok(Self {
            state,
            tasks: vec![reader, poller],
        })
    }

    fn stream_open(&self) -> bool {
        !self.state.ended.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn frames(&self) -> usize {
        self.state.frames.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

async fn wait_for_exit(
    child: &mut std::process::Child,
    limit: Duration,
) -> Result<Option<std::process::ExitStatus>> {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(status) = child.try_wait().context("poll the daemon")? {
            return Ok(Some(status));
        }
        if Instant::now() >= deadline {
            return Ok(None);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

struct Running {
    user: UserHost,
    daemon: fleet_connect_harness::ChildGuard,
    host: String,
    port: u16,
    log: TestLog,
    _tmp: tempfile::TempDir,
}

async fn start_daemon(test_name: &str) -> Result<Running> {
    let mut log = TestLog::create(SUITE, test_name)?;
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;
    let user = UserHost::new(&root)?;
    let path = user.user_config_path();
    std::fs::write(
        &path,
        format!("[daemon]\nidle-timeout-secs = {IDLE_TIMEOUT_SECS}\n"),
    )
    .with_context(|| format!("write {}", path.display()))?;
    let daemon = spawn_user_daemon_with(&user, &mut log, &[]).await?;
    let pid = wait_for_pid_file(&user.pid_file, READY_TIMEOUT, false)
        .await
        .with_context(|| format!("the daemon must publish its PID file; {}", log.context()))?;
    let rest = pid.rest.context("the daemon must serve REST")?;
    Ok(Running {
        user,
        daemon,
        host: rest.host,
        port: rest.port,
        log,
        _tmp: tmp,
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn e2e_daemon_idles_out_with_a_resident_tray_client() -> Result<()> {
    let mut run = start_daemon("e2e_daemon_idles_out_with_a_resident_tray_client").await?;
    let client = Client::connect(&run.host, run.port, true).await?;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        client.stream_open(),
        "the tray client is connected while the daemon is still up; {}",
        run.log.context()
    );

    let child = run.daemon.0.as_mut().expect("daemon child");
    let status = wait_for_exit(child, Duration::from_secs(IDLE_TIMEOUT_SECS) + EXIT_BUDGET).await?;
    let pid = child.id();
    let status = status.unwrap_or_else(|| {
        panic!(
            "a daemon whose only client is a tray (feed and polls tagged as tray traffic) must \
             idle out after its {IDLE_TIMEOUT_SECS} s window; still running; {}",
            run.log.context()
        )
    });
    assert!(
        status.success(),
        "an idle shutdown is a clean exit: {status:?}"
    );
    assert!(
        !run.user.pid_file.exists(),
        "the idled-out daemon removed its PID file; {}",
        run.log.context()
    );

    // The tray stays quiet: it only reads the PID file, so across several of
    // its own discovery ticks nothing brings the daemon back.
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert!(
        !run.user.pid_file.exists() && !ah_cli::daemon::is_pid_alive(pid),
        "the tray must not restart the daemon it saw idle out; {}",
        run.log.context()
    );
    drop(client);
    Ok(())
}

/// Negative control: the same run with an ordinary client (no tag) holding the
/// same stream keeps the daemon up, so the test above passes because of the
/// tag and not because the stream is ignored for some other reason.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn e2e_daemon_stays_up_with_an_ordinary_stream_client() -> Result<()> {
    let mut run = start_daemon("e2e_daemon_stays_up_with_an_ordinary_stream_client").await?;
    let client = Client::connect(&run.host, run.port, false).await?;

    // Eight windows with the stream open.
    tokio::time::sleep(Duration::from_secs(IDLE_TIMEOUT_SECS * 8)).await;
    let child = run.daemon.0.as_mut().expect("daemon child");
    assert!(
        child.try_wait()?.is_none(),
        "an ordinary client holding the stream keeps the daemon up; {}",
        run.log.context()
    );
    assert!(
        client.stream_open() && client.frames() > 0,
        "the stream is live"
    );

    // Letting go restores the timer: the daemon idles out afterwards.
    drop(client);
    let status = wait_for_exit(child, Duration::from_secs(IDLE_TIMEOUT_SECS) + EXIT_BUDGET).await?;
    assert!(
        status.is_some_and(|status| status.success()),
        "once the stream is gone the daemon idles out; {}",
        run.log.context()
    );
    Ok(())
}
