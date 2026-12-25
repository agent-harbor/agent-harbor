// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The private `wezterm-mux-server` of the WezTerm tests.
//!
//! Compiled by path into every test that needs one: `ah-mux`'s unit tests
//! (`src/wezterm.rs`) and integration tests. Each brings `wezterm_command`,
//! `is_in_wezterm` and, on Unix, `basic_environment` into the scope of the module that
//! includes this file.

#![allow(clippy::disallowed_methods)]
// No includer uses every helper.
#![allow(dead_code)]

use std::process::Command;
use std::time::Duration;

use ah_process_output::ReliableOutput as _;

#[cfg(unix)]
use super::basic_environment::basic_variables;
use super::{is_in_wezterm, wezterm_command};

/// Attempt to ensure a minimum RLIMIT_NOFILE for wezterm-heavy tests.
fn ensure_fd_limit(min: u64) -> bool {
    #[cfg(unix)]
    unsafe {
        let mut limits = std::mem::zeroed::<libc::rlimit>();
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limits) != 0 {
            return false;
        }

        if limits.rlim_cur >= min {
            return true;
        }

        let target = std::cmp::min(min, limits.rlim_max);
        let new_limits = libc::rlimit {
            rlim_cur: target,
            rlim_max: limits.rlim_max,
        };

        if libc::setrlimit(libc::RLIMIT_NOFILE, &new_limits) != 0 {
            return false;
        }

        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limits) != 0 {
            return false;
        }

        limits.rlim_cur >= min
    }

    #[cfg(not(unix))]
    {
        let _ = min;
        true
    }
}

/// Prepare wezterm environment and resource limits.
///
/// On Linux, panics if the environment cannot be set up (wezterm binary
/// missing, DISPLAY not set, or fd limit too low). On other platforms,
/// returns `false` to allow graceful skipping.
pub fn ensure_wezterm_ready() -> bool {
    const MIN_NOFILE: u64 = 4096;

    if !ensure_fd_limit(MIN_NOFILE) {
        #[cfg(target_os = "linux")]
        panic!(
            "Unable to raise RLIMIT_NOFILE to at least {MIN_NOFILE}. \
             WezTerm requires sufficient file descriptors."
        );
        #[cfg(not(target_os = "linux"))]
        {
            eprintln!(
                "Skipping wezterm test: unable to raise RLIMIT_NOFILE to at least {MIN_NOFILE}"
            );
            return false;
        }
    }

    if let Err(err) = setup_test_wezterm() {
        #[cfg(target_os = "linux")]
        panic!(
            "WezTerm test setup failed on Linux: {err}. \
             Ensure wezterm is installed and DISPLAY is set \
             (tests run under Xvfb via just test-rust)."
        );
        #[cfg(not(target_os = "linux"))]
        {
            eprintln!("Skipping wezterm test: {err}");
            return false;
        }
    }

    true
}

/// Per-process state guarding the private wezterm-mux-server we spawn for
/// the `host-interactive-e2e` test group. Each nextest test is its own
/// process invocation, so a per-process server is per-test isolation.
static TEST_WEZTERM_GUARD: std::sync::Mutex<Option<TestWezTermGuard>> = std::sync::Mutex::new(None);
static TEST_WEZTERM_ATEXIT: std::sync::Once = std::sync::Once::new();

/// Owns the spawned `wezterm-mux-server` child and its socket path.  Drop
/// kills the child by PID and removes the socket so panicking tests do not
/// leak daemons.  We do NOT global `pkill -f wezterm-mux-server` — that
/// would also tear down the user's own server and any parallel test's
/// server.
pub struct TestWezTermGuard {
    pub child: Option<std::process::Child>,
    pub socket_path: String,
    pub socket_dir: Option<String>,
}

