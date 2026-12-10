// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// This whole file exercises the unix-socket broker + PATH shim, which is
// only compiled on unix targets in `lib.rs`. Gate the file so a Windows
// build (release-workflow's `x86_64-pc-windows-msvc` job) does not try to
// name types that are not present in the crate there.
#![cfg(unix)]

//! End-to-end tests for the M1 PATH-shim broker.
//!
//! These exercise the full round-trip — shim `sudo` script → `ah-sudo-broker
//! client` → Unix socket (real `SCM_RIGHTS` FD passing) → policy engine → fake
//! `sudo` → target command → exit status — with NO real privilege.
//!
//! The "real sudo" is injected via `AH_SUDO_REAL_SUDO`, pointed at a fake
//! `sudo` shell script that simply `exec`s its non-flag arguments (ignoring
//! `-n`/`-v`/`-k`/`-u`/`--`). This means `sudo -v` (arming) and `sudo -n -v`
//! (keepalive) succeed trivially, and `sudo -n -- echo hello` runs `echo
//! hello`.

use ah_process_output::ReliableOutput;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use ah_sudo_broker::{
    ApprovalDecider, ApprovalOutcome, AuditDecision, AuditLog, Broker, BrokerConfig, BrokerContext,
    Decision, Gate, Keepalive, MockDecider, PolicyScope, Shim, UserStore, refresh_sudo,
    request_sudo,
};

/// Serializes tests that mutate the process-global `AH_SUDO_REAL_SUDO` env var
/// (the broker's in-process `sudo -v`/keepalive read it). Integration tests in
/// one file share a process, so parallel env mutation would race.
static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Absolute path to the built `ah-sudo-broker` binary under test.
fn broker_bin() -> PathBuf {
    // CARGO_BIN_EXE_<name> is set by cargo for integration tests.
    PathBuf::from(env!("CARGO_BIN_EXE_ah-sudo-broker"))
}

/// Write a fake `sudo` that execs its first non-flag argument with the rest.
/// It tolerates the flags the broker emits: `-n`, `-v`, `-k`, `-u USER`, `--`.
/// Standalone `-v`/`-k` (arming/keepalive/disarm) simply exit 0.
fn write_fake_sudo(dir: &Path) -> PathBuf {
    let path = dir.join("fake-sudo");
    let script = r#"#!/usr/bin/env bash
# Fake sudo for tests: strip sudo front-end flags, then exec the target.
args=()
while [[ $# -gt 0 ]]; do
  case "$1" in
    -n|-k|-v) shift ;;
    -u) shift 2 ;;
    --) shift; break ;;
    -*) shift ;;
    *) break ;;
  esac
