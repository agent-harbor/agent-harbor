// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Regression coverage for sharing one Cargo target across checkout roots.

#![cfg(unix)]

use ah_process_output::ReliableOutput;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let directory = ah_test_paths::target_dir()
            .join("test-logs")
            .join("ah-test-paths")
            .join("worktree-target-isolation");
        fs::create_dir_all(&directory).expect("create worktree isolation test log directory");
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock predates Unix epoch")
            .as_nanos();
        let path = directory.join(format!("{name}-{}-{nonce}.log", std::process::id()));
        let file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .expect("create unique worktree isolation test log");
        Self { path, file }
    }

    fn record_output(&mut self, label: &str, output: &Output) {
        writeln!(self.file, "[{label}] status={}", output.status)
            .expect("write command status to test log");
        writeln!(self.file, "[{label}] stdout:").expect("write stdout header to test log");
        self.file.write_all(&output.stdout).expect("write command stdout to test log");
        writeln!(self.file, "\n[{label}] stderr:").expect("write stderr header to test log");
        self.file.write_all(&output.stderr).expect("write command stderr to test log");
        writeln!(self.file).expect("finish command output in test log");
        self.file.flush().expect("flush worktree isolation test log");
    }

    fn record_file(&mut self, label: &str, path: &Path) {
        writeln!(self.file, "[{label}] file={}", path.display())
            .expect("write file label to test log");
        let contents = fs::read(path)
            .unwrap_or_else(|error| panic!("read recorded file {}: {error}", path.display()));
        self.file.write_all(&contents).expect("write file contents to test log");
        writeln!(self.file).expect("finish recorded file in test log");
        self.file.flush().expect("flush worktree isolation test log");
    }

    fn fail(&mut self, message: impl AsRef<str>) -> ! {
        writeln!(self.file, "FAIL: {}", message.as_ref()).ok();
        self.file.flush().ok();
        let size = fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
        panic!(
            "{}; log={} ({size} bytes)",
            message.as_ref(),
            self.path.display()
        );
    }
}

fn write_project(root: &Path, dependency: &Path, fixture: &str) {
    fs::create_dir_all(root.join("src")).expect("create fixture project source directory");
    fs::write(
        root.join("Cargo.toml"),
        format!(
            "[package]\nname = \"checkout-path-probe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\nshared-probe = {{ path = {:?} }}\n",
            dependency
        ),
    )
    .expect("write fixture project manifest");
    fs::write(
        root.join("src/main.rs"),
        r#"fn main() {
    println!(
        "{}|{}|{}",
        env!("CARGO_MANIFEST_DIR"),
        include_str!("../fixture.txt").trim(),
        shared_probe::marker(),
    );
}
"#,
    )
    .expect("write fixture project source");
    fs::write(root.join("fixture.txt"), fixture).expect("write fixture project data");
}

fn copy_runner_scripts(workspace: &Path, root: &Path) {
    let scripts = root.join("scripts");
    fs::create_dir_all(scripts.join("lib")).expect("create fixture scripts directory");
    // This inventory must mirror every file the runner scripts source: nix-env.sh
    // sources lib/suid-wrappers-path.sh, so a fixture without it fails the
    // nested build with "No such file or directory" instead of testing target
    // isolation. Keep the list explicit so the next sourced file breaks loudly.
    for name in [
        "nix-env.sh",
        "rustc-workspace-wrapper.sh",
        "lib/suid-wrappers-path.sh",
    ] {
        let source = workspace.join("scripts").join(name);
        fs::copy(&source, scripts.join(name)).unwrap_or_else(|error| {
            panic!("copy {} into fixture checkout: {error}", source.display())
        });
    }
}

fn write_outer_rustc_wrapper(path: &Path) {
    fs::write(
        path,
        r#"#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$1" >> "$OUTER_RUSTC_WRAPPER_LOG"
exec "$@"
"#,
    )
    .expect("write outer rustc wrapper");
    let mut permissions = fs::metadata(path).expect("stat outer rustc wrapper").permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(path, permissions).expect("make outer rustc wrapper executable");
}

