// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for `ah_server::current_port()` — the M2 deliverable from
//! `specs/Dev-VM-Sessions.md` §_M2 — `ah_server::current_port()`
//! primitive_.
//!
//! Each test isolates daemon state under a fresh tempdir and uses the
//! in-process spawner (matching the existing
//! `concurrent_clients_spawn_only_one_daemon` test in
//! `crates/ah-daemon/src/client.rs`) so the test binary does not need a
//! real `ah daemon serve` to validate the primitive's logic.

#![cfg(unix)]

use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, TcpListener};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::time::Duration;

use anyhow::Result;
use tempfile::TempDir;

use ah_server::client::EnsureDaemonOptions;
use ah_server::pidfile::{DaemonPidFile, RestEndpoint, read_pid_file, write_pid_file_atomic};
use ah_server::port::{CurrentPortOptions, current_port_with_options_for_tests};

/// Shared scaffolding: a tempdir-owned set of paths + a spawn-count
/// shared across in-process "daemon" invocations so the warm-hit test
/// can verify no second spawn occurred.
struct DaemonFixture {
    _dir: TempDir,
    pid_file: PathBuf,
    control_sock: PathBuf,
    spawn_count: Arc<AtomicUsize>,
    /// Pid assigned by the most recent in-proc spawn. Tests assert this
    /// matches the pid recorded in the PID file the primitive reads.
    last_spawn_pid: Arc<AtomicU32>,
}

impl DaemonFixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = dir.path().join("daemon.pid");
        let control_sock = dir.path().join("daemon.sock");
        Self {
            _dir: dir,
            pid_file,
            control_sock,
            spawn_count: Arc::new(AtomicUsize::new(0)),
            last_spawn_pid: Arc::new(AtomicU32::new(0)),
        }
    }

    fn options(&self, overall_timeout: Duration) -> CurrentPortOptions {
        CurrentPortOptions {
            pid_file_path: self.pid_file.clone(),
            control_sock_path: self.control_sock.clone(),
            // spawn_args is unused by the in-proc spawner but must be
            // non-empty for the `EnsureDaemonOptions` invariant.
            spawn_args: vec!["unused-by-inproc-tests".into()],
            spawn_env: Vec::new(),
            overall_timeout,
        }
    }
}

/// Factory for the in-proc spawner: bumps `spawn_count`, allocates an
/// ephemeral TCP port (the "REST" port), binds the control UDS, and
/// atomically writes the PID file. Returns once the PID file is on
/// disk and the control socket is accepting — i.e. mirrors the
/// observable post-conditions of a real `ah daemon serve` startup that
/// the primitive's discovery loop polls for.
fn inproc_spawner(
    spawn_count: Arc<AtomicUsize>,
    last_spawn_pid: Arc<AtomicU32>,
) -> impl FnOnce(EnsureDaemonOptions) -> Pin<Box<dyn Future<Output = Result<()>> + Send>> + Send + 'static
{
    move |opts: EnsureDaemonOptions| {
        let spawn_count = spawn_count.clone();
        let last_spawn_pid = last_spawn_pid.clone();
        Box::pin(async move {
            spawn_count.fetch_add(1, Ordering::SeqCst);

            if let Some(parent) = opts.control_sock_path.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }

            // Allocate an ephemeral REST port. This is what `current_port`
            // ultimately surfaces back to the caller. We drop the
            // listener immediately because the in-proc "daemon" does
            // not actually serve REST traffic in these tests — we are
            // only verifying that the primitive correctly threads the
            // port from PID file to return value.
            let probe = TcpListener::bind((IpAddr::V4(Ipv4Addr::LOCALHOST), 0))?;
            let rest_port = probe.local_addr()?.port();
            drop(probe);

            let mut listener = ah_ipc::IpcListener::bind(&opts.control_sock_path)?;
            // Keep every accepted connection open until the client hangs up,
            // as a real daemon does. Dropping it at once raced the client's
            // listener check: `connect_trusted` reads the listener's
            // credentials after `connect`, and on macOS the peer pid
            // (`LOCAL_PEEREPID`) is gone with ENOTCONN once the listener has
            // closed its end, so the check failed closed with "the connection
            // carries no kernel peer credentials". Linux keeps `SO_PEERCRED`
            // after the close, which is why only macOS failed.
            tokio::spawn(async move {
                while let Ok(mut stream) = listener.accept().await {
                    tokio::spawn(async move {
                        let mut sink = [0u8; 256];
                        while matches!(
                            tokio::io::AsyncReadExt::read(&mut stream, &mut sink).await,
                            Ok(n) if n > 0
                        ) {}
                    });
                }
            });

            let pid = std::process::id();
            last_spawn_pid.store(pid, Ordering::SeqCst);

            write_pid_file_atomic(
                &opts.pid_file_path,
                &DaemonPidFile {
                    pid,
                    version: "0.0.0-current-port-test".to_string(),
                    started_at: chrono::Utc::now().to_rfc3339(),
                    control_sock: opts.control_sock_path,
                    rest: Some(RestEndpoint {
                        host: "127.0.0.1".to_string(),
                        port: rest_port,
                    }),
                    fleet: None,
                    acp_sock: None,
                    task_manager_sock: None,
                    database: None,
                    build: None,
                    commit: None,
                    log_file: None,
                },
            )?;
            Ok(())
        })
    }
}

