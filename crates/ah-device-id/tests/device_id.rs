// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Verification tests for Fleet Connect **M0** — device identity
//! (`specs/Executor-Enrollment.md` §2.4.3,
//! `milestones/Fleet-Connect.milestones.org` M0).
//!
//! @tag fleet-connect
//! @spec specs/Executor-Enrollment.md#243-device-identity
//!
//! These live in `tests/` rather than in a `#[cfg(test)] mod tests` because
//! `test_device_id_is_stable_across_processes` must spawn the
//! `device_id_probe` binary, and Cargo only exports `CARGO_BIN_EXE_<name>` to
//! integration-test and benchmark targets.
//!
//! Every environmental input is injected (`DeviceIdentity::for_test`, the
//! probe's `--machine-id-file` / `--os-user-id` / `--state-dir` flags), so no
//! test here reads `/etc/machine-id`, shells out to `ioreg`, or writes into a
//! real state directory.

use ah_process_output::ReliableOutput;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use ah_device_id::{
    DEVICE_ID_HEX_LEN, DeviceId, DeviceIdentity, MachineIdSource, default_device_name, os_user_id,
    resolve_device_name,
};

/// Per-test log file (AGENTS.md test-output convention): the full narrative
/// goes to disk, the console stays quiet on success, and a failure prints the
/// log's path and size so it can be opened directly.
struct TestLog {
    path: PathBuf,
    file: fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time")
            .as_nanos();
        let dir = PathBuf::from("target/test-logs/ah-device-id");
        fs::create_dir_all(&dir).expect("create device-id test log dir");
        let path = dir.join(format!("{name}-{}-{stamp}.log", std::process::id()));
        let mut file = fs::File::create(&path).expect("create device-id test log");
        writeln!(file, "test={name}").expect("write device-id test log header");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write device-id test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let _ = self.file.flush();
            let size = fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "test log available at {} ({} bytes)",
                self.path.display(),
                size
            );
        }
    }
}

/// One `device_id_probe` invocation, i.e. one genuinely independent OS process.
struct ProbeOutput {
    device_id: String,
    device_name: String,
}

fn run_probe(log: &mut TestLog, args: &[&str]) -> ProbeOutput {
    let exe = env!("CARGO_BIN_EXE_device_id_probe");
    let output = Command::new(exe).args(args).reliable_output().expect("spawn device_id_probe");
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    log.record(format!(
        "probe args={args:?} status={:?}\n--- stdout ---\n{stdout}--- stderr ---\n{stderr}",
        output.status
    ));
    assert!(
        output.status.success(),
        "device_id_probe {args:?} failed: {stderr}"
    );

    let field = |key: &str| -> String {
        stdout
            .lines()
            .find_map(|line| line.strip_prefix(key))
            .unwrap_or_else(|| panic!("probe output has no {key} line; got:\n{stdout}"))
            .trim()
            .to_string()
    };
    ProbeOutput {
        device_id: field("device-id="),
        device_name: field("device-name="),
    }
}

fn write_machine_id(dir: &Path, name: &str, value: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, format!("{value}\n")).expect("write machine-id fixture");
    path
}

