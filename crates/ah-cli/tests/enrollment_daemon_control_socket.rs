// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Every test in this file wires up unix-only APIs (std::os::unix,
// PermissionsExt, UnixStream, tokio::net::UnixStream); nothing here
// runs on Windows in practice, so gate the whole test target on unix
// to keep the Windows workspace build green.
#![cfg(unix)]

//! M9 verification tests for the `ah server enrollment-agent` control
//! socket protocol.
//!
//! Tests:
//! - `control_socket_reload_picks_up_new_entries`
//! - `control_socket_rejects_unauthenticated_pokes` — M9 scope: assert
//!   the socket is mode 0600 (or stricter) and owned by the daemon's
//!   UID; the full ah-enroll-admin group check lands in M11.

#![allow(clippy::disallowed_methods)] // Tests print diagnostics.

use ah_process_output::ReliableOutput;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;
use tempfile::{TempDir, tempdir};

fn ah_bin() -> PathBuf {
    PathBuf::from(assert_cmd::cargo::cargo_bin!("ah"))
}

fn socket_safe_runtime_tempdir() -> TempDir {
    // The test runner's TMPDIR can be nested deeply below `.agent-harbor`.
    // Keep Unix-domain socket fixtures under a short root so the daemon
    // exercises the control protocol instead of failing before bind(2).
    tempfile::Builder::new()
        .prefix("ah-enroll-runtime-")
        .tempdir_in("/tmp")
        .expect("create socket-safe runtime tempdir")
}

struct DaemonGuard {
    child: Child,
    pub socket: PathBuf,
    pub state_dir: PathBuf,
    log_path: PathBuf,
}

impl DaemonGuard {
    fn spawn(state_root: &Path, runtime_root: &Path) -> Self {
        let state_dir = state_root.join("agent-harbor").join("enrollment-daemon");
        std::fs::create_dir_all(&state_dir).expect("mkdir state");
        let socket = runtime_root.join("agent-harbor").join("enrollment-daemon.ctl.sock");
        std::fs::create_dir_all(socket.parent().unwrap()).expect("mkdir runtime");
        let log_path = state_root.join("daemon.log");
        let log = std::fs::File::create(&log_path).expect("create log");
        let log_err = log.try_clone().expect("clone log");

        let child = Command::new(ah_bin())
            .args([
                "server",
                "enrollment-agent",
                "--state-dir",
                state_dir.to_str().unwrap(),
                "--control-socket",
                socket.to_str().unwrap(),
                // M11: this M9 test runs as the dev user without the
                // `ah-enroll{,-admin,-client}` groups present; opt
                // into the documented dev-mode fallback so the
                // daemon still starts and the M9 0600 invariant the
                // test asserts below remains intact.
                "--dev-mode-allow-missing-groups",
            ])
            .env("XDG_STATE_HOME", state_root)
            .env("XDG_RUNTIME_DIR", runtime_root)
            .env("RUST_LOG", "info")
            .stdin(Stdio::null())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(log_err))
            .spawn()
            .expect("spawn enrollment-agent");

        // Wait for the socket to appear (daemon binds it after a small
        // amount of startup work). Bind + chmod are not visible
        // atomically, so we also wait for the daemon to accept a probe
        // round-trip — by that point the chmod has settled.
        wait_for(&socket, Duration::from_secs(10)).expect("daemon socket");
        wait_for_ready(&socket, Duration::from_secs(5)).expect("daemon ready");

        Self {
            child,
            socket,
            state_dir,
            log_path,
        }
    }

    fn registry_path(&self) -> PathBuf {
        self.state_dir.join("enrollments.toml")
    }
}

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        // Best-effort: send Shutdown verb; if that fails, kill.
        let _ = send_request(
            &self.socket,
            serde_json::json!({"verb": "shutdown"}),
            Duration::from_secs(2),
        );
        // Give it a moment to exit.
        let exit_deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < exit_deadline {
            match self.child.try_wait() {
                Ok(Some(_)) => return,
                _ => std::thread::sleep(Duration::from_millis(50)),
            }
        }
        let _ = self.child.kill();
        // Dump log on test failure aid.
        if let Ok(log) = std::fs::read_to_string(&self.log_path) {
            eprintln!("---- daemon log ----\n{log}\n---- end daemon log ----");
        }
    }
}