done
# Anything before `--` that was a standalone validate/reset (no command) -> ok.
if [[ $# -eq 0 ]]; then
  exit 0
fi
exec "$@"
"#;
    {
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(script.as_bytes()).unwrap();
    }
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// Spin up a broker (with the fake sudo armed) on the shim's socket and return
/// a guard that joins the serve thread on drop. The fake sudo path is exported
/// in this process's env so `Broker::bind` (which calls `sudo -v`) and the
/// keepalive use it too.
struct RunningBroker {
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Drop for RunningBroker {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn start_broker(socket: PathBuf, allowlist: &str, allow_dynamic: bool) -> RunningBroker {
    let mut config = BrokerConfig::new(socket, allowlist.to_string(), allow_dynamic);
    config.keepalive_secs = 1;
    config.use_daemon = false;
    let broker = Broker::bind(config).expect("broker should bind and arm with fake sudo");
    let stop = broker.stop_flag();
    let handle = std::thread::spawn(move || {
        // Keep the broker alive for the duration of serve(); dropping it here
        // disarms and removes the socket.
        let _broker = broker;
        let _ = _broker.serve();
    });
    RunningBroker {
        stop,
        handle: Some(handle),
    }
}

/// Wait until the socket file appears (broker is listening).
fn wait_for_socket(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !path.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(path.exists(), "broker socket never appeared at {path:?}");
}

/// Invoke the shim's `sudo` stand-in with the given args, returning the child's
/// output. The env wires the socket + fake sudo so the client + broker round-trip
/// works without privilege.
fn run_shim_sudo(shim: &Shim, fake_sudo: &Path, args: &[&str]) -> std::process::Output {
    let stub = shim.bin_dir.join("sudo");
    Command::new(&stub)
        .args(args)
        .env("AH_SUDO_SOCKET", &shim.socket_path)
        .env("AH_SUDO_REAL_SUDO", fake_sudo)
        .reliable_output()
        .expect("shim sudo should execute")
}

#[test]
fn e2e_shim_runs_allowlisted_sudo() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let broker = broker_bin();
    let shim = Shim::create(&broker).unwrap();
    let fake_sudo = write_fake_sudo(&shim.dir);

    // Arm the broker process env with the fake sudo (used by `sudo -v`).
    unsafe { std::env::set_var("AH_SUDO_REAL_SUDO", &fake_sudo) };

    let _running = start_broker(shim.socket_path.clone(), "echo *", false);
    wait_for_socket(&shim.socket_path);

    let out = run_shim_sudo(&shim, &fake_sudo, &["echo", "hello"]);

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "allowlisted sudo should exit 0; stderr={stderr}"
    );
    assert_eq!(
        stdout.trim(),
        "hello",
        "stdout should carry the command output"
    );

    shim.cleanup();
}

#[test]
fn e2e_shim_denies_unlisted_without_dynamic() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let broker = broker_bin();
    let shim = Shim::create(&broker).unwrap();
    let fake_sudo = write_fake_sudo(&shim.dir);
    unsafe { std::env::set_var("AH_SUDO_REAL_SUDO", &fake_sudo) };

    // Allowlist permits only `echo`; `id` is not listed and dynamic is off.
    let _running = start_broker(shim.socket_path.clone(), "echo *", false);
    wait_for_socket(&shim.socket_path);

    // Use a marker file the command would touch if it (wrongly) ran.
    let marker = shim.dir.join("RAN");
    let touch = format!("touch {}", marker.display());
    let out = run_shim_sudo(&shim, &fake_sudo, &["sh", "-c", &touch]);

    let code = out.status.code().unwrap_or(-1);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        code, 126,
        "non-allowlisted command must exit 126; stderr={stderr}"
    );
    assert!(
        stderr.contains("denied by policy"),
        "stderr should carry the policy deny message, got: {stderr}"
    );
    assert!(
        !marker.exists(),
        "the denied command must NOT have run (marker file present)"
    );

    shim.cleanup();
}

/// A fake sudo that records every `-n -v` refresh by appending a line to a file,
/// and otherwise behaves like the standard fake sudo.
fn write_recording_sudo(dir: &Path, record: &Path) -> PathBuf {
    let path = dir.join("recording-sudo");
    let script = format!(
        r#"#!/usr/bin/env bash
# Record keepalive refreshes: `sudo -n -v` (and `sudo -v`).
if [[ "$*" == *"-v"* ]]; then
  echo refresh >> {record}
  exit 0
fi
# Strip front-end flags then exec the target (parity with the plain fake).
args=()
while [[ $# -gt 0 ]]; do
  case "$1" in
    -n|-k|-v) shift ;;
    -u) shift 2 ;;
    --) shift; break ;;
    -*) shift ;;
    *) break ;;
  esac
