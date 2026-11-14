// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AH1 gate `t_ah_creates_vm_via_gosti` (reprobuild-specs
//! `Sovereign-CI-Fleet-And-GOSTI-Substrate.milestones.org`): agent-harbor
//! creates, starts, execs in, stops, and destroys a VM through
//! [`GostiOrchestrator`] — over BOTH of the binding's transports — against the
//! **real, Nix-pinned gosti `vm-harness` binary**.
//!
//! Spec: `specs/VM-Orchestration/VM-Orchestration-Overview.md`, "The gosti
//! substrate"; wire contract: gosti `docs/design.md` §8.1 and §8.6.
//!
//! # What is real, and what stands in (mock justification)
//!
//! Per the workspace policy ("mock as little as possible; run against real
//! filesystem and compiler boundaries") nothing on the agent-harbor side and
//! nothing in gosti's CLI, crud store, serve daemon, HTTP framing or bearer
//! auth is faked. The one stand-in is gosti's OWN sanctioned `mock` VM
//! *backend* (`--backend mock`, the backend `vm-harness-fixture` selects):
//! a deterministic, file-backed fleet below gosti's backend interface, which
//! lets a hermetic test run with no hypervisor. That is the fixture gosti
//! ships precisely for consumers like this binding, and it keeps every layer
//! the binding is responsible for — argv, process boundary, the crud store
//! across separate processes, the serve NDJSON stream, the envelope, the
//! frozen exit codes — fully real.
//!
//! Two narrow additional stand-ins, each justified:
//!
//! - **Failure injection wrappers.** gosti's mock reads `VMH_MOCK_FAIL` /
//!   `VMH_MOCK_UNAVAILABLE` from its environment. Instead of mutating this
//!   test process's environment (racy under a threaded test harness), a
//!   two-line `#!/bin/sh` wrapper exports the variable and `exec`s the real
//!   binary. It adds no behaviour of its own.
//! - **A deliberately broken HTTP responder** (only in
//!   `serve_transport_edge_cases`). The binding's `StateUnknown` mapping for
//!   a stream that ends with no `exit` event, and its bounded retry on a
//!   `503 handlers_saturated`, cannot be provoked deterministically from a
//!   healthy real daemon. A loopback `TcpListener` answers with those exact
//!   byte sequences (taken from gosti `docs/serve.md`); every other serve case
//!   uses the real daemon.
//!
//! # Locating gosti
//!
//! The flake input `vm-harness` pins gosti and the dev shell puts
//! `vm-harness` and `vm-harness-fixture` on `PATH` (`AH_GOSTI_FIXTURE_BIN` may
//! name the fixture explicitly). When they are absent the gate records a skip
//! — unless `AH_REQUIRE_GOSTI_FIXTURE=1` (set by `just test-gosti-binding`,
//! which is what CI runs), in which case absence FAILS the gate.
//!
//! Each test writes its full step log to `$TMPDIR/ah-test-<test>.log`; on
//! failure the path and size are printed.

#![cfg(unix)]
// Test-harness output (a skip notice, the failing test's log path) goes to the
// console by design (specs/Logging-Guidelines.md, test exceptions).
#![allow(clippy::disallowed_methods)]

use ah_process_output::ReliableOutput;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_vm::backends::gosti::GostiOrchestrator;
use ah_vm::{ExecOptions, VmCreateOptions, VmError, VmOrchestrator, VmState};

// ---------------------------------------------------------------------------
// Harness: gosti discovery, per-test logs, wrappers, a real serve daemon
// ---------------------------------------------------------------------------

/// The pinned gosti package's two entry points.
struct Gosti {
    vm_harness: PathBuf,
    fixture: PathBuf,
}