fn wait_for(path: &Path, dur: Duration) -> Result<(), String> {
    let deadline = Instant::now() + dur;
    while Instant::now() < deadline {
        if path.exists() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err(format!("path did not appear: {}", path.display()))
}

/// Probe the daemon with a `status` verb until it responds. This
/// covers the small window between `UnixListener::bind` (which makes
/// the socket file visible to `wait_for`) and `set_permissions(0o600)`
/// (which actually tightens the mode bits) — the daemon only enters
/// its serve loop after both steps complete, so a successful round
/// trip implies the chmod has applied.
fn wait_for_ready(socket: &Path, dur: Duration) -> Result<(), String> {
    let deadline = Instant::now() + dur;
    let mut last_err = String::new();
    while Instant::now() < deadline {
        match send_request(
            socket,
            serde_json::json!({"verb": "status"}),
            Duration::from_millis(500),
        ) {
            Ok(_) => return Ok(()),
            Err(e) => last_err = e,
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err(format!("daemon never accepted status verb: {last_err}"))
}

/// Length-prefixed JSON: 4-byte BE length + payload.
fn send_request(socket: &Path, req: Value, timeout: Duration) -> Result<Value, String> {
    use std::os::unix::net::UnixStream;
    let mut stream = UnixStream::connect(socket).map_err(|e| format!("connect: {e}"))?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|e| format!("set read timeout: {e}"))?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|e| format!("set write timeout: {e}"))?;

    let payload = serde_json::to_vec(&req).map_err(|e| format!("serialize: {e}"))?;
    let len = (payload.len() as u32).to_be_bytes();
    stream.write_all(&len).map_err(|e| format!("write len: {e}"))?;
    stream.write_all(&payload).map_err(|e| format!("write payload: {e}"))?;
    stream.flush().map_err(|e| format!("flush: {e}"))?;

    let mut resp_len = [0u8; 4];
    stream.read_exact(&mut resp_len).map_err(|e| format!("read len: {e}"))?;
    let n = u32::from_be_bytes(resp_len) as usize;
    let mut resp = vec![0u8; n];
    stream.read_exact(&mut resp).map_err(|e| format!("read payload: {e}"))?;
    serde_json::from_slice(&resp).map_err(|e| format!("parse: {e}"))
}

fn append_entry(toml_path: &Path, name: &str, url: &str) {
    let mut existing = std::fs::read_to_string(toml_path).unwrap_or_default();
    if existing.is_empty() {
        existing.push_str("version = 1\n");
    }
    existing.push_str(&format!(
        "\n[[enrollment]]\nname = \"{name}\"\nremote-server = \"{url}\"\nidentity-provider = \"spiffe\"\nstate = \"active\"\n"
    ));
    let tmp = toml_path.with_extension("toml.tmp");
    std::fs::write(&tmp, existing).expect("write tmp toml");
    std::fs::rename(&tmp, toml_path).expect("rename toml");
}

fn status_entries(socket: &Path) -> Vec<Value> {
    let resp = send_request(
        socket,
        serde_json::json!({"verb": "status"}),
        Duration::from_secs(5),
    )
    .expect("status request");
    assert_eq!(resp["kind"], "status", "unexpected status response: {resp}");
    resp["enrollments"].as_array().cloned().unwrap_or_default()
}

#[test]
fn control_socket_reload_picks_up_new_entries() {
    let xdg_state = tempdir().expect("tempdir");
    let xdg_runtime = socket_safe_runtime_tempdir();

    let daemon = DaemonGuard::spawn(xdg_state.path(), xdg_runtime.path());

    // Initial status: zero enrollments (file does not exist yet).
    let entries = status_entries(&daemon.socket);
    assert!(
        entries.is_empty(),
        "expected empty enrollments at start, got {entries:?}"
    );

    // Append first entry + reload.
    let registry = daemon.registry_path();
    append_entry(&registry, "alpha", "https://alpha.example");

    let resp = send_request(
        &daemon.socket,
        serde_json::json!({"verb": "reload"}),
        Duration::from_secs(5),
    )
    .expect("reload");
    assert_eq!(resp["kind"], "reloaded", "{resp}");
    assert_eq!(resp["added"], serde_json::json!(["alpha"]));

    // Within 1s, status should reflect the new entry. We poll because
    // reload + status are independent round-trips.
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        let entries = status_entries(&daemon.socket);
        if entries.len() == 1 && entries[0]["name"] == "alpha" {
            break;
        }
        if Instant::now() >= deadline {
            panic!("alpha did not appear within 1s; current: {entries:?}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    // Append second entry + reload; first should remain.
    append_entry(&registry, "beta", "https://beta.example");

    let resp = send_request(
        &daemon.socket,
        serde_json::json!({"verb": "reload"}),
        Duration::from_secs(5),
    )
    .expect("reload");
    assert_eq!(resp["kind"], "reloaded", "{resp}");
    assert_eq!(resp["added"], serde_json::json!(["beta"]));
    assert_eq!(resp["removed"], serde_json::json!([]));

    let entries = status_entries(&daemon.socket);
    let names: Vec<String> = entries
        .iter()
        .filter_map(|e| e["name"].as_str().map(|s| s.to_string()))
        .collect();
    assert_eq!(names, vec!["alpha".to_string(), "beta".to_string()]);
}

/// M9 scope for unauthenticated-poke rejection: the production
/// permissions are `srw-rw---- ah-enroll:ah-enroll-admin`, but M11 owns
/// the group-based check. For M9 the simpler workable rule is "the
/// socket is mode 0600 and owned by the daemon's UID". The test
/// asserts exactly that — anyone other than the daemon's UID cannot
/// even open the socket, so the verb-level check is moot.
#[test]
fn control_socket_rejects_unauthenticated_pokes() {
    let xdg_state = tempdir().expect("tempdir");
    let xdg_runtime = socket_safe_runtime_tempdir();

    let daemon = DaemonGuard::spawn(xdg_state.path(), xdg_runtime.path());

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        use std::os::unix::fs::PermissionsExt;

        let meta = std::fs::metadata(&daemon.socket).expect("stat socket");
        let mode = meta.permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o600,
            "M9 control socket must be mode 0600 (daemon-only); got 0o{:o}. \
             TODO(M11): widen to 0660 + ah-enroll-admin group ownership.",
            mode
        );

        // SAFETY: getuid is always safe.
        let my_uid = unsafe { libc::getuid() };
        assert_eq!(
            meta.uid(),
            my_uid,
            "M9 control socket must be owned by the daemon UID"
        );
    }

    // Sanity: the daemon's own UID *can* still talk to the socket; the
    // 0600 bit only blocks *other* UIDs (which we cannot impersonate in
    // a single-UID test environment without root). The kernel-enforced
    // mode bit + UID equality is the entire M9 check.
    let resp = send_request(
        &daemon.socket,
        serde_json::json!({"verb": "status"}),
        Duration::from_secs(2),
    );
    assert!(
        resp.is_ok(),
        "daemon UID should still be able to drive the socket: {resp:?}"
    );
}

/// Fleet Connect M2 defect A: `ah login status` must report BOTH owners' rows.
///
/// M2 split enrollment ownership by provenance (Executor-Enrollment.md §2.4.4):
/// the per-user daemon (`ah server start`) runs the `source = auto` rows and
/// `ah server enrollment-agent` runs the `source = operator` rows, out of one
/// `enrollments.toml`. Only the enrollment-agent answers this control socket, so
/// on a host where it runs, a status reply contains operator rows only.
///
/// §2.4.2 requires a failed automatic enrollment to be "recorded on the
/// enrollment row and surfaced by `ah login status`". Before the fix,
/// `ah login status` printed the control-socket reply verbatim whenever a
/// daemon answered, so exactly on the hosts where an enrollment-agent is
/// installed the `auto` row — and with it the recorded `last_error` that answers
/// "why is this machine not in my fleet?" — was invisible. The registry is the
/// union of both owners' rows, so status now renders that union: the responding
/// daemon's live view for the rows it owns, and the on-disk row for the rest.
///
/// The test is deliberately staged against a **real** `ah server enrollment-agent`
/// rather than a stub socket, because the premise under test — that the agent
/// reports operator rows only — is the agent's own behaviour.
#[test]
fn test_enroll_status_reports_both_owners_rows() {
    let xdg_state = tempdir().expect("tempdir");
    let xdg_runtime = socket_safe_runtime_tempdir();

    let daemon = DaemonGuard::spawn(xdg_state.path(), xdg_runtime.path());
    let registry = daemon.registry_path();

    // One row per owner in the single registry, exactly as a host running both
    // processes has it. The auto row carries the §2.4.2 diagnostic.
    const AUTO_ERROR: &str = "executor.self_enroll not granted by tenant policy";
    std::fs::write(
        &registry,
        format!(
            "version = 1\n\
             \n[[enrollment]]\n\
             name = \"ops.example.com\"\n\
             remote-server = \"https://ops.example.com\"\n\
             identity-provider = \"spiffe\"\n\
             state = \"active\"\n\
             source = \"operator\"\n\
             \n[[enrollment]]\n\
             name = \"fleet.example.com\"\n\
             remote-server = \"https://fleet.example.com\"\n\
             identity-provider = \"spiffe\"\n\
             state = \"active\"\n\
             source = \"auto\"\n\
             last-error = \"{AUTO_ERROR}\"\n"
        ),
    )
    .expect("write two-owner registry");

    let resp = send_request(
        &daemon.socket,
        serde_json::json!({"verb": "reload"}),
        Duration::from_secs(5),
    )
    .expect("reload");
    assert_eq!(resp["kind"], "reloaded", "{resp}");

    // Premise: the live daemon really does report only the operator row.
    let live_names: Vec<String> = status_entries(&daemon.socket)
        .iter()
        .filter_map(|e| e["name"].as_str().map(str::to_string))
        .collect();
    assert_eq!(
        live_names,
        vec!["ops.example.com".to_string()],
        "the enrollment-agent is supposed to own operator rows only; got {live_names:?}. \
         If this fails the test's premise has changed, not its conclusion."
    );

    let out = Command::new(ah_bin())
        .args([
            "login",
            "--state-dir",
            registry.parent().unwrap().to_str().unwrap(),
            "--control-socket",
            daemon.socket.to_str().unwrap(),
            "status",
        ])
        .env("XDG_STATE_HOME", xdg_state.path())
        .env("XDG_RUNTIME_DIR", xdg_runtime.path())
        .reliable_output()
        .expect("run ah login status");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    eprintln!("---- ah login status ----\n{stdout}\n---- stderr ----\n{stderr}\n----");
    assert!(out.status.success(), "ah login status failed: {stderr}");

    assert!(
        stdout.contains("ops.example.com"),
        "the responding daemon's own row must still be reported, got:\n{stdout}"
    );
    assert!(
        stdout.contains("fleet.example.com"),
        "the auto row is in the registry but absent from the daemon's reply; \
         `ah login status` must report both owners' rows, got:\n{stdout}"
    );
    assert!(
        stdout.contains(AUTO_ERROR),
        "§2.4.2's recorded reconciliation failure must be surfaced by \
         `ah login status` even when an enrollment-agent owns the socket, got:\n{stdout}"
    );

    // Filtering by name must reach the row its owner does not report either.
    let filtered = Command::new(ah_bin())
        .args([
            "login",
            "--state-dir",
            registry.parent().unwrap().to_str().unwrap(),
            "--control-socket",
            daemon.socket.to_str().unwrap(),
            "status",
            "fleet.example.com",
        ])
        .env("XDG_STATE_HOME", xdg_state.path())
        .env("XDG_RUNTIME_DIR", xdg_runtime.path())
        .reliable_output()
        .expect("run ah login status <name>");
    let filtered_stdout = String::from_utf8_lossy(&filtered.stdout).into_owned();
    eprintln!("---- ah login status fleet.example.com ----\n{filtered_stdout}\n----");
    assert!(
        filtered.status.success(),
        "`ah login status fleet.example.com` must not report the row as missing: {}",
        String::from_utf8_lossy(&filtered.stderr)
    );
    assert!(
        filtered_stdout.contains("fleet.example.com") && filtered_stdout.contains(AUTO_ERROR),
        "a name filter must resolve against the union too, got:\n{filtered_stdout}"
    );
    assert!(
        !filtered_stdout.contains("ops.example.com"),
        "a name filter must still exclude other rows, got:\n{filtered_stdout}"
    );
}