done
[[ $# -eq 0 ]] && exit 0
exec "$@"
"#,
        record = shell_single_quote(&record.to_string_lossy())
    );
    {
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(script.as_bytes()).unwrap();
    }
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn shell_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[test]
fn test_arming_keepalive_refreshes_timestamp() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let record = dir.path().join("refreshes.log");
    let fake = write_recording_sudo(dir.path(), &record);

    // Point the keepalive's `refresh_sudo` (which runs `sudo -n -v`) at the
    // recording fake. A short interval keeps the test fast (no 60s sleep).
    unsafe { std::env::set_var("AH_SUDO_REAL_SUDO", &fake) };

    let expired = Arc::new(AtomicBool::new(false));
    let ka = Keepalive::spawn(
        Duration::from_millis(20),
        Arc::clone(&expired),
        refresh_sudo,
    );

    // Wait for at least 2 recorded refreshes (proves the schedule fired and the
    // real `sudo -n -v` path ran), bounded by a generous deadline.
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut count = 0usize;
    while Instant::now() < deadline {
        if let Ok(contents) = std::fs::read_to_string(&record) {
            count = contents.lines().filter(|l| l.trim() == "refresh").count();
            if count >= 2 {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    ka.stop();

    assert!(
        count >= 2,
        "keepalive should have invoked `sudo -n -v` at least twice, recorded {count}"
    );
    assert!(
        !expired.load(std::sync::atomic::Ordering::Relaxed),
        "successful refreshes must not mark the credential expired"
    );
}

// ============================================================================
// M2: dynamic approval-bus integration (escalation / persistence / audit).
// ============================================================================

/// Start a broker driven by a caller-supplied decider, with an explicit audit
/// sink and user-store path so the test can inspect both. Returns the running
/// broker guard plus the audit log handle (for assertions).
fn start_broker_with_decider(
    socket: PathBuf,
    allowlist: &str,
    decider: Arc<dyn ApprovalDecider>,
    audit_path: PathBuf,
    user_store_path: PathBuf,
) -> RunningBroker {
    let mut config = BrokerConfig::new(socket, allowlist.to_string(), true);
    config.keepalive_secs = 1;
    config.use_daemon = false;
    config.session_id = "e2e-sess".to_string();
    let audit = AuditLog::to_file(audit_path);
    let user_store = UserStore::open(user_store_path).expect("user store should open");
    let ctx = BrokerContext::with_audit(&config, Some(decider), Some(user_store), audit)
        .expect("context should build");
    let broker = Broker::bind_with(config, ctx).expect("broker should bind and arm with fake sudo");
    let stop = broker.stop_flag();
    let handle = std::thread::spawn(move || {
        let _broker = broker;
        let _ = _broker.serve();
    });
    RunningBroker {
        stop,
        handle: Some(handle),
    }
}

/// A non-allowlisted command with dynamic enabled must block the caller until
/// the decider returns. We gate the decider closed, prove the shim is still
/// running (command not yet executed), open the gate, then prove the command
/// ran only after the Allow.
#[test]
fn e2e_dynamic_request_blocks_until_decision() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let broker_bin = broker_bin();
    let shim = Shim::create(&broker_bin).unwrap();
    let fake_sudo = write_fake_sudo(&shim.dir);
    unsafe { std::env::set_var("AH_SUDO_REAL_SUDO", &fake_sudo) };

    let marker = shim.dir.join("RAN");
    let audit_path = shim.dir.join("audit.jsonl");
    let user_store_path = shim.dir.join("sudo-allowlist.json");

    // Gate the decider closed; it will return Allow only after we open it.
    let gate = Gate::new();
    let decider: Arc<dyn ApprovalDecider> = Arc::new(MockDecider::with_gate(
        ApprovalOutcome::allow(),
        Arc::clone(&gate),
    ));

    // `touch` is NOT allowlisted (only `echo` is) and carries no shell
    // metacharacters → escalates. Running it (via fake-sudo) creates the marker.
    let _running = start_broker_with_decider(
        shim.socket_path.clone(),
        "echo *",
        Arc::clone(&decider),
        audit_path,
        user_store_path,
    );
    wait_for_socket(&shim.socket_path);

    // Run the (non-allowlisted) command in a background thread; it blocks on the
    // gated decider. The command touches a marker file when it actually runs.
    let stub = shim.bin_dir.join("sudo");
    let socket = shim.socket_path.clone();
    let fake = fake_sudo.clone();
    let marker_arg = marker.clone();
    let runner = std::thread::spawn(move || {
        let marker_str = marker_arg.to_string_lossy().into_owned();
        Command::new(&stub)
            .args(["touch", &marker_str])
            .env("AH_SUDO_SOCKET", &socket)
            .env("AH_SUDO_REAL_SUDO", &fake)
            .reliable_output()
            .expect("shim sudo should execute")
    });

    // Give the request time to reach the broker and block on the gate.
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        !runner.is_finished(),
        "caller must stay blocked until a decision arrives"
    );
    assert!(
        !marker.exists(),
        "the command must NOT run before the decision"
    );

    // Release the decision; now the command should run and the caller unblock.
    gate.open();
    let out = runner.join().expect("runner thread joins");
    assert!(
        out.status.success(),
        "approved command should exit 0; stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        marker.exists(),
        "the command must have run after the Allow decision"
    );

    shim.cleanup();
}

/// After `AllowPersist{Session}` for a command, an identical second invocation
/// must run WITHOUT consulting the decider again.
#[test]
fn test_allow_persist_session_skips_second_prompt() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let broker_bin = broker_bin();
    let shim = Shim::create(&broker_bin).unwrap();
    let fake_sudo = write_fake_sudo(&shim.dir);
    unsafe { std::env::set_var("AH_SUDO_REAL_SUDO", &fake_sudo) };

    let audit_path = shim.dir.join("audit.jsonl");
    let user_store_path = shim.dir.join("sudo-allowlist.json");

    // Decider returns AllowPersist{Session} and counts how often it was asked.
    let mock = MockDecider::new(ApprovalOutcome::decision(Decision::AllowPersist {
        scope: PolicyScope::Session,
    }));
    let decider: Arc<dyn ApprovalDecider> = Arc::new(mock.clone());

    let _running = start_broker_with_decider(
        shim.socket_path.clone(),
        "echo *",
        decider,
        audit_path,
        user_store_path,
    );
    wait_for_socket(&shim.socket_path);

    // `id` is non-allowlisted → escalates the first time, persisted thereafter.
    let out1 = run_shim_sudo(&shim, &fake_sudo, &["id", "-u"]);
    assert!(
        out1.status.success(),
        "first escalated invocation should be approved; stderr={}",
        String::from_utf8_lossy(&out1.stderr)
    );

    let out2 = run_shim_sudo(&shim, &fake_sudo, &["id", "-u"]);
    assert!(
        out2.status.success(),
        "second identical invocation should auto-approve; stderr={}",
        String::from_utf8_lossy(&out2.stderr)
    );

    assert_eq!(
        mock.call_count(),
        1,
        "decider must be consulted exactly once (session persistence)"
    );

    shim.cleanup();
}

