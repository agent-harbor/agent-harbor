// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GOSTI2 correctness gate: drive every [`VmOrchestrator`] method through
//! [`GostiOrchestrator`] against a **fake `vm-harness` stub** and assert the
//! parsed result and the exit-code → [`VmError`] mapping.
//!
//! This gate also pins the surface-growth **forwarding** (the GOSTI2 follow-up
//! that lifted the binding's PR-5 fail-closed guards once gosti's crud surface
//! grew): `create_vm` forwards `--user-data <path>` (cloud-init) and
//! `--ssh-user <user>`; `exec` forwards `--cwd`/`--run-as`/`--timeout`; a
//! backend-aware `backend-unavailable` (exit 4) on `--user-data` maps to
//! [`VmError::NotAvailable`]; and `--mount` stays fail-closed in the binding.
//!
//! # Why a stub, not a mock object
//!
//! Per the workspace policy ("mock as little as possible; run against real
//! filesystem and compiler boundaries"), this gate does **not** mock the
//! orchestrator or intercept the subprocess in-process. It exercises the exact
//! production code path — [`GostiOrchestrator`] spawns a real child process,
//! captures its real stdout, and reads its real exit code. The only substitute
//! is the *binary at the far end of the pipe*: instead of the Nim `vm-harness`
//! (which would need a hypervisor), the test writes a small `#!/bin/sh` script
//! that emits the frozen CRUD JSON envelope (`crud.nim` / `docs/design.md §8`)
//! and the frozen per-kind exit code for the requested verb. That is the
//! narrowest possible fake: it stands in only for gosti's *transport surface*
//! (argv in, one JSON line + exit code out), which is precisely the contract
//! this binding is responsible for parsing. No hypervisor, no network.
//!
//! The stub is a POSIX shell script, so the mechanism is `#[cfg(unix)]`. A
//! Windows stub (a `.cmd`/`.ps1` twin) is a follow-up; the binding itself is
//! platform-neutral.

#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};

use ah_vm::backends::gosti::GostiOrchestrator;
use ah_vm::{ExecOptions, VmError, VmOrchestrator, VmState};

/// Write an executable `vm-harness` stub into `dir` whose behaviour is the
/// `case`-body `script` (a shell snippet that inspects `$2` = the crud verb and
/// prints one JSON line + `exit <code>`). Returns the stub's path.
fn write_stub(dir: &Path, script: &str) -> PathBuf {
    let path = dir.join("vm-harness");
    // `$1` is always `crud`; `$2` is the verb. The body decides the rest.
    let contents = format!("#!/bin/sh\nverb=\"$2\"\n{script}\n");
    // Written in a forked child, so no descriptor open for writing can be
    // inherited by a process another test thread spawns, which would make the
    // stub's exec fail with ETXTBSY ("Text file busy").
    ah_test_process_tree::write_executable(&path, contents).expect("write stub");
    path
}