fn locate_gosti() -> Option<Gosti> {
    let fixture = std::env::var_os("AH_GOSTI_FIXTURE_BIN")
        .map(PathBuf::from)
        .or_else(|| which::which("vm-harness-fixture").ok())?;
    // Resolve profile/PATH symlinks to the store path, whose `bin/` holds the
    // real `vm-harness` next to the fixture (the fixture itself looks there).
    let fixture = fs::canonicalize(fixture).ok()?;
    let vm_harness = fixture.parent()?.join("vm-harness");
    vm_harness.is_file().then_some(Gosti {
        vm_harness,
        fixture,
    })
}

/// The gosti package, or `None` after recording a skip. With
/// `AH_REQUIRE_GOSTI_FIXTURE=1` a missing package fails the gate.
fn require_gosti(test: &str) -> Option<Gosti> {
    if let Some(gosti) = locate_gosti() {
        return Some(gosti);
    }
    let reason = "gosti `vm-harness-fixture` not found (enter the Nix dev shell, \
                  or set AH_GOSTI_FIXTURE_BIN)";
    if std::env::var("AH_REQUIRE_GOSTI_FIXTURE").as_deref() == Ok("1") {
        panic!("AH_REQUIRE_GOSTI_FIXTURE=1 but {reason}");
    }
    ci_skip_tracker::record_skipped_test(test, reason);
    eprintln!("SKIP {test}: {reason}");
    None
}

/// Per-test step log (AGENTS.md: every test writes a unique log file; on
/// failure the path and size are printed instead of flooding the console).
struct TestLog {
    path: PathBuf,
    file: fs::File,
}

impl TestLog {
    fn new(test: &str) -> Self {
        let path = std::env::temp_dir().join(format!("ah-test-{test}.log"));
        let file = fs::File::create(&path).expect("create test log");
        Self { path, file }
    }