/// M0 verification: "Two independent process invocations on the same host
/// derive byte-identical device ids; a different OS user on the same host
/// derives a different one."
///
/// The two invocations are real `fork`+`exec`s of `device_id_probe`, not two
/// calls in one process: a memoised per-process random value would satisfy the
/// latter and still be a broken device identity.
#[test]
fn test_device_id_is_stable_across_processes() {
    let mut log = TestLog::new("test_device_id_is_stable_across_processes");
    let tmp = tempfile::tempdir().expect("tempdir");
    let machine_id = write_machine_id(tmp.path(), "machine-id", "9f2c4d1e6a7b8c9d0e1f2a3b4c5d6e7f");
    let state_dir = tmp.path().join("state");
    let machine_id = machine_id.to_str().expect("utf-8 fixture path");
    let state_dir_arg = state_dir.to_str().expect("utf-8 state dir");

    let alice = [
        "--machine-id-file",
        machine_id,
        "--os-user-id",
        "1000",
        "--state-dir",
        state_dir_arg,
    ];
    let first = run_probe(&mut log, &alice);
    let second = run_probe(&mut log, &alice);
    log.record(format!(
        "first={} second={}",
        first.device_id, second.device_id
    ));
    assert_eq!(
        first.device_id, second.device_id,
        "two independent processes on the same host must derive byte-identical device ids"
    );
    assert_eq!(
        first.device_id.len(),
        DEVICE_ID_HEX_LEN,
        "the id is 128 bits rendered as hex"
    );

    // A second OS user on the *same* host (same machine id) is a distinct
    // fleet member and must get a distinct id.
    let bob = [
        "--machine-id-file",
        machine_id,
        "--os-user-id",
        "1001",
        "--state-dir",
        state_dir_arg,
    ];
    let other_user = run_probe(&mut log, &bob);
    log.record(format!("other_user={}", other_user.device_id));
    assert_ne!(
        first.device_id, other_user.device_id,
        "a different OS user on the same host must derive a different device id"
    );

    // The in-process library path and the subprocess must agree, so the
    // cross-process guarantee above really covers `DeviceIdentity::resolve`.
    let in_process = DeviceIdentity::for_test(
        MachineIdSource::File(PathBuf::from(machine_id)),
        "1000",
        state_dir.join("device-id"),
    )
    .resolve()
    .expect("resolve in-process");
    log.record(format!("in_process={in_process}"));
    assert_eq!(in_process.as_str(), first.device_id);

    // The machine id was readable throughout, so the random fallback must
    // never have been written.
    assert!(
        !state_dir.join("device-id").exists(),
        "the persisted fallback must not be created when a machine id is readable"
    );

    // The human-facing device name rides alongside but is *not* an identity:
    // it defaults to the hostname, `--device-name` overrides it, and neither
    // choice moves the id.
    assert_eq!(
        first.device_name,
        default_device_name(),
        "the device name must default to the hostname"
    );
    let renamed = run_probe(
        &mut log,
        &[
            "--machine-id-file",
            machine_id,
            "--os-user-id",
            "1000",
            "--state-dir",
            state_dir_arg,
            "--device-name",
            "Sunset Ridge Laptop",
        ],
    );
    log.record(format!(
        "renamed: id={} name={}",
        renamed.device_id, renamed.device_name
    ));
    assert_eq!(renamed.device_name, "Sunset Ridge Laptop");
    assert_eq!(
        renamed.device_id, first.device_id,
        "renaming the device must not change its identity"
    );
}

/// M0 verification: "With the platform machine-id source unreadable, the id is
/// generated once, persisted 0600, and reused verbatim on the next call."
#[test]
fn test_device_id_falls_back_to_persisted_random() {
    let mut log = TestLog::new("test_device_id_falls_back_to_persisted_random");
    let tmp = tempfile::tempdir().expect("tempdir");
    let state_dir = tmp.path().join("state").join("agent-harbor");
    let fallback = state_dir.join("device-id");

    let identity = DeviceIdentity::for_test(MachineIdSource::Unavailable, "1000", fallback.clone());
    assert_eq!(identity.fallback_path(), fallback.as_path());

    let generated = identity.resolve().expect("first resolve generates");
    log.record(format!("generated={generated}"));
    assert!(
        fallback.exists(),
        "the fallback id must be persisted on first use"
    );

    let on_disk = fs::read_to_string(&fallback).expect("read persisted fallback");
    log.record(format!("on_disk={on_disk:?}"));
    assert_eq!(
        on_disk.trim(),
        generated.as_str(),
        "the file must hold exactly the id that was handed out"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(&fallback).expect("stat fallback").permissions().mode() & 0o777;
        log.record(format!("mode={mode:o}"));
        assert_eq!(mode, 0o600, "the persisted device id must be owner-only");
    }

    // Reused verbatim by a fresh resolver...
    let reused = DeviceIdentity::for_test(MachineIdSource::Unavailable, "1000", fallback.clone())
        .resolve()
        .expect("second resolve reuses");
    log.record(format!("reused={reused}"));
    assert_eq!(
        reused, generated,
        "the persisted id must be reused verbatim"
    );
    assert_eq!(
        fs::read_to_string(&fallback).expect("re-read persisted fallback"),
        on_disk,
        "a reuse must not rewrite the file"
    );

    // ...and by a separate process, which is the case that actually matters
    // (a daemon restart).
    let across_process = run_probe(
        &mut log,
        &[
            "--no-machine-id",
            "--os-user-id",
            "1000",
            "--state-dir",
            state_dir.to_str().expect("utf-8 state dir"),
        ],
    );
    log.record(format!("across_process={}", across_process.device_id));
    assert_eq!(
        across_process.device_id,
        generated.as_str(),
        "a later process must read back the persisted fallback rather than minting a new one"
    );

    // Two hosts that both fall back must not collide: the fallback is random,
    // not a constant.
    let other_state = tmp.path().join("other").join("agent-harbor");
    let other = DeviceIdentity::for_test(
        MachineIdSource::Unavailable,
        "1000",
        other_state.join("device-id"),
    )
    .resolve()
    .expect("resolve for a second fallback host");
    log.record(format!("other_host={other}"));
    assert_ne!(
        other, generated,
        "the fallback must be random per state directory, not a fixed value"
    );
}