/// Persisted approvals are keyed by (run-as identity, canonical command): an
/// `AllowPersist{Session}` given for `sudo -u nobody <cmd>` must not let
/// `sudo <cmd>` run as root without a prompt, while the same identity and
/// command still runs unprompted (the control).
#[test]
fn e2e_session_store_approval_as_nobody_prompts_again_as_root() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let broker_bin = broker_bin();
    let shim = Shim::create(&broker_bin).unwrap();
    let fake_sudo = write_fake_sudo(&shim.dir);
    unsafe { std::env::set_var("AH_SUDO_REAL_SUDO", &fake_sudo) };

    let mock: MockDecider = MockDecider::new(ApprovalOutcome::decision(Decision::AllowPersist {
        scope: PolicyScope::Session,
    }));
    let decider: Arc<dyn ApprovalDecider> = Arc::new(mock.clone());
    let _running = start_broker_with_decider(
        shim.socket_path.clone(),
        "echo *",
        decider,
        shim.dir.join("audit.jsonl"),
        shim.dir.join("sudo-allowlist.json"),
    );
    wait_for_socket(&shim.socket_path);

    // `id -u` is not allowlisted: run as nobody, it prompts and the human
    // approves it for the session.
    let out = run_shim_sudo(&shim, &fake_sudo, &["-u", "nobody", "id", "-u"]);
    assert!(
        out.status.success(),
        "the approved command should run; stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(mock.call_count(), 1, "the first request prompts");

    // Control: the same identity and command runs without a prompt.
    let out = run_shim_sudo(&shim, &fake_sudo, &["-u", "nobody", "id", "-u"]);
    assert!(
        out.status.success(),
        "the same identity and command should auto-approve; stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        mock.call_count(),
        1,
        "the same identity and command must not prompt again"
    );

    // The same command as root must go back to the human.
    let _ = run_shim_sudo(&shim, &fake_sudo, &["id", "-u"]);
    assert_eq!(
        mock.call_count(),
        2,
        "a session approval as nobody must not auto-approve the command as root"
    );
    assert_eq!(mock.asked()[1].run_as, "root", "the prompt must name root");

    shim.cleanup();
}