fn run_project(
    root: &Path,
    shared_target: &Path,
    outer_wrapper: &Path,
    log: &mut TestLog,
    label: &str,
) -> Output {
    let outer_wrapper_log = root.join("outer-rustc-wrapper.log");
    let output = Command::new(root.join("scripts/nix-env.sh"))
        .args(["-c", "cargo run --verbose"])
        .current_dir(root.join("src"))
        .env("IN_NIX_SHELL", "1")
        .env("AH_NIX_ENV_REENTERED", "1")
        .env("CARGO_TARGET_DIR", shared_target)
        .env("RUSTC_WRAPPER", outer_wrapper)
        .env("OUTER_RUSTC_WRAPPER_LOG", &outer_wrapper_log)
        // The checkout entry script must replace a wrapper inherited from a
        // different worktree, which is how the original contamination arose.
        .env(
            "RUSTC_WORKSPACE_WRAPPER",
            "/definitely/not/the/active/worktree/rustc-wrapper",
        )
        .reliable_output()
        .expect("run synthetic fixture project through nix-env.sh");
    log.record_output(label, &output);
    if outer_wrapper_log.exists() {
        log.record_file(&format!("{label}-outer-wrapper"), &outer_wrapper_log);
    }
    output
}

/// Two source roots with identical package identity share one target directory.
///
/// Without the checkout-local `RUSTC_WORKSPACE_WRAPPER`, Cargo reports the
/// second package as fresh and runs the first checkout's binary, including its
/// baked `CARGO_MANIFEST_DIR` and `include_str!` fixture. The wrapper must
/// isolate those workspace artifacts while the common non-member dependency
/// remains fresh on the second build.
#[test]
fn shared_target_uses_active_checkout_compile_time_paths() {
    let mut log = TestLog::new("shared-target-uses-active-checkout-paths");
    let scratch = tempfile::tempdir().expect("create worktree isolation scratch directory");
    let first = scratch.path().join("checkout one with spaces");
    let second = scratch.path().join("checkout two with spaces");
    let dependency = scratch.path().join("shared dependency with spaces");
    let shared_target = scratch.path().join("shared target with spaces");
    let outer_wrapper = scratch.path().join("outer rustc wrapper with spaces.sh");
    write_outer_rustc_wrapper(&outer_wrapper);

    fs::create_dir_all(dependency.join("src")).expect("create shared dependency source directory");
    fs::write(
        dependency.join("Cargo.toml"),
        "[package]\nname = \"shared-probe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .expect("write shared dependency manifest");
    fs::write(
        dependency.join("src/lib.rs"),
        "pub fn marker() -> &'static str { \"shared-dependency\" }\n",
    )
    .expect("write shared dependency source");

    // Materialize both roots before either build so their source mtimes are
    // older than the first artifact, matching real worktree reuse.
    write_project(&first, &dependency, "fixture-one\n");
    write_project(&second, &dependency, "fixture-two\n");
    let workspace = ah_test_paths::workspace_root();
    copy_runner_scripts(workspace, &first);
    copy_runner_scripts(workspace, &second);

    let first_output = run_project(
        &first,
        &shared_target,
        &outer_wrapper,
        &mut log,
        "checkout-one",
    );
    if !first_output.status.success() {
        log.fail("first checkout build failed");
    }
    let first_stdout = String::from_utf8_lossy(&first_output.stdout);
    let expected_first = format!("{}|fixture-one|shared-dependency", first.display());
    if first_stdout.trim() != expected_first {
        log.fail(format!(
            "first checkout emitted unexpected compile-time path: {:?}",
            first_stdout.trim()
        ));
    }

    let second_output = run_project(
        &second,
        &shared_target,
        &outer_wrapper,
        &mut log,
        "checkout-two",
    );
    if !second_output.status.success() {
        log.fail("second checkout build failed");
    }
    let second_stdout = String::from_utf8_lossy(&second_output.stdout);
    let expected_second = format!("{}|fixture-two|shared-dependency", second.display());
    if second_stdout.trim() != expected_second {
        log.fail(format!(
            "shared target reused another checkout's compile-time path: {:?}",
            second_stdout.trim()
        ));
    }

    let second_stderr = String::from_utf8_lossy(&second_output.stderr);
    if !second_stderr.contains("Fresh shared-probe v0.1.0") {
        log.fail("second build did not reuse the safe shared dependency artifact");
    }
    if !second_stderr.contains("Compiling checkout-path-probe v0.1.0") {
        log.fail("second workspace package was not reported as compiling");
    }
    if second_stderr.contains("Fresh checkout-path-probe v0.1.0") {
        log.fail("second workspace package was incorrectly reported fresh");
    }

    let expected_wrapper = fs::canonicalize(second.join("scripts/rustc-workspace-wrapper.sh"))
        .expect("canonicalize second checkout wrapper");
    let expected_wrapper_text = expected_wrapper.to_string_lossy();
    let outer_wrapper_log = fs::read_to_string(second.join("outer-rustc-wrapper.log"))
        .expect("read second outer wrapper log");
    if !outer_wrapper_log.lines().any(|line| line == expected_wrapper_text) {
        log.fail(format!(
            "RUSTC_WRAPPER was not nested around the active workspace wrapper {}",
            expected_wrapper.display()
        ));
    }
    if second_stderr.contains("/definitely/not/the/active/worktree/rustc-wrapper") {
        log.fail("second build retained the inherited stale workspace wrapper");
    }
}

/// The shebang test route must establish the same canonical wrapper boundary
/// when invoked from a subdirectory through a symlinked checkout spelling.
#[test]
fn runner_route_exports_canonical_checkout_wrapper() {
    let mut log = TestLog::new("runner-route-exports-canonical-wrapper");
    let workspace = fs::canonicalize(ah_test_paths::workspace_root())
        .expect("canonicalize active workspace root");
    let wrapper = workspace.join("scripts/rustc-workspace-wrapper.sh");

    let mode = fs::metadata(&wrapper).expect("stat workspace wrapper").permissions().mode();
    if mode & 0o111 == 0 {
        log.fail(format!(
            "workspace wrapper is not executable: {}",
            wrapper.display()
        ));
    }

    let missing_command = Command::new(&wrapper)
        .reliable_output()
        .expect("invoke workspace wrapper without rustc command");
    log.record_output("wrapper-missing-command", &missing_command);
    if missing_command.status.code() != Some(64)
        || !String::from_utf8_lossy(&missing_command.stderr).contains("missing rustc command")
    {
        log.fail("workspace wrapper did not fail clearly when rustc argv was missing");
    }

    let forwarded = Command::new(&wrapper)
        .args(["printf", "<%s>\n", "argument with spaces", "", "literal*"])
        .reliable_output()
        .expect("exercise workspace wrapper argument forwarding");
    log.record_output("wrapper-argument-forwarding", &forwarded);
    if !forwarded.status.success()
        || forwarded.stdout != b"<argument with spaces>\n<>\n<literal*>\n"
    {
        log.fail("workspace wrapper changed compiler argument boundaries");
    }

    let scratch = tempfile::tempdir().expect("create runner route scratch directory");
    let alias = scratch.path().join("checkout alias with spaces");
    symlink(&workspace, &alias).expect("create symlinked checkout alias");
    let runner = alias.join("scripts/run-test-suite.sh");
    let output = Command::new(&runner)
        .args([
            "bash",
            "-c",
            "printf 'workspace-wrapper=%s\\n' \"$RUSTC_WORKSPACE_WRAPPER\"",
        ])
        .current_dir(alias.join("crates/ah-test-paths/src"))
        .env("AH_TEST_MEMORY_LIMIT", "none")
        .env(
            "RUSTC_WORKSPACE_WRAPPER",
            "/definitely/not/the/active/worktree/rustc-wrapper",
        )
        .reliable_output()
        .expect("run shebang test route from symlinked subdirectory");
    log.record_output("run-test-suite-route", &output);
    if !output.status.success() {
        log.fail("run-test-suite shebang route failed");
    }
    let expected = format!("workspace-wrapper={}", wrapper.display());
    if !String::from_utf8_lossy(&output.stdout).lines().any(|line| line == expected) {
        log.fail(format!(
            "run-test-suite did not export canonical wrapper {}",
            wrapper.display()
        ));
    }

    let missing_root = scratch.path().join("checkout missing wrapper");
    // Reuse the shared inventory so this fixture tracks every file the
    // runner scripts source, then remove only the wrapper under test: a
    // fixture without the sourced library fails on the sourcing error
    // instead of the expected missing-wrapper diagnostic.
    copy_runner_scripts(&workspace, &missing_root);
    let missing_scripts = missing_root.join("scripts");
    fs::remove_file(missing_scripts.join("rustc-workspace-wrapper.sh"))
        .expect("remove workspace wrapper from fail-closed fixture");
    let missing_wrapper = Command::new(missing_scripts.join("nix-env.sh"))
        .args(["-c", "true"])
        .env("IN_NIX_SHELL", "1")
        .reliable_output()
        .expect("run nix-env fixture with missing workspace wrapper");
    log.record_output("nix-env-missing-wrapper", &missing_wrapper);
    if missing_wrapper.status.success()
        || !String::from_utf8_lossy(&missing_wrapper.stderr)
            .contains("missing executable workspace compiler wrapper")
    {
        log.fail("nix-env did not fail closed when its workspace wrapper was missing");
    }
}