/// A stub that dispatches on the verb and prints the canned success envelope
/// for each, so a single binary can serve a full lifecycle drive.
///
/// For `create_vm` and `exec` the stub does not merely echo a reply — it
/// **asserts the exact argv** the binding built (flags for create, the
/// `--env … -- <cmd>` layout for exec) and exits non-zero with a distinctive
/// stderr on any mismatch. A future argv regression therefore fails the gate
/// instead of passing against a loose stub. `$*` is the whole `crud …` line.
const HAPPY_PATH_STUB: &str = r#"
case "$verb" in
  create_vm)
    expected="crud create_vm gate-vm --source-image noop-image --cpus 2 --memory-mb 4096 --disk-gb 20"
    if [ "$*" != "$expected" ]; then
      echo "GATE-ARGV-MISMATCH create_vm" >&2
      echo "  expected: $expected" >&2
      echo "  actual:   $*" >&2
      exit 2
    fi
    echo '{"ok":true,"verb":"'"$verb"'","data":{"vm":{"name":"gate-vm","backend":"noop","baseline":"gate-vm","state":"running","ssh":{"host":"10.0.0.5","port":2222,"user":"builder","auth":"keyfile"}}}}'
    ;;
  start_vm|stop_vm|get_vm)
    echo '{"ok":true,"verb":"'"$verb"'","data":{"vm":{"name":"gate-vm","backend":"noop","baseline":"gate-vm","state":"running","ssh":{"host":"10.0.0.5","port":2222,"user":"builder","auth":"keyfile"}}}}'
    ;;
  delete_vm)
    echo '{"ok":true,"verb":"delete_vm","data":{"name":"gate-vm","deleted":true,"state":"stopped"}}'
    ;;
  list_vms)
    echo '{"ok":true,"verb":"list_vms","data":{"vms":[{"name":"gate-vm","backend":"noop","baseline":"gate-vm","state":"running","ssh":null},{"name":"other","backend":"noop","baseline":"other","state":"stopped","ssh":null}]}}'
    ;;
  exec)
    expected="crud exec gate-vm --env K=V -- echo hello"
    if [ "$*" != "$expected" ]; then
      echo "GATE-ARGV-MISMATCH exec" >&2
      echo "  expected: $expected" >&2
      echo "  actual:   $*" >&2
      exit 2
    fi
    echo '{"ok":true,"verb":"exec","data":{"exit_code":7,"stdout":"hello out","stderr":"warn err","elapsed_ms":12}}'
    ;;
  copy_to_vm|copy_from_vm)
    echo '{"ok":true,"verb":"'"$verb"'","data":{"copied":true,"source":"'"$3"'","dest":"'"$4"'"}}'
    ;;
  ssh_endpoint)
    echo '{"ok":true,"verb":"ssh_endpoint","data":{"ssh":{"host":"192.168.5.10","port":22,"user":"root","auth":"password"}}}'
    ;;
  snapshot)
    echo '{"ok":true,"verb":"snapshot","data":{"snapshot":{"vm":"gate-vm","name":"snap1","id":"snap-id-42"}}}'
    ;;
  restore_snapshot)
    echo '{"ok":true,"verb":"restore_snapshot","data":{"vm":"gate-vm","snapshot":"snap1","restored":true}}'
    ;;
  list_snapshots)
    echo '{"ok":true,"verb":"list_snapshots","data":{"vm":"gate-vm","snapshots":["snap1","snap2"]}}'
    ;;
  *)
    echo '{"ok":false,"verb":"'"$verb"'","error":{"code":2,"kind":"bad-args","message":"unknown"}}'
    exit 2
    ;;
esac
exit 0
"#;

fn orch_for(script: &str) -> (tempfile::TempDir, GostiOrchestrator) {
    let dir = tempfile::tempdir().expect("tempdir");
    let stub = write_stub(dir.path(), script);
    let orch = GostiOrchestrator::with_binary(stub);
    (dir, orch)
}