/// The user store spans sessions, so its keys must carry the run-as identity
/// too: `AllowPersist{User}` given in one session for `sudo -u nobody touch
/// <marker>` must not let the next session run `sudo touch <marker>` as root
/// unprompted. The next session's human refuses, so the command must not run.
#[test]
fn e2e_user_store_approval_as_nobody_does_not_run_as_root_next_session() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let broker_bin = broker_bin();
    let first = Shim::create(&broker_bin).unwrap();
    let fake_sudo = write_fake_sudo(&first.dir);
    unsafe { std::env::set_var("AH_SUDO_REAL_SUDO", &fake_sudo) };

    let user_store_path = first.dir.join("sudo-allowlist.json");
    let marker = first.dir.join("RAN");
    let marker_str = marker.to_string_lossy().into_owned();

    // Session 1: the human approves `touch <marker>` as nobody for the user.
    {
        let approver = MockDecider::new(ApprovalOutcome::decision(Decision::AllowPersist {
            scope: PolicyScope::User,
        }));
        let _running = start_broker_with_decider(
            first.socket_path.clone(),
            "echo *",
            Arc::new(approver.clone()),
            first.dir.join("audit-1.jsonl"),
            user_store_path.clone(),
        );
        wait_for_socket(&first.socket_path);
        let out = run_shim_sudo(&first, &fake_sudo, &["-u", "nobody", "touch", &marker_str]);
        assert!(
            out.status.success(),
            "the approved command should run; stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(marker.exists(), "the approved command must have run");
        assert_eq!(approver.call_count(), 1, "the first request prompts");
    } // Session 1 ends: its broker stops and its session store is gone.
    std::fs::remove_file(&marker).unwrap();

    // Session 2: a new broker over the same user store; its human refuses.
    let second = Shim::create(&broker_bin).unwrap();
    let denier: MockDecider = MockDecider::new(ApprovalOutcome::deny());
    let running = start_broker_with_decider(
        second.socket_path.clone(),
        "echo *",
        Arc::new(denier.clone()),
        second.dir.join("audit-2.jsonl"),
        user_store_path.clone(),
    );
    wait_for_socket(&second.socket_path);

    // Control: the same identity and command runs without a prompt.
    let out = run_shim_sudo(&second, &fake_sudo, &["-u", "nobody", "touch", &marker_str]);
    assert!(
        out.status.success(),
        "a user approval carries over to the next session; stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        marker.exists(),
        "the carried-over approval must run the command"
    );
    assert_eq!(
        denier.call_count(),
        0,
        "the same identity and command must not prompt"
    );
    std::fs::remove_file(&marker).unwrap();

    // As root it must prompt; the refusal means the command never runs.
    let out = run_shim_sudo(&second, &fake_sudo, &["touch", &marker_str]);
    assert_eq!(
        denier.call_count(),
        1,
        "a user approval as nobody must not auto-approve the command as root"
    );
    assert_eq!(
        out.status.code(),
        Some(126),
        "the refused prompt denies; stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !marker.exists(),
        "the command must not run as root without an approval for root"
    );
    assert_eq!(
        denier.asked()[0].run_as,
        "root",
        "the prompt must name root"
    );

    drop(running);
    second.cleanup();
    first.cleanup();
}

/// `ah agent request-sudo` GRANTS permission (it does not run the command).
/// With the broker armed and dynamic enabled, an approving decider grants a
/// non-allowlisted command; afterward, `sudo <cmd>` via the PATH shim runs
/// without re-prompting (the grant is recorded as a session-scoped allow).
#[test]
fn e2e_request_sudo_grants_then_runs() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let broker_bin = broker_bin();
    let shim = Shim::create(&broker_bin).unwrap();
    let fake_sudo = write_fake_sudo(&shim.dir);
    unsafe { std::env::set_var("AH_SUDO_REAL_SUDO", &fake_sudo) };

    let audit_path = shim.dir.join("audit.jsonl");
    let user_store_path = shim.dir.join("sudo-allowlist.json");

    // Approving decider; `touch <marker>` is NOT allowlisted (only `echo` is).
    let mock = MockDecider::new(ApprovalOutcome::allow());
    let decider: Arc<dyn ApprovalDecider> = Arc::new(mock.clone());
    let _running = start_broker_with_decider(
        shim.socket_path.clone(),
        "echo *",
        decider,
        audit_path,
        user_store_path,
    );
    wait_for_socket(&shim.socket_path);

    let marker = shim.dir.join("REQUEST_SUDO_RAN");
    let marker_str = marker.to_string_lossy().into_owned();
    let command = format!("touch {marker_str}");

    // 1. request-sudo grants permission, blocking on the (approving) decider.
    //    It must NOT run the command — the marker stays absent.
    let result = {
        // request_sudo reads AH_SUDO_SOCKET from the env.
        unsafe { std::env::set_var("AH_SUDO_SOCKET", &shim.socket_path) };
        request_sudo(&command, "need to create the marker for the test", None)
    };
    assert!(
        result.granted,
        "request-sudo should be granted; message={}",
        result.message
    );
    assert_eq!(result.status, 0, "grant exits 0");
    assert!(
        !marker.exists(),
        "request-sudo must GRANT permission, not run the command"
    );
    assert_eq!(
        mock.call_count(),
        1,
        "the decider is consulted exactly once for the grant"
    );

    // 2. Now the agent runs `sudo <cmd>` via the shim: it must run without
    //    re-prompting (the grant persisted a session-scoped allow).
    let out = run_shim_sudo(&shim, &fake_sudo, &["touch", &marker_str]);
    assert!(
        out.status.success(),
        "granted command should now run via the shim; stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        marker.exists(),
        "the granted command must run when invoked via sudo after request-sudo"
    );
    assert_eq!(
        mock.call_count(),
        1,
        "the follow-up sudo must NOT consult the decider again (granted this session)"
    );

    shim.cleanup();
}

