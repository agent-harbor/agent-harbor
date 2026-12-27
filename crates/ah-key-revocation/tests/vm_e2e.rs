// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The target tests of KBR-M2 and KBR-M9
//! (milestones/Sandboxing/Key-Broker.milestones.org): the checks of one NixOS
//! VM run
//! (`nix/nixos-modules/tests/ah-key-revocation-target-test.nix`).
//!
//! It runs sshd, accounts and system units, so it runs only inside a
//! disposable VM. It is `#[ignore]`d because it needs `/dev/kvm` and
//! `nix-build`:
//!
//! ```text
//! cargo nextest run -p ah-key-revocation --features target --run-ignored only
//! ```
//!
//! The VM is built from this test binary's own fetcher. Its checks are
//! written to a log under `target/test-logs/ah-key-revocation-vm/`.

#![cfg(target_os = "linux")]
// A test harness on a development machine: it reads `ldd`'s short output.
#![allow(clippy::disallowed_methods)]

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root")
}

fn run_dir() -> PathBuf {
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo_root().join("target"));
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    let dir = target
        .join("test-logs")
        .join("ah-key-revocation-vm")
        .join(format!("run-{stamp}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("log directory");
    dir
}

/// The store paths a dynamically linked binary needs at run time.
fn runtime_store_paths(binary: &Path) -> BTreeSet<String> {
    let output = Command::new("ldd").arg(binary).output().expect("ldd");
    assert!(output.status.success(), "ldd {} failed", binary.display());
    String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .filter_map(|word| {
            let name = word.strip_prefix("/nix/store/")?.split('/').next()?;
            Some(format!("/nix/store/{name}"))
        })
        .collect()
}

/// The VM run every test here reads (one derivation, built once and then
/// taken from the store): the build log and the checks it
/// recorded, or why it did not run.
struct VmRun {
    dir: PathBuf,
    build_log: PathBuf,
    results: String,
}

fn vm_run() -> &'static Result<VmRun, String> {
    static RUN: std::sync::OnceLock<Result<VmRun, String>> = std::sync::OnceLock::new();
    RUN.get_or_init(build_and_run)
}

fn build_and_run() -> Result<VmRun, String> {
    let fetch = Path::new(env!("CARGO_BIN_EXE_ah-key-revocation-fetch"));
    let libraries = runtime_store_paths(fetch);
    let dir = run_dir();
    let build_log = dir.join("nix-build.log");
    let out_link = dir.join("result");
    let repo = repo_root();
    let log_file =
        std::fs::File::create(&build_log).map_err(|error| format!("build log: {error}"))?;
    let status = Command::new("nix-build")
        .args(["--option", "experimental-features", "nix-command flakes"])
        .arg(repo.join("nix/nixos-modules/tests/ah-key-revocation-target-test.nix"))
        .arg("--arg")
        .arg("repo")
        .arg(&repo)
        .arg("--arg")
        .arg("fetchBinary")
        .arg(fetch)
        .arg("--arg")
        .arg("runtimeLibraryPath")
        .arg(format!(
            "[ {} ]",
            libraries.into_iter().collect::<Vec<_>>().join(" ")
        ))
        .arg("--out-link")
        .arg(&out_link)
        .stdout(log_file.try_clone().map_err(|error| format!("build log: {error}"))?)
        .stderr(log_file)
        .status()
        .map_err(|error| format!("nix-build: {error}"))?;
    if !status.success() {
        return Err(format!(
            "the VM test did not run ({status}); log: {}",
            build_log.display()
        ));
    }
    let results = std::fs::read_to_string(out_link.join("results.tsv"))
        .map_err(|error| format!("results.tsv: {error}"))?;
    Ok(VmRun {
        dir,
        build_log,
        results,
    })
}

/// Pass when the VM recorded checks for `test` and every one of them, and
/// every harness check, passed. Writes this test's own log either way.
fn assert_vm_test(test: &str) {
    let run = match vm_run() {
        Ok(run) => run,
        Err(error) => panic!("{test}: {error}"),
    };
    let mut log = String::new();
    let mut recorded = 0;
    let mut failed = Vec::new();
    for line in run.results.lines().filter(|line| !line.is_empty()) {
        let fields: Vec<&str> = line.splitn(4, '\t').collect();
        let [line_test, name, verdict, detail] = fields[..] else {
            failed.push(format!("  unreadable line: {line}"));
            continue;
        };
        let mine = line_test == test;
        let harness = name.starts_with("harness");
        if !mine && !harness {
            continue;
        }
        let _ = writeln!(log, "{verdict} {line_test}: {name}\n    {detail}");
        if mine {
            recorded += 1;
        }
        if verdict != "PASS" {
            let detail: String = detail.chars().take(400).collect();
            failed.push(format!("  FAIL {line_test}: {name}\n    {detail}"));
        }
    }
    let checks_log = run.dir.join(format!("{test}.checks.log"));
    std::fs::write(&checks_log, &log).expect("checks log");
    assert!(
        recorded > 0 && failed.is_empty(),
        "{test}: {recorded} checks recorded, {} failed\n{}\nlog: {}\nbuild log: {}",
        failed.len(),
        failed.join("\n"),
        checks_log.display(),
        run.build_log.display()
    );
}

#[test]
#[ignore = "boots a NixOS VM: needs /dev/kvm and nix-build"]
fn e2e_damaged_revocation_list_never_locks_out_a_target() {
    assert_vm_test("e2e_damaged_revocation_list_never_locks_out_a_target");
}

#[test]
#[ignore = "boots a NixOS VM: needs /dev/kvm and nix-build"]
fn e2e_block_with_disconnect_ends_open_connections() {
    assert_vm_test("e2e_block_with_disconnect_ends_open_connections");
}

#[test]
#[ignore = "boots a NixOS VM: needs /dev/kvm and nix-build"]
fn e2e_a_forged_login_line_ends_nobody() {
    assert_vm_test("e2e_a_forged_login_line_ends_nobody");
}

#[test]
#[ignore = "boots a NixOS VM: needs /dev/kvm and nix-build"]
fn e2e_a_damaged_revocation_file_is_put_back() {
    assert_vm_test("e2e_a_damaged_revocation_file_is_put_back");
}

#[test]
#[ignore = "boots a NixOS VM: needs /dev/kvm and nix-build"]
fn e2e_a_listener_that_logs_to_stderr_survives() {
    assert_vm_test("e2e_a_listener_that_logs_to_stderr_survives");
}

#[test]
#[ignore = "boots a NixOS VM: needs /dev/kvm and nix-build"]
fn e2e_a_socket_activated_connection_ends_too() {
    assert_vm_test("e2e_a_socket_activated_connection_ends_too");
}

#[test]
#[ignore = "boots a NixOS VM: needs /dev/kvm and nix-build"]
fn e2e_target_applies_another_authority_s_entries_under_its_ca() {
    assert_vm_test("e2e_target_applies_another_authority_s_entries_under_its_ca");
}

#[test]
#[ignore = "boots a NixOS VM: needs /dev/kvm and nix-build"]
fn e2e_sshd_trusts_a_ca_only_once_its_list_is_in() {
    assert_vm_test("e2e_sshd_trusts_a_ca_only_once_its_list_is_in");
}