/// M0 verification: "Device ids for two hosts with identical hostname and
/// username differ, and no plaintext hostname or username appears in the
/// rendered id."
#[test]
fn test_device_id_is_not_derivable_from_hostname_or_user() {
    let mut log = TestLog::new("test_device_id_is_not_derivable_from_hostname_or_user");
    let tmp = tempfile::tempdir().expect("tempdir");

    // Two hosts that a human could not tell apart: same display name, same
    // login. Only the OS-assigned machine id differs.
    const SHARED_HOSTNAME: &str = "dev-laptop";
    const SHARED_USERNAME: &str = "devuser";
    let host_a = write_machine_id(
        tmp.path(),
        "machine-id-a",
        "aaaaaaaabbbbbbbbccccccccdddddddd",
    );
    let host_b = write_machine_id(
        tmp.path(),
        "machine-id-b",
        "11111111222222223333333344444444",
    );

    let resolve = |machine_id: &Path| {
        DeviceIdentity::for_test(
            MachineIdSource::File(machine_id.to_path_buf()),
            SHARED_USERNAME,
            tmp.path().join("unused-fallback").join("device-id"),
        )
        .resolve()
        .expect("resolve")
    };
    let id_a = resolve(&host_a);
    let id_b = resolve(&host_b);
    log.record(format!("id_a={id_a} id_b={id_b}"));
    assert_ne!(
        id_a, id_b,
        "two hosts sharing a hostname and a username must still get distinct device ids"
    );

    // The device *name* is display metadata only (§2.4.3), so naming both
    // hosts identically must not have made them identical above.
    assert_eq!(resolve_device_name(Some(SHARED_HOSTNAME)), SHARED_HOSTNAME);

    // No plaintext leak. `SHARED_HOSTNAME`/`SHARED_USERNAME` both contain
    // characters outside `[0-9a-f]`, so their absence from a hex rendering is
    // structural rather than a coincidence of this particular digest.
    for id in [&id_a, &id_b] {
        for secret in [SHARED_HOSTNAME, SHARED_USERNAME] {
            assert!(
                !id.as_str().contains(secret),
                "device id {id} leaks {secret:?} in plaintext"
            );
        }
        assert!(
            !id.as_str().contains("aaaaaaaabbbbbbbb"),
            "device id {id} leaks the machine id in plaintext"
        );
    }

    // The same must hold for the real host this suite is running on: neither
    // the live hostname nor the live login name is an input to the derivation,
    // so neither can appear in the output.
    let real_hostname = default_device_name();
    let real_login = login_name();
    let real_user = os_user_id().expect("the test host must report an OS user id");
    let real_id = DeviceIdentity::for_test(
        MachineIdSource::File(host_a.clone()),
        real_user.clone(),
        tmp.path().join("unused-fallback").join("device-id"),
    )
    .resolve()
    .expect("resolve with the live OS user id");
    log.record(format!(
        "real_hostname={real_hostname} real_login={real_login} real_user={real_user} \
         real_id={real_id}"
    ));
    for secret in [&real_hostname, &real_login] {
        assert!(
            !real_id.as_str().contains(&secret.to_ascii_lowercase()),
            "device id {real_id} leaks {secret:?} in plaintext"
        );
    }

    // The rendering is exactly the truncated digest of the two spec inputs —
    // nothing is appended that could carry a plaintext field, so there is no
    // room for the hostname or the login name to ride along.
    assert_eq!(
        real_id,
        DeviceId::derive("aaaaaaaabbbbbbbbccccccccdddddddd", &real_user),
        "the rendered id must be exactly blake3(machine_id ‖ os_user_id ‖ domain)[..16]"
    );
    assert_eq!(real_id.as_str().len(), DEVICE_ID_HEX_LEN);
}

/// The human login name of the account running the suite. Only used as a
/// plaintext-leak canary; the derivation itself never sees it.
fn login_name() -> String {
    for var in ["USER", "LOGNAME", "USERNAME"] {
        if let Ok(value) = std::env::var(var) {
            if !value.is_empty() {
                return value;
            }
        }
    }
    // No login name in the environment (some CI sandboxes): fall back to the
    // OS user id so the assertion still has something to check.
    os_user_id().expect("the test host must report an OS user id")
}