/// (1) Cold start: with no PID file present, `current_port` must spawn
/// the daemon, return the REST port the in-proc spawner allocated, and
/// leave a PID file at the expected path whose `rest.port` matches.
#[tokio::test(flavor = "multi_thread")]
async fn cold_start_spawns_daemon_and_returns_port() {
    let fx = DaemonFixture::new();
    assert!(!fx.pid_file.exists(), "test precondition: no PID file");

    let port = current_port_with_options_for_tests(
        fx.options(Duration::from_secs(5)),
        inproc_spawner(fx.spawn_count.clone(), fx.last_spawn_pid.clone()),
    )
    .await
    .expect("cold-start current_port should spawn and return a port");

    assert_eq!(
        fx.spawn_count.load(Ordering::SeqCst),
        1,
        "cold start must trigger exactly one spawn"
    );
    assert!(port != 0, "spawned daemon must advertise a non-zero port");
    assert!(
        fx.pid_file.exists(),
        "PID file must be created at the configured path"
    );

    let pf = read_pid_file(&fx.pid_file).expect("PID file readable");
    assert_eq!(pf.pid, fx.last_spawn_pid.load(Ordering::SeqCst));
    let rest = pf.rest.expect("PID file must carry a REST endpoint");
    assert_eq!(
        rest.port, port,
        "PID file port must match current_port return value"
    );
}

/// (2) Warm hit: a second `current_port` call must return the same port
/// without invoking the spawner. Verifies idempotency.
#[tokio::test(flavor = "multi_thread")]
async fn warm_hit_returns_same_port_without_respawn() {
    let fx = DaemonFixture::new();

    let first_port = current_port_with_options_for_tests(
        fx.options(Duration::from_secs(5)),
        inproc_spawner(fx.spawn_count.clone(), fx.last_spawn_pid.clone()),
    )
    .await
    .expect("first call should spawn and return a port");
    assert_eq!(fx.spawn_count.load(Ordering::SeqCst), 1);
    let first_pid = fx.last_spawn_pid.load(Ordering::SeqCst);

    let second_port = current_port_with_options_for_tests(
        fx.options(Duration::from_secs(5)),
        inproc_spawner(fx.spawn_count.clone(), fx.last_spawn_pid.clone()),
    )
    .await
    .expect("warm call should reuse the existing daemon");

    assert_eq!(
        second_port, first_port,
        "warm call must return the same port as the cold call"
    );
    assert_eq!(
        fx.spawn_count.load(Ordering::SeqCst),
        1,
        "warm call must NOT invoke the spawner"
    );
    // The PID recorded in the file must not have changed either.
    let pf = read_pid_file(&fx.pid_file).expect("PID file readable");
    assert_eq!(
        pf.pid, first_pid,
        "PID file must still reference the original daemon"
    );
}