#[test]
fn happy_path_every_method_parses() {
    let (_dir, orch) = orch_for(HAPPY_PATH_STUB);

    assert_eq!(orch.id(), "gosti");
    assert!(orch.is_available(), "the stub file must count as available");

    // create_vm → VmId is the logical name.
    let opts = ah_vm::VmCreateOptions {
        name: Some("gate-vm"),
        image: "noop-image",
        cpus: Some(2),
        memory_mb: Some(4096),
        disk_gb: Some(20),
        mounts: vec![],
        ssh_user: None,
        cloud_init: None,
    };
    let id = orch.create_vm(&opts).expect("create_vm");
    assert_eq!(id, "gate-vm");

    // lifecycle no-op verbs succeed.
    orch.start_vm(&id).expect("start_vm");
    orch.stop_vm(&id, true).expect("stop_vm");

    // get_vm parses VmInfo + SshEndpoint (keyfile → identity_file stays None).
    let info = orch.get_vm(&id).expect("get_vm");
    assert_eq!(info.name, "gate-vm");
    assert_eq!(info.id, "gate-vm");
    assert_eq!(info.state, VmState::Running);
    let ssh = info.ssh_endpoint.expect("ssh endpoint present");
    assert_eq!(ssh.host, "10.0.0.5");
    assert_eq!(ssh.port, 2222);
    assert_eq!(ssh.user, "builder");
    assert!(ssh.identity_file.is_none(), "wire carries only auth KIND");

    // list_vms parses the array, including a null ssh.
    let vms = orch.list_vms().expect("list_vms");
    assert_eq!(vms.len(), 2);
    assert!(vms.iter().any(|v| v.name == "other" && v.ssh_endpoint.is_none()));

    // exec: guest exit_code + stdout/stderr bytes come through the data object.
    let mut exec_opts = ExecOptions::default();
    exec_opts.env.insert("K", "V");
    let result = orch.exec(&id, &["echo", "hello"], &exec_opts).expect("exec");
    assert_eq!(result.exit_code, 7);
    assert_eq!(result.stdout, b"hello out");
    assert_eq!(result.stderr, b"warn err");

    // copy verbs succeed.
    orch.copy_to_vm(&id, Path::new("/host/f"), "/guest/f").expect("copy_to_vm");
    orch.copy_from_vm(&id, "/guest/f", Path::new("/host/f")).expect("copy_from_vm");

    // ssh_endpoint standalone.
    let ep = orch.ssh_endpoint(&id).expect("ssh_endpoint");
    assert_eq!(ep.host, "192.168.5.10");
    assert_eq!(ep.port, 22);
    assert_eq!(ep.user, "root");

    // snapshot verbs.
    assert_eq!(orch.snapshot(&id, "snap1").expect("snapshot"), "snap-id-42");
    orch.restore_snapshot(&id, "snap1").expect("restore_snapshot");
    assert_eq!(
        orch.list_snapshots(&id).expect("list_snapshots"),
        vec!["snap1".to_string(), "snap2".to_string()]
    );
}

/// Each frozen exit code must map to the documented [`VmError`] variant. The
/// stub echoes the matching error envelope and returns the code.
fn error_stub(code: i32, kind: &str) -> String {
    format!(
        r#"echo '{{"ok":false,"verb":"'"$verb"'","error":{{"code":{code},"kind":"{kind}","message":"synthetic {kind}"}}}}'
exit {code}"#
    )
}

#[test]
fn exit_code_3_maps_to_not_found() {
    let (_dir, orch) = orch_for(&error_stub(3, "not-found"));
    let err = orch.get_vm(&"missing".to_string()).expect_err("must fail");
    assert!(
        matches!(err, VmError::NotFound(ref msg) if msg.contains("synthetic not-found")),
        "got {err:?}"
    );
}

#[test]
fn exit_code_4_maps_to_not_available() {
    let (_dir, orch) = orch_for(&error_stub(4, "backend-unavailable"));
    let err = orch.list_vms().expect_err("must fail");
    assert!(matches!(err, VmError::NotAvailable("gosti")), "got {err:?}");
}

#[test]
fn exit_code_5_maps_to_operation_failed() {
    let (_dir, orch) = orch_for(&error_stub(5, "backend-error"));
    let err = orch.start_vm(&"gate-vm".to_string()).expect_err("must fail");
    assert!(
        matches!(err, VmError::OperationFailed(ref msg) if msg.contains("synthetic backend-error")),
        "got {err:?}"
    );
}

#[test]
fn exit_code_2_maps_to_operation_failed() {
    let (_dir, orch) = orch_for(&error_stub(2, "bad-args"));
    // A duplicate create is bad-args (2) on the wire; it surfaces as
    // OperationFailed (there is no distinct "already exists" code).
    let opts = ah_vm::VmCreateOptions {
        name: Some("dupe"),
        image: "noop",
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        mounts: vec![],
        ssh_user: None,
        cloud_init: None,
    };
    let err = orch.create_vm(&opts).expect_err("must fail");
    assert!(
        matches!(err, VmError::OperationFailed(ref msg) if msg.contains("synthetic bad-args")),
        "got {err:?}"
    );
}