/// A denied `request-sudo` returns a non-zero status and does not grant.
#[test]
fn e2e_request_sudo_denied_blocks_run() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let broker_bin = broker_bin();
    let shim = Shim::create(&broker_bin).unwrap();
    let fake_sudo = write_fake_sudo(&shim.dir);
    unsafe { std::env::set_var("AH_SUDO_REAL_SUDO", &fake_sudo) };

    let audit_path = shim.dir.join("audit.jsonl");
    let user_store_path = shim.dir.join("sudo-allowlist.json");

    let decider: Arc<dyn ApprovalDecider> = Arc::new(MockDecider::new(ApprovalOutcome::deny()));
    let _running = start_broker_with_decider(
        shim.socket_path.clone(),
        "echo *",
        decider,
        audit_path,
        user_store_path,
    );
    wait_for_socket(&shim.socket_path);

    unsafe { std::env::set_var("AH_SUDO_SOCKET", &shim.socket_path) };
    let result = request_sudo("id -u", "diagnostics", None);
    assert!(!result.granted, "denied request must not be granted");
    assert_ne!(result.status, 0, "denied request exits non-zero");

    // The follow-up sudo for the same command must still be denied (126).
    let out = run_shim_sudo(&shim, &fake_sudo, &["id", "-u"]);
    assert_eq!(
        out.status.code(),
        Some(126),
        "a denied grant must not let the command run"
    );

    shim.cleanup();
}

/// After an allow and a deny, the audit sink must contain entries with the
/// verified requester identity, the canonical command, and the decision.
#[test]
fn test_audit_records_decision_and_identity() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let broker_bin = broker_bin();
    let shim = Shim::create(&broker_bin).unwrap();
    let fake_sudo = write_fake_sudo(&shim.dir);
    unsafe { std::env::set_var("AH_SUDO_REAL_SUDO", &fake_sudo) };

    let audit_path = shim.dir.join("audit.jsonl");
    let user_store_path = shim.dir.join("sudo-allowlist.json");
    let audit = AuditLog::to_file(audit_path.clone());

    // One allow (`echo`, allowlisted → runs) and one deny (`id`, escalated then
    // denied by the decider).
    let decider: Arc<dyn ApprovalDecider> = Arc::new(MockDecider::new(ApprovalOutcome::deny()));
    let _running = start_broker_with_decider(
        shim.socket_path.clone(),
        "echo *",
        decider,
        audit_path,
        user_store_path,
    );
    wait_for_socket(&shim.socket_path);

    let allow_out = run_shim_sudo(&shim, &fake_sudo, &["echo", "audit-allow"]);
    assert!(allow_out.status.success(), "allowlisted echo should run");

    // Deny a non-allowlisted command carrying a distinctive argument. The audit
    // entry records the canonical command (the program is symlink-resolved — on
    // NixOS `chmod` resolves to a coreutils multiplexer — but argv[1..] are
    // preserved verbatim), so we match on the unmistakable marker argument.
    let deny_marker = "audit-deny-marker-7f3a";
    let deny_out = run_shim_sudo(&shim, &fake_sudo, &["chmod", "644", deny_marker]);
    assert_eq!(
        deny_out.status.code(),
        Some(126),
        "denied approval exits 126"
    );

    // Read the audit sink and assert it captured both decisions with identity.
    let entries = audit.read_all().expect("audit log should be readable");
    let allow = entries
        .iter()
        .find(|e| e.decision == AuditDecision::Allow && e.command.contains("audit-allow"))
        .expect("audit must record the allow with its command");
    assert!(
        allow.requester.uid.is_some(),
        "allow entry must carry the verified requester uid"
    );

    let deny = entries
        .iter()
        .find(|e| e.decision == AuditDecision::Deny && e.command.contains(deny_marker))
        .expect("audit must record the deny with its canonical command");
    assert!(
        deny.requester.uid.is_some(),
        "deny entry must carry the verified requester uid"
    );
    // The escalation itself is also recorded, for the same command.
    assert!(
        entries
            .iter()
            .any(|e| e.decision == AuditDecision::Escalate && e.command.contains(deny_marker)),
        "audit must record the escalate event"
    );

    shim.cleanup();
}
