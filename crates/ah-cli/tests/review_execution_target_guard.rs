// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end cells for the `ah review` execution-target guard.
//!
//! `build_reviewer_args` forwards `--vm-orchestrator`, `--vm-guest-os`,
//! `--vm-name` and `--starting-point` to every reviewer launcher regardless of
//! `review_launcher_sandbox_type`, which defaults to `local`. A campaign that
//! asked for VM-isolated reviewers therefore used to fan out N reviewers on the
//! host with nothing reported — a fail-open, because a reviewer that believes
//! it is confined to a VM is executing with host privileges instead.
//!
//! The unit-layer coverage lives in `crates/ah-cli/src/review/invocation.rs::tests`
//! (`review_refuses_vm_selectors_*`). The cells here drive the real `ah`
//! binary and additionally pin the *ordering*: the refusal must land before
//! `ah review` creates its run directory, so nothing — no worktree, no
//! recording daemon, no reviewer process — has been started when the operator
//! sees the error.
//!
//! `--dry-run` is used throughout so the accepted cells never launch an agent;
//! the run directory is still created after validation on the accepted path,
//! which is exactly what makes it a usable ordering probe.

#![cfg(unix)]

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

/// A syntactically valid Layer-4 image-artifact starting-point id, in the shape
/// `StartingPointArtifact::compute_identity` mints.
const IMAGE_ARTIFACT_STARTING_POINT_ID: &str =
    "sp-artifact-sha256-c97aba93962f6aad6afeedd30701086982c7cadd47d93e592d2b96822df337d7";

fn ah_bin() -> PathBuf {
    PathBuf::from(option_env!("CARGO_BIN_EXE_ah").unwrap_or("target/debug/ah"))
}

/// Per-test log file. Successful runs stay quiet; [`FailureLog`] prints the
/// path and size when the test panics.
fn create_test_log(test_name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "ah-cli-review-target-guard-{test_name}-{}-{}.log",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time after epoch")
            .as_nanos()
    ));
    std::fs::write(&path, format!("starting {test_name}\n")).expect("test log should be created");
    path
}

struct FailureLog(PathBuf);

impl Drop for FailureLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            use std::io::Write as _;

            let size = std::fs::metadata(&self.0).map(|meta| meta.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.0.display()
            );
        }
    }
}

fn append_test_log(path: &Path, message: &str) {
    use std::io::Write as _;

    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .expect("test log should remain writable");
    writeln!(file, "{message}").expect("test log entry should be written");
}

fn run_git(cwd: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .reliable_output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Minimal tracked repo so `ah review codebase --path src` has something to
/// inventory.
fn seed_repo() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path();
    run_git(path, &["init", "-q"]);
    run_git(path, &["config", "user.email", "reviewer@test.invalid"]);
    run_git(path, &["config", "user.name", "Test"]);
    run_git(path, &["config", "commit.gpgsign", "false"]);
    std::fs::create_dir_all(path.join("src")).expect("mkdir src");
    std::fs::write(path.join("src/lib.rs"), "// review me\n").expect("write source");
    run_git(path, &["add", "."]);
    run_git(path, &["commit", "-q", "-m", "seed"]);
    dir
}

struct ReviewRun {
    succeeded: bool,
    combined: String,
    run_dir: PathBuf,
}

/// `ah review` runs the compiled `review` workflow
/// (`ah-lib/dist/workflows/review.js`), which `just build-loop-driver` builds
/// and `just test-rust-package ah-cli` builds first. Without it every accepted
/// cell fails inside `ah` ("No workflow named 'review'"), which reads as
/// a guard regression. Fail on the missing prerequisite instead, by name —
/// never skip: a skip here would pass the over-refusal guard untested.
fn require_compiled_review_workflow() {
    let script =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ah-lib/dist/workflows/review.js");
    assert!(
        script.is_file(),
        "{} is missing: the review workflow scripts are not built. Run \
         `just build-loop-driver`, or run this suite with `just test-rust-package ah-cli`, \
         which builds them first.",
        script.display()
    );
}

/// Drive `ah review codebase --dry-run` with an explicit `--output-dir` so the
/// run directory doubles as a side-effect probe: the dispatcher creates it
/// immediately after `validate_review_configuration`, and creates nothing at
/// all before that point.
fn run_review(repo: &TempDir, extra: &[&str]) -> ReviewRun {
    let run_dir = repo.path().join("review-out");
    let mut cmd = Command::new(ah_bin());
    cmd.current_dir(repo.path());
    cmd.args([
        "review",
        "codebase",
        "--security",
        "--agent",
        "claude",
        "--fs-snapshots",
        "git",
        "--path",
        "src",
        "--dry-run",
        "--output-dir",
    ]);
    cmd.arg(&run_dir);
    cmd.args(extra);
    let output = cmd.reliable_output().expect("spawn ah");
    let mut combined = String::from_utf8_lossy(&output.stdout).into_owned();
    combined.push_str(&String::from_utf8_lossy(&output.stderr));
    ReviewRun {
        succeeded: output.status.success(),
        combined,
        run_dir,
    }
}

