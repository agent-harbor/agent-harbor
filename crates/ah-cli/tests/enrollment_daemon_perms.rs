// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Every test in this file wires up unix-only APIs (std::os::unix,
// PermissionsExt, UnixStream, tokio::net::UnixStream); nothing here
// runs on Windows in practice, so gate the whole test target on unix
// to keep the Windows workspace build green.
#![cfg(unix)]

//! M11 verification tests for the `ah server enrollment-agent`
//! group-based access control story (Executor-Enrollment.md §2.3.1).
//!
//! ## Platform gate
//!
//! The four integration tests below are `#[cfg(target_os = "linux")]`
//! gated for two reasons:
//!
//! 1. `setresuid` / `setresgid` are Linux-specific. macOS exposes
//!    `seteuid` only and the dscl-backed group database has different
//!    semantics — see the M11 §"Outstanding Tasks" note for the
//!    macOS launchd plist work that will fill this gap.
//! 2. The §2.3.1 chmod/chown invariants we assert depend on real
//!    Unix group GIDs; macOS dev hosts typically lack
//!    `ah-enroll{,-admin,-client}` entirely and creating them
//!    requires interactive `dscl` from an admin account.
//!
//! The fifth test (`apply_state_dir_perms_records_each_target_path`)
//! is *not* platform-gated: it uses the [`RecordingPermBackend`] to
//! verify the call sequence the daemon would issue at startup,
//! without invoking any real syscalls. macOS dev hosts run that one
//! locally so the implementation isn't validated only on CI.
//!
//! ## CI / runner requirements
//!
//! On Linux CI the runner must be root (or carry `CAP_SETUID`,
//! `CAP_CHOWN`, and `CAP_DAC_OVERRIDE`) because the integration tests:
//!
//! - call `groupadd` to create `ah-enroll{,-admin,-client}` if absent,
//! - call `useradd` to create the `ah-enroll` service user if absent,
//! - `setresuid` / `setresgid` to impersonate admin / client / daemon
//!   identities,
//! - `chown` test files to the daemon UID before running the read
//!   negative assertions.
//!
//! When the runner is *not* root the integration tests print a
//! documented "SKIP" line and exit success (the §2.3.1 invariants
//! cannot be exercised without privilege, and we'd rather emit a
//! documented skip than a false pass).

#![allow(clippy::disallowed_methods)] // tests print diagnostics

// The four integration tests below are `#[cfg(target_os = "linux")]`
// because they rely on `setresuid` / `setresgid` and real Unix groups
// (see the module-level doc comment). The single unit-style test at
// the bottom of the file runs on every Unix host so macOS dev hosts
// get local confidence without needing root.
#[cfg(target_os = "linux")]
use std::io::Read;
#[cfg(target_os = "linux")]
use std::io::Write;
#[cfg(target_os = "linux")]
use std::os::unix::fs::{MetadataExt, PermissionsExt};
#[cfg(target_os = "linux")]
use std::os::unix::net::UnixStream;
#[cfg(target_os = "linux")]
use std::path::Path;
use std::path::PathBuf;
#[cfg(target_os = "linux")]
use std::process::{Command, Stdio};
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use nix::unistd::{Gid, Group, Uid, User};
use tempfile::tempdir;

use ah_cli::server::enrollment_agent::apply_state_dir_perms_with;
#[cfg(target_os = "linux")]
use ah_cli::server::enrollment_agent::ensure_per_enrollment_dir;
use ah_cli::server::perm_setup::{GroupIds, RecordingPermBackend};

#[cfg(target_os = "linux")]
const GROUP_DAEMON: &str = "ah-enroll";
#[cfg(target_os = "linux")]
const GROUP_ADMIN: &str = "ah-enroll-admin";
#[cfg(target_os = "linux")]
const GROUP_CLIENT: &str = "ah-enroll-client";

// ---------------------------------------------------------------------
// Bootstrap helpers — create groups + service user if root, otherwise
// skip.
// ---------------------------------------------------------------------

#[cfg(target_os = "linux")]
fn is_root() -> bool {
    Uid::effective().is_root()
}