    fn step(&mut self, what: &str, outcome: &dyn std::fmt::Debug) {
        let _ = writeln!(self.file, "{what}: {outcome:?}");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

/// A `#!/bin/sh` wrapper that exports `env` and execs the real `vm-harness`.
fn env_wrapper(dir: &Path, name: &str, vm_harness: &Path, env: &[(&str, &str)]) -> PathBuf {
    let mut script = String::from("#!/bin/sh\n");
    for (key, value) in env {
        script.push_str(&format!("export {key}='{value}'\n"));
    }
    script.push_str(&format!("exec '{}' \"$@\"\n", vm_harness.display()));
    let path = dir.join(name);
    // Written in a forked child, so no descriptor open for writing can be
    // inherited by a process another test thread spawns, which would make the
    // wrapper's exec fail with ETXTBSY ("Text file busy").
    ah_test_process_tree::write_executable(&path, script).expect("write wrapper");
    path
}

/// A real `vm-harness serve` on loopback, shut down (and reaped) on drop.
struct ServeDaemon {
    child: Child,
    endpoint: String,
    token: String,
}

impl ServeDaemon {
    fn start(vm_harness: &Path, dir: &Path, env: &[(&str, &str)]) -> Self {
        let token = format!("ah1-gate-{}-{}", std::process::id(), rand_suffix());
        let token_file = dir.join("serve.token");
        let port_file = dir.join("serve.port");
        fs::write(&token_file, &token).expect("write token");
        let log = fs::File::create(dir.join("serve.log")).expect("serve log");
        let mut command = Command::new(vm_harness);
        command
            .args(["serve", "--listen", "127.0.0.1:0", "--auth-token-file"])
            .arg(&token_file)
            .arg("--port-file")
            .arg(&port_file)
            .arg("--quiet")
            .stdin(Stdio::null())
            .stdout(log.try_clone().expect("dup log"))
            .stderr(log);
        for (key, value) in env {
            command.env(key, value);
        }
        let child = command.spawn().expect("spawn vm-harness serve");
        let deadline = Instant::now() + Duration::from_secs(20);
        let port = loop {
            if let Ok(raw) = fs::read_to_string(&port_file) {
                if let Ok(port) = raw.trim().parse::<u16>() {
                    break port;
                }
            }
            assert!(
                Instant::now() < deadline,
                "vm-harness serve did not report a port (see {})",
                dir.join("serve.log").display()
            );
            std::thread::sleep(Duration::from_millis(50));
        };
        Self {
            child,
            endpoint: format!("127.0.0.1:{port}"),
            token,
        }
    }
}

impl Drop for ServeDaemon {
    fn drop(&mut self) {
        // Graceful `/v1/shutdown` first, then make sure the process is gone.
        let _ = ureq::post(&format!("http://{}/v1/shutdown", self.endpoint))
            .set("Authorization", &format!("Bearer {}", self.token))
            .timeout(Duration::from_secs(5))
            .send_string("{}");
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn rand_suffix() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

/// Local-transport binding on gosti's mock backend over a per-test store —
/// exactly the invocation `vm-harness-fixture` makes.
fn local(binary: &Path, store: &Path) -> GostiOrchestrator {
    GostiOrchestrator::with_binary(binary)
        .with_backend("mock")
        .with_state_dir(store)
}

fn remote(daemon: &ServeDaemon, store: &Path) -> GostiOrchestrator {
    GostiOrchestrator::remote(&daemon.endpoint, daemon.token.clone())
        .with_backend("mock")
        .with_state_dir(store)
}

fn create_opts<'a>(name: &'a str) -> VmCreateOptions<'a> {
    VmCreateOptions {
        name: Some(name),
        image: "ah1-gate-image",
        cpus: Some(2),
        memory_mb: Some(2048),
        disk_gb: Some(10),
        mounts: Vec::new(),
        ssh_user: None,
        cloud_init: None,
    }
}

/// The full create → start → exec → snapshot → stop → start → delete drive,
/// shared by both transports. `with_copies` adds the copy round-trip (local
/// transport only: over serve copies fail closed, asserted separately).
fn drive_lifecycle(
    orch: &GostiOrchestrator,
    vm_name: &str,
    work: &Path,
    with_copies: bool,
    log: &mut TestLog,
) {
    assert!(
        orch.is_available(),
        "binding must report the pinned gosti as available"
    );

    let id = orch.create_vm(&create_opts(vm_name)).expect("create_vm");
    log.step("create_vm", &id);
    assert_eq!(id, vm_name, "gosti identity is the logical VM name");

    let info = orch.get_vm(&id).expect("get_vm");
    log.step("get_vm", &info);
    assert_eq!(info.name, vm_name);
    assert_eq!(
        info.state,
        VmState::Running,
        "create_vm yields a running VM"
    );
    let ssh = info.ssh_endpoint.expect("running VM has an ssh endpoint");
    assert_eq!(
        (ssh.host.as_str(), ssh.port, ssh.user.as_str()),
        ("10.0.2.15", 22, "mock")
    );

    let listed = orch.list_vms().expect("list_vms");
    log.step("list_vms", &listed);
    assert!(listed.iter().any(|vm| vm.id == id && vm.state == VmState::Running));

    // start_vm on a running VM is idempotent.
    orch.start_vm(&id).expect("start_vm (idempotent)");

    let opts = ExecOptions {
        env: std::collections::HashMap::from([("AH_GATE", "1")]),
        ..Default::default()
    };
    let exec = orch.exec(&id, &["echo", "hello"], &opts).expect("exec");
    log.step(
        "exec",
        &(exec.exit_code, String::from_utf8_lossy(&exec.stdout)),
    );
    assert_eq!(exec.exit_code, 0);
    assert_eq!(
        String::from_utf8_lossy(&exec.stdout),
        "mock-exec: [AH_GATE=1] echo hello\n",
        "exec argv and env reach the guest verbatim"
    );

    let endpoint = orch.ssh_endpoint(&id).expect("ssh_endpoint");
    log.step("ssh_endpoint", &endpoint);
    assert_eq!(endpoint.port, 22);
    assert!(endpoint.identity_file.is_none());

    if with_copies {
        let src = work.join("payload.txt");
        let back = work.join("payload.back");
        fs::write(&src, "ah1 gate payload\n").expect("write payload");
        orch.copy_to_vm(&id, &src, "/tmp/payload.txt").expect("copy_to_vm");
        orch.copy_from_vm(&id, "/tmp/payload.txt", &back).expect("copy_from_vm");
        assert_eq!(
            fs::read_to_string(&back).expect("read copied-back file"),
            "ah1 gate payload\n",
            "a file round-trips through the guest filesystem"
        );
        log.step("copy round-trip", &"ok");
    }

    let snap = orch.snapshot(&id, "snap1").expect("snapshot");
    log.step("snapshot", &snap);
    assert_eq!(snap, format!("mock-vm-{vm_name}@snap1"));
    let snaps = orch.list_snapshots(&id).expect("list_snapshots");
    assert!(snaps.contains(&"snap1".to_owned()), "snapshots: {snaps:?}");
    orch.restore_snapshot(&id, "snap1").expect("restore_snapshot");
    assert!(matches!(
        orch.restore_snapshot(&id, "no-such-snap"),
        Err(VmError::NotFound(_))
    ));

    orch.stop_vm(&id, false).expect("stop_vm");
    let stopped = orch.get_vm(&id).expect("get_vm after stop");
    log.step("get_vm after stop", &stopped);
    assert_eq!(stopped.state, VmState::Stopped);
    assert!(
        stopped.ssh_endpoint.is_none(),
        "a stopped VM has no ssh endpoint"
    );

    orch.start_vm(&id).expect("start_vm after stop");
    assert_eq!(
        orch.get_vm(&id).expect("get_vm after restart").state,
        VmState::Running
    );

    orch.delete_vm(&id, false).expect("delete_vm");
    log.step("delete_vm", &"ok");
    assert!(
        matches!(orch.get_vm(&id), Err(VmError::NotFound(_))),
        "deleted VM is gone"
    );
    assert!(
        orch.list_vms().expect("list_vms after delete").iter().all(|vm| vm.id != id),
        "no residue after delete"
    );
}

// ---------------------------------------------------------------------------
// The gate
// ---------------------------------------------------------------------------

/// Local transport: the full lifecycle, every verb a separate `vm-harness`
/// process sharing one crud store.
#[test]
fn t_ah_creates_vm_via_gosti_local_lifecycle() {
    let test = "t_ah_creates_vm_via_gosti_local_lifecycle";
    let Some(gosti) = require_gosti(test) else {
        return;
    };
    let mut log = TestLog::new(test);
    let work = tempfile::tempdir().expect("tempdir");
    let orch = local(&gosti.vm_harness, &work.path().join("store"));
    drive_lifecycle(&orch, "ah1-local-vm", work.path(), true, &mut log);

    // An orchestrator with no name generates one gosti accepts.
    let generated = orch
        .create_vm(&VmCreateOptions {
            name: None,
            ..create_opts("unused")
        })
        .expect("create_vm with a generated name");
    log.step("generated name", &generated);
    orch.delete_vm(&generated, true).expect("delete generated VM");
}

/// Remote transport: the same lifecycle through a real `vm-harness serve`
/// daemon over authenticated `POST /v1/exec`; then local ↔ remote parity on
/// one store (a VM created on one path is visible and operable on the other).
#[test]
fn t_ah_creates_vm_via_gosti_serve_lifecycle() {
    let test = "t_ah_creates_vm_via_gosti_serve_lifecycle";
    let Some(gosti) = require_gosti(test) else {
        return;
    };
    let mut log = TestLog::new(test);
    let work = tempfile::tempdir().expect("tempdir");
    let daemon = ServeDaemon::start(&gosti.vm_harness, work.path(), &[]);
    let store = work.path().join("store");
    let over_serve = remote(&daemon, &store);
    drive_lifecycle(&over_serve, "ah1-serve-vm", work.path(), false, &mut log);

    // Copies fail closed over serve (the host path would be the daemon's).
    let created = over_serve.create_vm(&create_opts("ah1-parity-vm")).expect("create over serve");
    let copy = over_serve.copy_to_vm(&created, Path::new("/etc/hostname"), "/tmp/x");
    log.step("copy_to_vm over serve", &copy);
    assert!(
        matches!(copy, Err(VmError::OperationFailed(ref m)) if m.contains("not supported over serve"))
    );

    // Parity: the local path sees and drives the VM the remote path created…
    let locally = local(&gosti.vm_harness, &store);
    assert_eq!(
        locally.get_vm(&created).expect("local get_vm").state,
        VmState::Running
    );
    let exec = locally.exec(&created, &["uname"], &ExecOptions::default()).expect("local exec");
    assert_eq!(String::from_utf8_lossy(&exec.stdout), "mock-exec: uname\n");
    locally.stop_vm(&created, false).expect("local stop_vm");
    // …and the remote path sees the local change, then deletes it.
    assert_eq!(
        over_serve.get_vm(&created).expect("remote get_vm").state,
        VmState::Stopped
    );
    over_serve.delete_vm(&created, false).expect("remote delete_vm");
    assert!(matches!(
        locally.get_vm(&created),
        Err(VmError::NotFound(_))
    ));
    log.step("parity", &"ok");
}

/// Failure injection and error mapping on the local transport.
#[test]
fn t_ah_creates_vm_via_gosti_local_failures() {
    let test = "t_ah_creates_vm_via_gosti_local_failures";
    let Some(gosti) = require_gosti(test) else {
        return;
    };
    let mut log = TestLog::new(test);
    let work = tempfile::tempdir().expect("tempdir");
    let store = work.path().join("store");
    let healthy = local(&gosti.vm_harness, &store);

    // Unknown VM → not-found (3).
    let missing = healthy.get_vm(&"no-such-vm".to_owned());
    log.step("get_vm missing", &missing);
    assert!(matches!(missing, Err(VmError::NotFound(_))));

    // Duplicate create → bad-args (2) → OperationFailed.
    healthy.create_vm(&create_opts("ah1-fail-vm")).expect("create");
    let dup = healthy.create_vm(&create_opts("ah1-fail-vm"));
    log.step("duplicate create", &dup);
    assert!(matches!(dup, Err(VmError::OperationFailed(ref m)) if m.contains("already exists")));

    // An invalid crud-store name → bad-args (2), never silently sanitized.
    let bad_name = healthy.create_vm(&create_opts("bad name!"));
    log.step("invalid name", &bad_name);
    assert!(matches!(bad_name, Err(VmError::OperationFailed(_))));

    // VMH_MOCK_FAIL=exec → backend-error (5) → OperationFailed; the VM
    // survives the failed exec.
    let fail_exec = local(
        &env_wrapper(
            work.path(),
            "vmh-fail-exec",
            &gosti.vm_harness,
            &[("VMH_MOCK_FAIL", "exec")],
        ),
        &store,
    );
    let exec = fail_exec.exec(
        &"ah1-fail-vm".to_owned(),
        &["true"],
        &ExecOptions::default(),
    );
    log.step("exec with VMH_MOCK_FAIL=exec", &exec);
    assert!(matches!(exec, Err(VmError::OperationFailed(ref m)) if m.contains("injected")));
    assert_eq!(
        healthy.get_vm(&"ah1-fail-vm".to_owned()).expect("still there").state,
        VmState::Running
    );

    // VMH_MOCK_FAIL=provision → create fails and leaves no VM behind.
    let fail_provision = local(
        &env_wrapper(
            work.path(),
            "vmh-fail-prov",
            &gosti.vm_harness,
            &[("VMH_MOCK_FAIL", "provision")],
        ),
        &store,
    );
    let created = fail_provision.create_vm(&create_opts("ah1-never-vm"));
    log.step("create with VMH_MOCK_FAIL=provision", &created);
    assert!(matches!(created, Err(VmError::OperationFailed(_))));
    assert!(matches!(
        healthy.get_vm(&"ah1-never-vm".to_owned()),
        Err(VmError::NotFound(_))
    ));

    // VMH_MOCK_UNAVAILABLE=1 → backend-unavailable (4) → NotAvailable.
    let unavailable = local(
        &env_wrapper(
            work.path(),
            "vmh-unavail",
            &gosti.vm_harness,
            &[("VMH_MOCK_UNAVAILABLE", "1")],
        ),
        &store,
    );
    let listed = unavailable.list_vms();
    log.step("list_vms with VMH_MOCK_UNAVAILABLE", &listed);
    assert!(matches!(listed, Err(VmError::NotAvailable("gosti"))));

    // Cloud-init on a backend that seeds none → gosti's backend-aware guard
    // answers 4 → NotAvailable (never a silent boot without it).
    let user_data = work.path().join("user-data");
    fs::write(&user_data, "#cloud-config\n").expect("write user-data");
    let with_ci = healthy.create_vm(&VmCreateOptions {
        cloud_init: Some(&user_data),
        ..create_opts("ah1-ci-vm")
    });
    log.step("create with cloud-init on mock", &with_ci);
    assert!(matches!(with_ci, Err(VmError::NotAvailable("gosti"))));

    // A missing binary → NotAvailable, and is_available() agrees.
    let absent = local(&work.path().join("no-such-vm-harness"), &store);
    assert!(!absent.is_available());
    assert!(matches!(
        absent.list_vms(),
        Err(VmError::NotAvailable("gosti"))
    ));

    healthy.delete_vm(&"ah1-fail-vm".to_owned(), true).expect("cleanup");
    assert!(healthy.list_vms().expect("list").is_empty(), "no residue");
}

/// Failure mapping on the remote transport against real daemons.
#[test]
fn t_ah_creates_vm_via_gosti_serve_failures() {
    let test = "t_ah_creates_vm_via_gosti_serve_failures";
    let Some(gosti) = require_gosti(test) else {
        return;
    };
    let mut log = TestLog::new(test);
    let work = tempfile::tempdir().expect("tempdir");
    let store = work.path().join("store");
    let daemon = ServeDaemon::start(&gosti.vm_harness, work.path(), &[]);

    // Wrong token → 401 before any work runs → OperationFailed.
    let wrong = GostiOrchestrator::remote(&daemon.endpoint, "not-the-token")
        .with_backend("mock")
        .with_state_dir(&store);
    let rejected = wrong.list_vms();
    log.step("wrong token", &rejected);
    assert!(
        matches!(rejected, Err(VmError::OperationFailed(ref m)) if m.contains("credentials rejected"))
    );

    let over_serve = remote(&daemon, &store);
    assert!(matches!(
        over_serve.get_vm(&"nope".to_owned()),
        Err(VmError::NotFound(_))
    ));

    // Cloud-init travels as `userData` bytes; the daemon materializes it and
    // gosti's backend-aware guard rejects it on mock (4) — proving the bytes
    // reached the daemon-side `--user-data` path.
    let user_data = work.path().join("user-data");
    fs::write(&user_data, "#cloud-config\n").expect("write user-data");
    let with_ci = over_serve.create_vm(&VmCreateOptions {
        cloud_init: Some(&user_data),
        ..create_opts("ah1-serve-ci-vm")
    });
    log.step("create with cloud-init over serve", &with_ci);
    assert!(matches!(with_ci, Err(VmError::NotAvailable("gosti"))));

    // Failure injection travels through the daemon's worker environment.
    let fail_work = tempfile::tempdir().expect("tempdir");
    let failing = ServeDaemon::start(
        &gosti.vm_harness,
        fail_work.path(),
        &[("VMH_MOCK_FAIL", "exec")],
    );
    let via_failing = remote(&failing, &store);
    via_failing
        .create_vm(&create_opts("ah1-serve-fail-vm"))
        .expect("create via failing daemon");
    let exec = via_failing.exec(
        &"ah1-serve-fail-vm".to_owned(),
        &["true"],
        &ExecOptions::default(),
    );
    log.step("exec via VMH_MOCK_FAIL daemon", &exec);
    assert!(matches!(exec, Err(VmError::OperationFailed(ref m)) if m.contains("injected")));
    via_failing.delete_vm(&"ah1-serve-fail-vm".to_owned(), true).expect("cleanup");

    // Unreachable endpoint → NotAvailable (nothing ran), is_available false.
    let closed_port = {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        listener.local_addr().expect("addr").port()
    };
    let unreachable = GostiOrchestrator::remote(&format!("127.0.0.1:{closed_port}"), "t");
    assert!(!unreachable.is_available());
    let refused = unreachable.list_vms();
    log.step("unreachable endpoint", &refused);
    assert!(matches!(refused, Err(VmError::NotAvailable("gosti"))));
    assert!(over_serve.is_available());
}

/// Transport edge cases the real daemon cannot be made to produce on demand
/// (see the module docs): a stream truncated before its `exit` event maps to
/// `StateUnknown`, and a `503 handlers_saturated` is retried.
#[test]
fn t_ah_creates_vm_via_gosti_serve_transport_edge_cases() {
    let mut log = TestLog::new("t_ah_creates_vm_via_gosti_serve_transport_edge_cases");

    // Truncated stream: a log line, then the connection closes with no exit.
    let truncated = one_shot_responder(vec![
        "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nConnection: close\r\n\r\n\
         {\"v\":\"1\",\"type\":\"log\",\"line\":\"partial\"}\n"
            .to_owned(),
    ]);
    let orch = GostiOrchestrator::remote(&truncated, "t");
    let outcome = orch.delete_vm(&"vm1".to_owned(), true);
    log.step("truncated stream", &outcome);
    assert!(
        matches!(outcome, Err(VmError::StateUnknown(_))),
        "got {outcome:?}"
    );

    // A daemon `error` event (worker could not run) is also StateUnknown.
    let errored = one_shot_responder(vec![
        "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nConnection: close\r\n\r\n\
         {\"v\":\"1\",\"type\":\"error\",\"message\":\"exec deadline exceeded\"}\n"
            .to_owned(),
    ]);
    let outcome = GostiOrchestrator::remote(&errored, "t").stop_vm(&"vm1".to_owned(), false);
    log.step("error event", &outcome);
    assert!(matches!(outcome, Err(VmError::StateUnknown(ref m)) if m.contains("deadline")));

    // 503 then success: the binding honors Retry-After and retries.
    let saturated_then_ok = one_shot_responder(vec![
        "HTTP/1.1 503 Service Unavailable\r\nRetry-After: 0\r\nContent-Length: 30\r\n\
         Connection: close\r\n\r\n{\"code\":\"handlers_saturated\"}\n"
            .to_owned(),
        "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nConnection: close\r\n\r\n\
         {\"v\":\"1\",\"type\":\"log\",\"line\":\"{\\\"ok\\\":true,\\\"verb\\\":\\\"list_vms\\\",\\\"data\\\":{\\\"vms\\\":[]}}\"}\n\
         {\"v\":\"1\",\"type\":\"exit\",\"code\":0}\n"
            .to_owned(),
    ]);
    let listed = GostiOrchestrator::remote(&saturated_then_ok, "t").list_vms();
    log.step("503 then ok", &listed);
    assert!(
        matches!(listed, Ok(ref vms) if vms.is_empty()),
        "got {listed:?}"
    );
}

/// Interoperability with the shipped `vm-harness-fixture` script: a VM the
/// fixture creates is visible to, and operable through, the binding.
#[test]
fn t_ah_creates_vm_via_gosti_fixture_interop() {
    let test = "t_ah_creates_vm_via_gosti_fixture_interop";
    let Some(gosti) = require_gosti(test) else {
        return;
    };
    let mut log = TestLog::new(test);
    let work = tempfile::tempdir().expect("tempdir");
    let fixture = |args: &[&str]| {
        Command::new(&gosti.fixture)
            .args(args)
            .env("VMH_FIXTURE_STATE_DIR", work.path())
            .env("PATH", gosti.vm_harness.parent().expect("bin dir"))
            .reliable_output()
            .expect("run vm-harness-fixture")
    };
    let created = fixture(&["create_vm", "fx-vm"]);
    log.step(
        "fixture create_vm",
        &String::from_utf8_lossy(&created.stdout),
    );
    assert!(created.status.success());

    // `vm-harness-fixture` stores under `--state-dir $VMH_FIXTURE_STATE_DIR`.
    let orch = local(&gosti.vm_harness, work.path());
    assert_eq!(
        orch.get_vm(&"fx-vm".to_owned()).expect("binding sees fixture VM").state,
        VmState::Running
    );
    let exec = orch.exec(&"fx-vm".to_owned(), &["id"], &ExecOptions::default()).expect("exec");
    assert_eq!(String::from_utf8_lossy(&exec.stdout), "mock-exec: id\n");
    orch.delete_vm(&"fx-vm".to_owned(), false).expect("binding deletes fixture VM");

    let listed = fixture(&["list_vms"]);
    let envelope: serde_json::Value =
        serde_json::from_slice(&listed.stdout).expect("fixture envelope");
    log.step("fixture list_vms", &envelope);
    assert_eq!(
        envelope["data"]["vms"],
        serde_json::json!([]),
        "fixture sees the delete"
    );
}

/// Concurrent verbs on one VM through clones of one orchestrator are
/// serialized in-process, so none trips gosti's per-VM "busy" lock.
#[test]
fn t_ah_creates_vm_via_gosti_concurrent_calls() {
    let test = "t_ah_creates_vm_via_gosti_concurrent_calls";
    let Some(gosti) = require_gosti(test) else {
        return;
    };
    let mut log = TestLog::new(test);
    let work = tempfile::tempdir().expect("tempdir");
    let orch = Arc::new(local(&gosti.vm_harness, &work.path().join("store")));
    let id = orch.create_vm(&create_opts("ah1-conc-vm")).expect("create");
    let handles: Vec<_> = (0..8)
        .map(|i| {
            let orch = orch.as_ref().clone();
            let id = id.clone();
            std::thread::spawn(move || {
                let n = i.to_string();
                orch.exec(&id, &["echo", &n], &ExecOptions::default()).map(|r| r.stdout)
            })
        })
        .collect();
    for (i, handle) in handles.into_iter().enumerate() {
        let stdout = handle.join().expect("thread").expect("concurrent exec");
        assert_eq!(
            String::from_utf8_lossy(&stdout),
            format!("mock-exec: echo {i}\n")
        );
    }
    log.step("8 concurrent execs", &"ok");
    orch.delete_vm(&id, false).expect("delete");
}

/// Serve each canned response to one connection, in order, on a loopback
/// listener; returns its `host:port`. Reads (and discards) each request first.
fn one_shot_responder(responses: Vec<String>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind responder");
    let endpoint = listener.local_addr().expect("addr").to_string();
    std::thread::spawn(move || {
        for response in responses {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
            let mut content_length = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    content_length = v.trim().parse().unwrap_or(0);
                }
                if line == "\r\n" {
                    break;
                }
            }
            let mut body = vec![0u8; content_length];
            let _ = reader.read_exact(&mut body);
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    });
    endpoint
}