#[test]
fn review_refuses_vm_selectors_before_creating_anything() {
    let log = create_test_log("vm-selectors-refused-before-side-effects");
    let _failure_log = FailureLog(log.clone());
    let repo = seed_repo();

    let run = run_review(
        &repo,
        &[
            "--vm-orchestrator",
            "qemu",
            "--vm-name",
            "ah-review-vm",
            "--starting-point",
            IMAGE_ARTIFACT_STARTING_POINT_ID,
        ],
    );

    assert!(
        !run.succeeded,
        "ah review must fail when the reviewer sandbox cannot honour the VM selectors:\n{}",
        run.combined
    );
    assert!(
        run.combined.contains("--vm-orchestrator qemu"),
        "error must name the offending flag:\n{}",
        run.combined
    );
    assert!(
        run.combined.contains("--vm-name ah-review-vm"),
        "error must name every offending flag:\n{}",
        run.combined
    );
    assert!(
        run.combined.contains("the host-local sandbox (--sandbox-type local)"),
        "error must state the resolved execution target:\n{}",
        run.combined
    );
    assert!(
        run.combined.contains("--sandbox-type vm"),
        "error must state the fix:\n{}",
        run.combined
    );
    assert!(
        !run.run_dir.exists(),
        "the refusal must precede every side effect, but {} was created",
        run.run_dir.display()
    );
    assert!(
        !run.combined.contains("Running 1 reviewer"),
        "no reviewer may be planned or launched:\n{}",
        run.combined
    );

    append_test_log(
        &log,
        "refusal landed before the review run directory existed",
    );
}

#[test]
fn review_refuses_vm_selectors_when_the_sandbox_is_disabled() {
    let log = create_test_log("vm-selectors-refused-with-no-sandbox");
    let _failure_log = FailureLog(log.clone());
    let repo = seed_repo();

    let run = run_review(&repo, &["--no-sandbox", "--vm-orchestrator", "qemu"]);

    assert!(
        !run.succeeded,
        "ah review --no-sandbox must refuse VM selectors:\n{}",
        run.combined
    );
    assert!(
        run.combined.contains("the host itself (no sandbox is enabled)"),
        "error must state why the target resolved to the host:\n{}",
        run.combined
    );
    assert!(
        !run.run_dir.exists(),
        "the refusal must precede every side effect, but {} was created",
        run.run_dir.display()
    );

    append_test_log(&log, "--no-sandbox campaign refused before side effects");
}

#[test]
fn review_accepts_vm_selectors_with_a_vm_reviewer_sandbox() {
    require_compiled_review_workflow();
    let log = create_test_log("vm-selectors-accepted-with-vm-sandbox");
    let _failure_log = FailureLog(log.clone());
    let repo = seed_repo();

    let run = run_review(
        &repo,
        &["--sandbox-type", "vm", "--vm-orchestrator", "qemu"],
    );

    assert!(
        !run.combined.contains("refusing to launch"),
        "a VM reviewer sandbox must honour the VM selectors:\n{}",
        run.combined
    );
    assert!(
        run.succeeded,
        "ah review --sandbox-type vm --dry-run must succeed:\n{}",
        run.combined
    );
    assert!(
        run.combined.contains("--sandbox-type vm"),
        "the dry-run plan must forward the VM sandbox type to the reviewer:\n{}",
        run.combined
    );

    append_test_log(&log, "vm reviewer sandbox accepted the VM selectors");
}

/// The over-refusal guard: `--starting-point` MODE values drive host-local
/// workspace provisioning, so the default local reviewer sandbox must keep
/// accepting them.
#[test]
fn review_keeps_accepting_starting_point_modes_on_the_local_sandbox() {
    require_compiled_review_workflow();
    let log = create_test_log("starting-point-modes-accepted-on-local-sandbox");
    let _failure_log = FailureLog(log.clone());
    let repo = seed_repo();

    for mode in ["clean", "dirty", "auto"] {
        let run = run_review(&repo, &["--starting-point", mode]);
        assert!(
            !run.combined.contains("refusing to launch"),
            "--starting-point {mode} must stay accepted locally:\n{}",
            run.combined
        );
        assert!(
            run.succeeded,
            "--starting-point {mode} dry run must succeed:\n{}",
            run.combined
        );
        assert!(
            run.combined.contains(&format!("--starting-point {mode}")),
            "--starting-point {mode} must still be forwarded to the reviewer:\n{}",
            run.combined
        );
        std::fs::remove_dir_all(&run.run_dir).ok();
    }

    append_test_log(
        &log,
        "clean/dirty/auto not over-refused on the local sandbox",
    );
}