#[cfg(target_os = "linux")]
fn ensure_group(name: &str) {
    if Group::from_name(name).ok().flatten().is_some() {
        return;
    }
    let status = Command::new("groupadd").arg("-r").arg(name).status().expect("invoke groupadd");
    assert!(status.success(), "groupadd {name} failed: {status:?}");
}

#[cfg(target_os = "linux")]
fn ensure_user(name: &str, primary_group: &str) {
    if User::from_name(name).ok().flatten().is_some() {
        return;
    }
    let status = Command::new("useradd")
        .args(["-r", "-g", primary_group, "-M", "-s", "/sbin/nologin", name])
        .status()
        .expect("invoke useradd");
    assert!(status.success(), "useradd {name} failed: {status:?}");
}

#[cfg(target_os = "linux")]
fn lookup_groups() -> GroupIds {
    GroupIds::resolve_from_system().expect("groups must exist after bootstrap")
}

#[cfg(target_os = "linux")]
fn lookup_user_uid(name: &str) -> u32 {
    User::from_name(name).expect("user lookup").expect("user exists").uid.as_raw()
}

/// Bring the three groups + the daemon user into existence. Skips the
/// test cleanly when the runner is not root (no privilege to do so).
#[cfg(target_os = "linux")]
fn bootstrap_or_skip() -> Option<(GroupIds, u32 /* ah-enroll UID */)> {
    if !is_root() {
        eprintln!(
            "SKIP: enrollment_daemon_perms requires root to create \
             test groups + impersonate UIDs. See the module doc \
             comment for the CI requirement."
        );
        return None;
    }
    ensure_group(GROUP_DAEMON);
    ensure_group(GROUP_ADMIN);
    ensure_group(GROUP_CLIENT);
    ensure_user(GROUP_DAEMON, GROUP_DAEMON);
    let groups = lookup_groups();
    let uid = lookup_user_uid(GROUP_DAEMON);
    Some((groups, uid))
}

// ---------------------------------------------------------------------
// Impersonation helpers — fork+setresuid/setresgid so the assertions
// run under a different identity without leaking it back to the test
// process.
// ---------------------------------------------------------------------

/// Run `f` in a child process under (`uid`, primary `gid`, supplementary
/// `gids`). Returns the child's exit status. Panics in the parent if
/// the fork itself fails.
#[cfg(target_os = "linux")]
fn run_as<F>(uid: u32, gid: u32, supplementary: &[u32], f: F) -> std::process::ExitStatus
where
    F: FnOnce() + Send + 'static,
{
    use nix::sys::wait::{WaitStatus, waitpid};
    use nix::unistd::{ForkResult, fork, setgroups, setresgid, setresuid};

    // SAFETY: fork is safe to call from a single-threaded process.
    // Cargo's test harness *is* multi-threaded, so we serialize via
    // `--test-threads=1` upstream. Each individual test runs a child
    // that does the impersonation; the parent only waits.
    match unsafe { fork() }.expect("fork") {
        ForkResult::Parent { child } => {
            let status = waitpid(child, None).expect("waitpid");
            match status {
                WaitStatus::Exited(_, code) => {
                    // Synthesize an ExitStatus from the raw code.
                    use std::os::unix::process::ExitStatusExt;
                    std::process::ExitStatus::from_raw(code << 8)
                }
                WaitStatus::Signaled(_, sig, _) => {
                    use std::os::unix::process::ExitStatusExt;
                    std::process::ExitStatus::from_raw(sig as i32)
                }
                other => panic!("unexpected wait status: {other:?}"),
            }
        }
        ForkResult::Child => {
            // Order matters: groups before uid because setresuid drops
            // CAP_SETGID on Linux.
            let supp: Vec<Gid> = supplementary.iter().copied().map(Gid::from_raw).collect();
            setgroups(&supp).expect("setgroups");
            let gid_t = Gid::from_raw(gid);
            setresgid(gid_t, gid_t, gid_t).expect("setresgid");
            let uid_t = Uid::from_raw(uid);
            setresuid(uid_t, uid_t, uid_t).expect("setresuid");

            // Run the closure; convert panics into exit code 101 so
            // the parent sees them.
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
            match result {
                Ok(()) => std::process::exit(0),
                Err(_) => std::process::exit(101),
            }
        }
    }
}