#[test]
fn exit_code_1_maps_to_other() {
    let (_dir, orch) = orch_for(&error_stub(1, "internal"));
    let err = orch.delete_vm(&"gate-vm".to_string(), false).expect_err("must fail");
    assert!(
        matches!(err, VmError::Other(ref msg) if msg.contains("synthetic internal")),
        "got {err:?}"
    );
}

#[test]
fn missing_binary_maps_to_not_available() {
    // No stub written: the configured path does not exist.
    let orch = GostiOrchestrator::with_binary("/nonexistent/vm-harness-xyz");
    assert!(!orch.is_available());
    let err = orch.list_vms().expect_err("must fail");
    assert!(matches!(err, VmError::NotAvailable("gosti")), "got {err:?}");
}

#[test]
fn list_images_is_not_expressible() {
    let (_dir, orch) = orch_for(HAPPY_PATH_STUB);
    // The crud contract has no list_images verb; the binding fails closed
    // rather than reporting a false "no images" success.
    let err = orch.list_images().expect_err("must fail");
    assert!(matches!(err, VmError::NotAvailable("gosti")), "got {err:?}");
}

/// A stub that must NEVER be reached: it exits loudly for any verb. Used to
/// prove the fail-closed guards reject BEFORE any subprocess is spawned.
const NEVER_CALLED_STUB: &str = r#"
echo "GATE-STUB-SHOULD-NOT-BE-CALLED verb=$verb argv=$*" >&2
exit 99
"#;

/// A `create_vm` stub that scans argv for `--user-data <path>`, asserts the
/// value is a **readable file** (gosti reads it itself), and echoes success.
/// A missing/unreadable flag exits non-zero so a forwarding regression fails
/// the gate. Uses no shared env var, so it is safe under process- or
/// thread-parallel test runners.
const CREATE_REQUIRE_USER_DATA_STUB: &str = r#"
case "$verb" in
  create_vm)
    ud=""
    prev=""
    for a in "$@"; do
      case "$prev" in
        --user-data) ud="$a" ;;
      esac
      prev="$a"
    done
    if [ -z "$ud" ]; then
      echo "GATE: create_vm missing --user-data (argv: $*)" >&2
      exit 2
    fi
    if [ ! -r "$ud" ]; then
      echo "GATE: --user-data path not a readable file: $ud" >&2
      exit 2
    fi
    echo '{"ok":true,"verb":"create_vm","data":{"vm":{"name":"sandbox","backend":"libvirt","baseline":"sandbox","state":"running","ssh":null}}}'
    ;;
  *)
    echo '{"ok":false,"verb":"'"$verb"'","error":{"code":2,"kind":"bad-args","message":"unexpected"}}'
    exit 2
    ;;
esac
exit 0
"#;

#[test]
fn create_vm_forwards_cloud_init_user_data() {
    // The grown crud surface expresses cloud-init as `--user-data <path>`; the
    // binding forwards the caller's path directly (gosti reads the file). The
    // stub asserts the flag is present and points at a readable file.
    let (dir, orch) = orch_for(CREATE_REQUIRE_USER_DATA_STUB);
    // A real, readable user-data file the binding must forward by path.
    let user_data = dir.path().join("user-data.yaml");
    fs::write(&user_data, b"#cloud-config\nruncmd:\n  - echo hi\n").expect("write user-data");

    let opts = ah_vm::VmCreateOptions {
        name: Some("sandbox"),
        image: "noop",
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        mounts: vec![],
        ssh_user: None,
        cloud_init: Some(&user_data),
    };
    let id = orch.create_vm(&opts).expect("cloud-init create must be forwarded");
    assert_eq!(id, "sandbox");
}