impl Drop for TestWezTermGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while std::time::Instant::now() < deadline {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) => std::thread::sleep(Duration::from_millis(25)),
                    Err(_) => break,
                }
            }
        }
        let _ = std::fs::remove_file(&self.socket_path);
        if let Some(dir) = self.socket_dir.take() {
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

extern "C" fn cleanup_test_wezterm_at_exit() {
    let _ = std::panic::catch_unwind(|| {
        if let Ok(mut guard_slot) = TEST_WEZTERM_GUARD.lock() {
            let _ = guard_slot.take();
        }
    });
}

fn register_test_wezterm_atexit() {
    TEST_WEZTERM_ATEXIT.call_once(|| unsafe {
        libc::atexit(cleanup_test_wezterm_at_exit);
    });
}

fn test_wezterm_socket_dir() -> String {
    // Prefer the harness's per-run temp root: it is chosen to keep AF_UNIX
    // paths under the 108-byte limit, whereas `<worktree>/target/...` is
    // as long as the checkout path (a persistent CI runner's checkout
    // alone is 60 bytes, which put `srv.sock` past the limit).
    if let Ok(root) = std::env::var("AH_TEST_TMPDIR") {
        return std::path::PathBuf::from(root)
            .join("wezterm")
            .join(format!("wt-{}", std::process::id()))
            .to_string_lossy()
            .into_owned();
    }
    if let Ok(root) = std::env::var("AH_TEST_WORKTREE_ROOT") {
        return std::path::PathBuf::from(root)
            .join("target")
            .join("test-runtime")
            .join("wezterm")
            .join(format!("wt-{}", std::process::id()))
            .to_string_lossy()
            .into_owned();
    }

    format!("/tmp/wt-{}", std::process::id())
}

/// Prepare a WezTerm environment for integration tests: the WezTerm pane the
/// tests run in, if they do, else the private server of
/// [`start_private_wezterm`].
fn setup_test_wezterm() -> Result<(), anyhow::Error> {
    // If we're actually inside a WezTerm pane, don't touch anything.
    if is_in_wezterm() {
        return Ok(());
    }
    start_private_wezterm()
}

/// Start (or reuse) this test process's own `wezterm-mux-server` and point
/// every WezTerm variable of the process at it.
///
/// The server listens on a process-local Unix socket under
/// `/tmp/wt-<pid>/srv.sock`. The socket path is exported as
/// `WEZTERM_UNIX_SOCKET` (and our own `WEZTERM_TEST_UNIX_SOCKET`) so every
/// subsequent `wezterm cli` call, and therefore every multiplexer test,
/// speaks to the private daemon instead of the user's running mux-server.
/// `WEZTERM_PANE` is the server's first pane.
///
/// On panic the [`TestWezTermGuard`] held in `TEST_WEZTERM_GUARD` runs
/// during process unwind / atexit and kills the child by PID.
pub fn start_private_wezterm() -> Result<(), anyhow::Error> {
    // Ensure wezterm binary exists.
    let version = Command::new("wezterm")
        .arg("--version")
        .reliable_output()
        .map_err(|e| anyhow::anyhow!("wezterm not available in PATH: {e}"))?;
    anyhow::ensure!(
        version.status.success(),
        "wezterm --version failed: {}",
        version.status
    );

    let mut guard_slot = TEST_WEZTERM_GUARD
        .lock()
        .map_err(|e| anyhow::anyhow!("test-wezterm guard poisoned: {e}"))?;

    // The per-process socket is exported BEFORE any `wezterm cli` call, so
    // all of them target our private daemon.
    if let Some(guard) = guard_slot.as_ref() {
        export_server_environment(&guard.socket_path, guard.socket_dir.as_deref());
    } else {
        // wezterm-mux-server refuses to bind under any directory that is
        // group/world-writable.  `/tmp` is 1777 on most systems and trips
        // that check, so put the socket inside a per-process 0o700 dir.
        register_test_wezterm_atexit();

        let socket_dir = test_wezterm_socket_dir();
        let _ = std::fs::remove_dir_all(&socket_dir);
        std::fs::create_dir_all(&socket_dir)
            .map_err(|e| anyhow::anyhow!("create wezterm socket dir {socket_dir}: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&socket_dir, std::fs::Permissions::from_mode(0o700))
                .map_err(|e| anyhow::anyhow!("chmod 700 {socket_dir}: {e}"))?;
        }
        let socket_path = format!("{socket_dir}/srv.sock");
        export_server_environment(&socket_path, Some(&socket_dir));

        match spawn_ready_server(&socket_path) {
            Ok(child) => {
                *guard_slot = Some(TestWezTermGuard {
                    child: Some(child),
                    socket_path,
                    socket_dir: Some(socket_dir),
                });
            }
            Err(err) => {
                let _ = std::fs::remove_dir_all(&socket_dir);
                return Err(err);
            }
        }
    }
    drop(guard_slot);

    export_first_pane();
    Ok(())
}

/// Export both the upstream env var (consumed by `wezterm cli` and
/// `wezterm-mux-server`) and our test-specific overrides that
/// `resolve_wezterm_socket_path()` checks first.
fn export_server_environment(socket_path: &str, runtime_dir: Option<&str>) {
    unsafe {
        std::env::set_var("WEZTERM_UNIX_SOCKET", socket_path);
        std::env::set_var("WEZTERM_TEST_UNIX_SOCKET", socket_path);
        if let Some(runtime_dir) = runtime_dir {
            std::env::set_var("WEZTERM_TEST_RUNTIME_DIR", runtime_dir);
        }
    }
}

/// Set `WEZTERM_PANE` to the server's first pane, as if the test ran in it.
fn export_first_pane() {
    let pane_id = wezterm_command()
        .args(["cli", "list", "--format", "json"])
        .reliable_output()
        .ok()
        .and_then(|output| {
            if output.status.success() {
                let json: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
                json.as_array()?.first()?.get("pane_id")?.as_u64().map(|id| id.to_string())
            } else {
                None
            }
        })
        .unwrap_or_else(|| "0".to_string());
    unsafe {
        std::env::set_var("WEZTERM_PANE", &pane_id);
    }
}

/// Spawn a mux server bound to `socket_path` and wait until it answers.
///
/// We intentionally do NOT use `--daemonize` because the daemon double-fork
/// would detach the PID we need to kill on Drop.  The child runs for the
/// lifetime of the test process; nextest tears it down via the Drop guard,
/// panic or success.
fn spawn_ready_server(socket_path: &str) -> Result<std::process::Child, anyhow::Error> {
    let unix_domain =
        format!("unix_domains = {{ {{ name = 't', socket_path = '{socket_path}' }} }}");
    let log_path = private_runtime_test_log_path("test_mux_server");
    let log = std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&log_path)
        .map_err(|e| anyhow::anyhow!("create wezterm mux log {}: {e}", log_path.display()))?;
    eprintln!("WezTerm test mux log: {}", log_path.display());
    let mut spawn_cmd = Command::new("wezterm-mux-server");
    // A pane that the server starts by itself, as the first one, inherits what
    // the server does. One from `wezterm cli split-pane` inherits what that
    // client does.
    #[cfg(unix)]
    spawn_cmd.env_clear().envs(basic_variables());
    // The server's singleton pid lock lives under `$XDG_RUNTIME_DIR`, so it
    // gets the private runtime directory, not the user's. Its own panes
    // inherit an empty home, so no test runs the user's shell setup or prompt.
    if let Some(runtime_dir) = std::env::var_os("WEZTERM_TEST_RUNTIME_DIR") {
        let home = std::path::Path::new(&runtime_dir).join("home");
        std::fs::create_dir_all(&home)
            .map_err(|e| anyhow::anyhow!("create {}: {e}", home.display()))?;
        spawn_cmd.env("XDG_RUNTIME_DIR", &runtime_dir).env("HOME", &home);
    }
    spawn_cmd
        .env("WEZTERM_UNIX_SOCKET", socket_path)
        .env("SHELL", "/bin/sh")
        .arg("--config")
        .arg(&unix_domain)
        .arg("--config")
        .arg("default_prog = { '/bin/sh' }")
        .stdout(
            log.try_clone().map_err(|e| {
                anyhow::anyhow!("clone wezterm mux log {}: {e}", log_path.display())
            })?,
        )
        .stderr(log);
    let mut child = spawn_cmd.spawn().map_err(|e| {
        anyhow::anyhow!(
            "failed to spawn wezterm-mux-server: {e}; log={}",
            log_path.display()
        )
    })?;

    // Wait for the socket to become responsive.  Bound deadline keeps
    // a misconfigured environment from hanging the test indefinitely.
    // 30 s gives the `wezterm-mux-server` headroom under the
    // workspace-wide `just test-rust` parallel-compile load (the
    // daemon is competing with hundreds of cargo+linker processes
    // for CPU and the prior 10 s window left no margin).
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    let mut exit_status = None;
    while std::time::Instant::now() < deadline {
        if let Some(status) = child
            .try_wait()
            .map_err(|e| anyhow::anyhow!("query wezterm-mux-server status: {e}"))?
        {
            exit_status = Some(status);
            break;
        }
        if std::path::Path::new(socket_path).exists() {
            let probe =
                wezterm_command().args(["cli", "--prefer-mux", "list"]).reliable_output().ok();
            if probe.is_some_and(|o| o.status.success()) {
                return Ok(child);
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    // Tear down the half-started child so we don't leak it.
    drop(TestWezTermGuard {
        child: Some(child),
        socket_path: socket_path.to_string(),
        socket_dir: None,
    });
    Err(anyhow::anyhow!(
        "wezterm-mux-server did not become ready on {} within 30s; status={:?}; log={} ({} bytes)",
        socket_path,
        exit_status,
        log_path.display(),
        std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or_default(),
    ))
}

pub fn private_runtime_test_log_path(test_name: &str) -> std::path::PathBuf {
    let root = std::env::var_os("AH_TEST_WORKTREE_ROOT")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    let log_dir = root.join("target").join("test-logs").join("ah-mux").join("wezterm");
    std::fs::create_dir_all(&log_dir)
        .unwrap_or_else(|err| panic!("failed to create {}: {err}", log_dir.display()));
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock should follow Unix epoch")
        .as_nanos();
    log_dir.join(format!("{test_name}-{}-{nonce}.log", std::process::id()))
}