// ---------------------------------------------------------------------
// Daemon spawn / socket-probe helpers.
// ---------------------------------------------------------------------

#[cfg(target_os = "linux")]
fn ah_bin() -> PathBuf {
    PathBuf::from(assert_cmd::cargo::cargo_bin!("ah"))
}

#[cfg(target_os = "linux")]
struct DaemonGuard {
    child: std::process::Child,
    socket: PathBuf,
    router_socket: PathBuf,
    state_dir: PathBuf,
}

#[cfg(target_os = "linux")]
impl DaemonGuard {
    /// Spawn the daemon as `ah-enroll` UID/GID with both admin+client
    /// groups as supplementary so the bind syscalls have permission
    /// to set the right group ownership on the sockets.
    fn spawn(state_root: &Path, runtime_root: &Path, daemon_uid: u32, groups: &GroupIds) -> Self {
        let state_dir = state_root.join("agent-harbor").join("enrollment-daemon");
        std::fs::create_dir_all(&state_dir).expect("mkdir state");
        // Allow the daemon to write its state files.
        std::os::unix::fs::chown(&state_dir, Some(daemon_uid), Some(groups.daemon))
            .expect("chown state dir");

        let runtime_subdir = runtime_root.join("agent-harbor");
        std::fs::create_dir_all(&runtime_subdir).expect("mkdir runtime");
        std::os::unix::fs::chown(&runtime_subdir, Some(daemon_uid), Some(groups.daemon))
            .expect("chown runtime dir");

        let socket = runtime_subdir.join("enrollment-daemon.ctl.sock");
        let router_socket = runtime_subdir.join("enrollment-router.sock");

        use std::os::unix::process::CommandExt;
        let supplementary = [groups.admin, groups.client];

        let mut cmd = Command::new(ah_bin());
        cmd.args([
            "server",
            "enrollment-agent",
            "--state-dir",
            state_dir.to_str().unwrap(),
            "--control-socket",
            socket.to_str().unwrap(),
        ])
        .env("XDG_STATE_HOME", state_root)
        .env("XDG_RUNTIME_DIR", runtime_root)
        .env("RUST_LOG", "info")
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());