#[test]
fn create_vm_forwards_ssh_user() {
    // `--ssh-user <user>` is accept-advisory in gosti; the binding forwards it.
    // The stub asserts the exact argv (no dynamic paths involved).
    const STUB: &str = r#"
case "$verb" in
  create_vm)
    expected="crud create_vm sandbox --source-image noop --ssh-user automation"
    if [ "$*" != "$expected" ]; then
      echo "GATE-ARGV-MISMATCH create_vm (ssh-user)" >&2
      echo "  expected: $expected" >&2
      echo "  actual:   $*" >&2
      exit 2
    fi
    echo '{"ok":true,"verb":"create_vm","data":{"vm":{"name":"sandbox","backend":"libvirt","baseline":"sandbox","state":"running","ssh":null}}}'
    ;;
  *)
    echo '{"ok":false,"verb":"'"$verb"'","error":{"code":2,"kind":"bad-args","message":"unexpected"}}'
    exit 2
    ;;
esac
exit 0
"#;
    let (_dir, orch) = orch_for(STUB);
    let opts = ah_vm::VmCreateOptions {
        name: Some("sandbox"),
        image: "noop",
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        mounts: vec![],
        ssh_user: Some("automation"),
        cloud_init: None,
    };
    let id = orch.create_vm(&opts).expect("ssh_user create must be forwarded");
    assert_eq!(id, "sandbox");
}

#[test]
fn create_vm_cloud_init_backend_unavailable_maps_to_not_available() {
    // gosti's backend-aware guard: a backend that builds no NoCloud seed
    // rejects `--user-data` with backend-unavailable (exit 4). That must
    // propagate as NotAvailable, never be swallowed into a false success.
    const STUB: &str = r#"
case "$verb" in
  create_vm)
    echo '{"ok":false,"verb":"create_vm","error":{"code":4,"kind":"backend-unavailable","message":"--user-data is not honored by the resolved gosti backend"}}'
    exit 4
    ;;
  *)
    echo '{"ok":false,"verb":"'"$verb"'","error":{"code":2,"kind":"bad-args","message":"unexpected"}}'
    exit 2
    ;;
esac
"#;
    let (dir, orch) = orch_for(STUB);
    let user_data = dir.path().join("user-data.yaml");
    fs::write(&user_data, b"#cloud-config\n").expect("write user-data");
    let opts = ah_vm::VmCreateOptions {
        name: Some("sandbox"),
        image: "noop",
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        mounts: vec![],
        ssh_user: None,
        cloud_init: Some(&user_data),
    };
    let err = orch.create_vm(&opts).expect_err("backend-unavailable must surface");
    assert!(matches!(err, VmError::NotAvailable("gosti")), "got {err:?}");
}

#[test]
fn create_vm_rejects_mounts_fail_closed() {
    let (_dir, orch) = orch_for(NEVER_CALLED_STUB);
    let host = tempfile::tempdir().expect("mount host dir");
    let mount = ah_vm::VmMount {
        name: "workspace",
        host_path: host.path(),
        guest_path: "/workspace",
        mode: ah_vm::VmMountMode::ReadWrite,
    };
    let opts = ah_vm::VmCreateOptions {
        name: Some("sandbox"),
        image: "noop",
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        mounts: vec![mount],
        ssh_user: None,
        cloud_init: None,
    };
    let err = orch.create_vm(&opts).expect_err("mounts must be rejected");
    assert!(
        matches!(err, VmError::OperationFailed(ref msg) if msg.contains("mounts")),
        "got {err:?}"
    );
}