/// (3) Stale recovery: a PID file pointing at a dead PID must be
/// detected by the discovery loop, cleaned up, and a fresh daemon must
/// be spawned. The returned port comes from the NEW daemon.
#[tokio::test(flavor = "multi_thread")]
async fn stale_pid_file_triggers_respawn() {
    let fx = DaemonFixture::new();

    // Plant a stale PID file. PID `u32::MAX - 1` is essentially
    // guaranteed not to refer to a live process (matches
    // `pidfile::is_pid_alive_rejects_invalid_pid` upstream test).
    let stale_pid: u32 = u32::MAX - 1;
    let stale_sock = fx._dir.path().join("stale.sock");
    write_pid_file_atomic(
        &fx.pid_file,
        &DaemonPidFile {
            pid: stale_pid,
            version: "0.0.0-stale".to_string(),
            started_at: chrono::Utc::now().to_rfc3339(),
            control_sock: stale_sock,
            rest: Some(RestEndpoint {
                host: "127.0.0.1".to_string(),
                port: 1, // intentionally not a real bound port
            }),
            fleet: None,
            acp_sock: None,
            task_manager_sock: None,
            database: None,
            build: None,
            commit: None,
            log_file: None,
        },
    )
    .expect("plant stale PID file");
    assert!(fx.pid_file.exists());

    let port = current_port_with_options_for_tests(
        fx.options(Duration::from_secs(5)),
        inproc_spawner(fx.spawn_count.clone(), fx.last_spawn_pid.clone()),
    )
    .await
    .expect("stale recovery should spawn a fresh daemon and return a port");

    assert_eq!(
        fx.spawn_count.load(Ordering::SeqCst),
        1,
        "stale recovery must invoke the spawner exactly once"
    );
    let pf = read_pid_file(&fx.pid_file).expect("PID file readable after respawn");
    assert_ne!(
        pf.pid, stale_pid,
        "PID file must no longer reference the dead pid"
    );
    assert_eq!(
        pf.pid,
        fx.last_spawn_pid.load(Ordering::SeqCst),
        "PID file must reflect the freshly spawned daemon"
    );
    let rest = pf.rest.expect("respawned daemon must advertise REST");
    assert_eq!(rest.port, port);
    assert_ne!(rest.port, 1, "respawn must not reuse the stale REST port");
}

/// (4) Concurrent callers: two simultaneous `current_port` calls must
/// converge on a single spawn (file-lock semantics) and both must
/// return the same port.
#[tokio::test(flavor = "multi_thread")]
async fn concurrent_callers_converge_on_single_spawn() {
    let fx = DaemonFixture::new();

    let opts_a = fx.options(Duration::from_secs(5));
    let opts_b = fx.options(Duration::from_secs(5));
    let spawner_a = inproc_spawner(fx.spawn_count.clone(), fx.last_spawn_pid.clone());
    let spawner_b = inproc_spawner(fx.spawn_count.clone(), fx.last_spawn_pid.clone());

    let (res_a, res_b) = tokio::join!(
        current_port_with_options_for_tests(opts_a, spawner_a),
        current_port_with_options_for_tests(opts_b, spawner_b),
    );

    let port_a = res_a.expect("first concurrent caller should succeed");
    let port_b = res_b.expect("second concurrent caller should succeed");

    assert_eq!(
        port_a, port_b,
        "both concurrent callers must observe the same daemon port"
    );
    assert_eq!(
        fx.spawn_count.load(Ordering::SeqCst),
        1,
        "concurrent callers must converge on exactly one spawn"
    );
}