        // The daemon's own UID/GID setup. Note: when the test runs as
        // root we drop into ah-enroll here; if not root the test
        // already skipped above.
        let daemon_gid = groups.daemon;
        unsafe {
            cmd.pre_exec(move || {
                let supp: Vec<libc::gid_t> = supplementary.to_vec();
                if libc::setgroups(supp.len() as _, supp.as_ptr()) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::setresgid(daemon_gid, daemon_gid, daemon_gid) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::setresuid(daemon_uid, daemon_uid, daemon_uid) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }

        let child = cmd.spawn().expect("spawn enrollment-agent");

        wait_for(&socket, Duration::from_secs(10)).expect("daemon socket appears");
        wait_for(&router_socket, Duration::from_secs(5)).expect("router socket appears");

        Self {
            child,
            socket,
            router_socket,
            state_dir,
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for DaemonGuard {
    fn drop(&mut self) {
        let _ = send_request(&self.socket, serde_json::json!({"verb": "shutdown"}));
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            match self.child.try_wait() {
                Ok(Some(_)) => return,
                _ => std::thread::sleep(Duration::from_millis(50)),
            }
        }
        let _ = self.child.kill();
    }
}

#[cfg(target_os = "linux")]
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

#[cfg(target_os = "linux")]
fn send_request(socket: &Path, req: serde_json::Value) -> Result<serde_json::Value, String> {
    let mut stream = UnixStream::connect(socket).map_err(|e| format!("connect: {e}"))?;
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .map_err(|e| format!("set read timeout: {e}"))?;
    stream
        .set_write_timeout(Some(Duration::from_secs(2)))
        .map_err(|e| format!("set write timeout: {e}"))?;
    let payload = serde_json::to_vec(&req).map_err(|e| format!("serialize: {e}"))?;
    let len = (payload.len() as u32).to_be_bytes();
    stream.write_all(&len).map_err(|e| format!("write len: {e}"))?;
    stream.write_all(&payload).map_err(|e| format!("write payload: {e}"))?;
    let mut resp_len = [0u8; 4];
    stream.read_exact(&mut resp_len).map_err(|e| format!("read len: {e}"))?;
    let n = u32::from_be_bytes(resp_len) as usize;
    let mut resp = vec![0u8; n];
    stream.read_exact(&mut resp).map_err(|e| format!("read payload: {e}"))?;
    serde_json::from_slice(&resp).map_err(|e| format!("parse: {e}"))
}

#[cfg(target_os = "linux")]
fn send_router_request(
    socket: &Path,
    enrollment: Option<&str>,
) -> Result<serde_json::Value, String> {
    let req = match enrollment {
        Some(name) => serde_json::json!({"enrollment": name, "frame_count": 1}),
        None => serde_json::json!({"frame_count": 1}),
    };
    send_request(socket, req)
}

// ---------------------------------------------------------------------
// Test 1: control_socket_perms_match_spec
// ---------------------------------------------------------------------

#[cfg(target_os = "linux")]
#[test]
fn control_socket_perms_match_spec() {
    let Some((groups, daemon_uid)) = bootstrap_or_skip() else {
        return;
    };

    let state_root = tempdir().expect("tempdir");
    let runtime_root = tempdir().expect("tempdir");

    let daemon = DaemonGuard::spawn(state_root.path(), runtime_root.path(), daemon_uid, &groups);

    // Control socket: srw-rw---- ah-enroll:ah-enroll-admin.
    let meta = std::fs::metadata(&daemon.socket).expect("stat ctl sock");
    let mode = meta.permissions().mode() & 0o777;
    assert_eq!(
        mode, 0o660,
        "control socket mode must be 0o660 (srw-rw----), got {mode:o}"
    );
    assert_eq!(meta.uid(), daemon_uid, "control socket owner UID");
    assert_eq!(meta.gid(), groups.admin, "control socket group GID");

    // Router socket: srw-rw---- ah-enroll:ah-enroll-client.
    let meta = std::fs::metadata(&daemon.router_socket).expect("stat router sock");
    let mode = meta.permissions().mode() & 0o777;
    assert_eq!(
        mode, 0o660,
        "router socket mode must be 0o660 (srw-rw----), got {mode:o}"
    );
    assert_eq!(meta.uid(), daemon_uid, "router socket owner UID");
    assert_eq!(meta.gid(), groups.client, "router socket group GID");

    // State dir exists.
    assert!(daemon.state_dir.exists(), "state dir present");
}

// ---------------------------------------------------------------------
// Test 2: admin_group_member_can_poke_control_socket
// ---------------------------------------------------------------------

#[cfg(target_os = "linux")]
#[test]
fn admin_group_member_can_poke_control_socket() {
    let Some((groups, daemon_uid)) = bootstrap_or_skip() else {
        return;
    };

    let state_root = tempdir().expect("tempdir");
    let runtime_root = tempdir().expect("tempdir");

    let daemon = DaemonGuard::spawn(state_root.path(), runtime_root.path(), daemon_uid, &groups);

    // Pick an "admin-only" identity: a fresh nobody-style UID with
    // ah-enroll-admin as its supplementary group. We use 65530 (a
    // typical "nobody"-adjacent reserved UID) for portability; if it
    // collides with a real account that's fine — we only need a UID
    // that is not the daemon's.
    let test_uid = 65530;
    let ctl_sock = daemon.socket.clone();
    let router_sock = daemon.router_socket.clone();

    let status = run_as(test_uid, groups.admin, &[groups.admin], move || {
        // Admin can talk to ctl.sock.
        let resp = send_request(&ctl_sock, serde_json::json!({"verb": "status"}))
            .expect("admin should reach control socket");
        assert_eq!(resp["kind"], "status", "{resp}");

        // Admin must NOT be able to connect to the router (client-only)
        // socket — kernel-enforced via group bits.
        let err = UnixStream::connect(&router_sock).err();
        assert!(
            err.is_some(),
            "admin-only UID must NOT connect to router socket"
        );
        let kind = err.unwrap().kind();
        assert_eq!(
            kind,
            std::io::ErrorKind::PermissionDenied,
            "expected EACCES connecting to router as admin-only; got {kind:?}"
        );
    });
    assert!(status.success(), "admin assertions failed: {status:?}");
}

// ---------------------------------------------------------------------
// Test 3: client_group_member_can_post_ahr_records
// ---------------------------------------------------------------------

#[cfg(target_os = "linux")]
#[test]
fn client_group_member_can_post_ahr_records() {
    let Some((groups, daemon_uid)) = bootstrap_or_skip() else {
        return;
    };

    let state_root = tempdir().expect("tempdir");
    let runtime_root = tempdir().expect("tempdir");

    let daemon = DaemonGuard::spawn(state_root.path(), runtime_root.path(), daemon_uid, &groups);

    let test_uid = 65531;
    let ctl_sock = daemon.socket.clone();
    let router_sock = daemon.router_socket.clone();

    let status = run_as(test_uid, groups.client, &[groups.client], move || {
        // Client can hit the router socket — response will be
        // `NoDefault` because no enrollments are registered, but the
        // connect itself succeeds and the daemon returns a wire-level
        // reply (that's the verb-level success the spec asks for).
        let resp = send_router_request(&router_sock, Some("alpha"))
            .expect("client should reach router socket");
        // Either `unknown` (alpha not registered) or `no_default` is
        // an acceptable success outcome — the assertion is the
        // round-trip completed without EACCES.
        let result = resp["result"].as_str().unwrap_or_default();
        assert!(
            ["routed", "unknown", "no_default"].contains(&result),
            "unexpected router response: {resp}"
        );

        // Client must NOT be able to connect to the control socket
        // — that's admin-only.
        let err = UnixStream::connect(&ctl_sock).err();
        assert!(
            err.is_some(),
            "client-only UID must NOT connect to control socket"
        );
        let kind = err.unwrap().kind();
        assert_eq!(
            kind,
            std::io::ErrorKind::PermissionDenied,
            "expected EACCES connecting to control as client-only; got {kind:?}"
        );
    });
    assert!(status.success(), "client assertions failed: {status:?}");
}

// ---------------------------------------------------------------------
// Test 4: daemon_user_only_can_read_identity_materials
// ---------------------------------------------------------------------

#[cfg(target_os = "linux")]
#[test]
fn daemon_user_only_can_read_identity_materials() {
    let Some((groups, daemon_uid)) = bootstrap_or_skip() else {
        return;
    };

    let state_root = tempdir().expect("tempdir");
    let state_dir = state_root.path().join("agent-harbor/enrollment-daemon");
    std::fs::create_dir_all(&state_dir).unwrap();
    std::os::unix::fs::chown(&state_dir, Some(daemon_uid), Some(groups.daemon)).unwrap();

    let per_dir = state_dir.join("prod");
    std::fs::create_dir_all(&per_dir).unwrap();
    let key_path = per_dir.join("identity.key");
    std::fs::write(&key_path, b"PRIVATE KEY MATERIAL\n").unwrap();

    // Apply M11 perms via the production helper. We can't call
    // `ensure_per_enrollment_dir` directly from outside the crate
    // because it needs the LiveFsBackend; we use the recording
    // backend just to type-check the call sequence, then perform the
    // real chown/chmod inline so the test's negative-read assertion
    // is meaningful.
    let recorder = RecordingPermBackend::new();
    ensure_per_enrollment_dir(&recorder, &per_dir, &groups).unwrap();
    let calls = recorder.calls();
    assert!(
        calls
            .iter()
            .any(|(p, spec)| p == &per_dir && spec.mode == 0o700 && spec.gid == groups.daemon),
        "ensure_per_enrollment_dir must record (dir, 0700, daemon-gid); got {calls:?}"
    );
    assert!(
        calls
            .iter()
            .any(|(p, spec)| p == &key_path && spec.mode == 0o600 && spec.gid == groups.daemon),
        "ensure_per_enrollment_dir must record (identity.key, 0600, daemon-gid); got {calls:?}"
    );

    // Now apply the perms for real so the negative test is enforced
    // by the kernel.
    std::fs::set_permissions(&per_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::os::unix::fs::chown(&per_dir, Some(daemon_uid), Some(groups.daemon)).unwrap();
    std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::os::unix::fs::chown(&key_path, Some(daemon_uid), Some(groups.daemon)).unwrap();

    // Try to read as a UID in ah-enroll-admin only (no read should be
    // possible because the file is mode 0600 + owner-only).
    let key_path_for_child = key_path.clone();
    let status = run_as(65532, groups.admin, &[groups.admin], move || {
        let err = std::fs::File::open(&key_path_for_child).err();
        assert!(
            err.is_some(),
            "admin-group UID must NOT be able to read identity.key"
        );
        let kind = err.unwrap().kind();
        assert_eq!(
            kind,
            std::io::ErrorKind::PermissionDenied,
            "expected EACCES reading identity.key as admin; got {kind:?}"
        );
    });
    assert!(
        status.success(),
        "negative read assertion failed: {status:?}"
    );

    // Daemon UID must still be able to read.
    let key_path_for_child = key_path.clone();
    let daemon_gid = groups.daemon;
    let status = run_as(daemon_uid, daemon_gid, &[daemon_gid], move || {
        let mut contents = String::new();
        std::fs::File::open(&key_path_for_child)
            .expect("daemon UID can open identity.key")
            .read_to_string(&mut contents)
            .expect("read");
        assert!(contents.contains("PRIVATE KEY MATERIAL"));
    });
    assert!(
        status.success(),
        "positive read assertion failed: {status:?}"
    );
}

// ---------------------------------------------------------------------
// Test 5 (unit-style): apply_state_dir_perms records the right plan.
//
// This runs unconditionally — it doesn't need root, real groups, or
// UID-drop semantics. It complements the four integration tests by
// pinning the *logical* call sequence the daemon issues at startup,
// which is the only piece of M11 we can verify on a macOS dev box.
// ---------------------------------------------------------------------

#[test]
fn apply_state_dir_perms_records_each_target_path() {
    use ah_cli::enroll::paths::EnrollmentPaths;
    use ah_enroll_config::{EnrollmentEntry, EnrollmentRegistry};

    let dir = tempdir().expect("tempdir");
    let state_dir = dir.path().join("state");
    let socket = dir.path().join("ctl.sock");
    std::fs::create_dir_all(&state_dir).unwrap();
    // Make `enrollments.toml` exist so the helper visits it.
    let toml_path = state_dir.join("enrollments.toml");
    std::fs::write(&toml_path, "version = 1\n").unwrap();

    let paths = EnrollmentPaths::resolve(Some(&state_dir), Some(&socket)).unwrap();
    let mut registry = EnrollmentRegistry::default();
    registry.upsert(EnrollmentEntry::new("alpha", "https://a.example"));
    registry.upsert(EnrollmentEntry::new("beta", "https://b.example"));

    let backend = RecordingPermBackend::new();
    let groups = GroupIds {
        daemon: 1500,
        admin: 1501,
        client: 1502,
    };
    apply_state_dir_perms_with(&backend, &paths, &registry, &groups).unwrap();

    let calls = backend.calls();
    let by_path: std::collections::HashMap<PathBuf, (u32, u32)> =
        calls.iter().map(|(p, spec)| (p.clone(), (spec.mode, spec.gid))).collect();

    assert_eq!(by_path.get(&toml_path), Some(&(0o640, 1501)));
    assert_eq!(
        by_path.get(&paths.per_enrollment_dir("alpha")),
        Some(&(0o700, 1500))
    );
    assert_eq!(
        by_path.get(&paths.per_enrollment_dir("beta")),
        Some(&(0o700, 1500))
    );
}