#[test]
fn exec_forwards_cwd_user_timeout() {
    // The grown crud surface realises cwd/user/timeout as a portable guest-side
    // argv wrap: the binding forwards them as `--cwd`/`--run-as`/`--timeout`,
    // BEFORE the `--` guard. The stub asserts the exact argv layout.
    const STUB: &str = r#"
case "$verb" in
  exec)
    expected="crud exec gate-vm --cwd /srv --run-as root --timeout 5 -- ls -la"
    if [ "$*" != "$expected" ]; then
      echo "GATE-ARGV-MISMATCH exec (cwd/run-as/timeout)" >&2
      echo "  expected: $expected" >&2
      echo "  actual:   $*" >&2
      exit 2
    fi
    echo '{"ok":true,"verb":"exec","data":{"exit_code":0,"stdout":"ok","stderr":"","elapsed_ms":3}}'
    ;;
  *)
    echo '{"ok":false,"verb":"'"$verb"'","error":{"code":2,"kind":"bad-args","message":"unexpected"}}'
    exit 2
    ;;
esac
exit 0
"#;
    let (_dir, orch) = orch_for(STUB);
    let opts = ExecOptions {
        cwd: Some("/srv"),
        user: Some("root"),
        timeout: Some(std::time::Duration::from_secs(5)),
        ..Default::default()
    };
    let result = orch
        .exec(&"gate-vm".to_string(), &["ls", "-la"], &opts)
        .expect("exec must forward cwd/run-as/timeout");
    assert_eq!(result.exit_code, 0);
    assert_eq!(result.stdout, b"ok");
}

#[test]
fn exec_timeout_rounds_subsecond_up() {
    // gosti's `--timeout <sec>` is whole seconds; a sub-second deadline must
    // round UP to 1 so it is never silently dropped to "no timeout" (0).
    const STUB: &str = r#"
case "$verb" in
  exec)
    expected="crud exec gate-vm --timeout 1 -- true"
    if [ "$*" != "$expected" ]; then
      echo "GATE-ARGV-MISMATCH exec (subsecond timeout)" >&2
      echo "  expected: $expected" >&2
      echo "  actual:   $*" >&2
      exit 2
    fi
    echo '{"ok":true,"verb":"exec","data":{"exit_code":0,"stdout":"","stderr":"","elapsed_ms":1}}'
    ;;
  *)
    echo '{"ok":false,"verb":"'"$verb"'","error":{"code":2,"kind":"bad-args","message":"unexpected"}}'
    exit 2
    ;;
esac
exit 0
"#;
    let (_dir, orch) = orch_for(STUB);
    let opts = ExecOptions {
        timeout: Some(std::time::Duration::from_millis(500)),
        ..Default::default()
    };
    orch.exec(&"gate-vm".to_string(), &["true"], &opts)
        .expect("sub-second timeout must round up to 1s");
}

/// N1: confirm the exec argv is `--`-guarded even with an empty env — the `--`
/// separator is mandatory so gosti treats every command token as argv, never
/// as a flag. The stub asserts the exact layout and fails otherwise.
#[test]
fn exec_argv_is_double_dash_guarded() {
    const STUB: &str = r#"
case "$verb" in
  exec)
    expected="crud exec myvm -- ls -la /"
    if [ "$*" != "$expected" ]; then
      echo "GATE-ARGV-MISMATCH exec (double-dash guard)" >&2
      echo "  expected: $expected" >&2
      echo "  actual:   $*" >&2
      exit 2
    fi
    echo '{"ok":true,"verb":"exec","data":{"exit_code":0,"stdout":"","stderr":"","elapsed_ms":1}}'
    ;;
  *)
    echo '{"ok":false,"verb":"'"$verb"'","error":{"code":2,"kind":"bad-args","message":"unexpected"}}'
    exit 2
    ;;
esac
exit 0
"#;
    let (_dir, orch) = orch_for(STUB);
    let result = orch
        .exec(
            &"myvm".to_string(),
            &["ls", "-la", "/"],
            &ExecOptions::default(),
        )
        .expect("exec with empty env must still build a --guarded argv");
    assert_eq!(result.exit_code, 0);
}
