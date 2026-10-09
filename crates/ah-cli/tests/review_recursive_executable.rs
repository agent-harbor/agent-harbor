// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Production regression for recursive `ah review` executable selection.
//!
//! The review command runs as a workflow task on a daemon it starts, and that
//! daemon launches the reviewers as direct agent subcommands. Those children
//! must remain on the exact CLI build that started the review, even when an
//! older activated `ah` appears in both `AH_BIN` and `PATH`.

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

#[path = "common/private_daemon.rs"]
mod private_daemon;
use private_daemon::PrivateDaemon;

fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

fn make_executable(path: &Path, body: &str) {
    fs::write(path, body).unwrap_or_else(|error| panic!("write {}: {error}", path.display()));
    let mut permissions = fs::metadata(path)
        .unwrap_or_else(|error| panic!("read metadata for {}: {error}", path.display()))
        .permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(path, permissions)
        .unwrap_or_else(|error| panic!("make {} executable: {error}", path.display()));
}

fn seed_repo(root: &Path) {
    run_git(root, &["init", "-q"]);
    run_git(
        root,
        &["config", "user.email", "review-fixture@example.invalid"],
    );
    run_git(root, &["config", "user.name", "Review Fixture"]);
    run_git(root, &["config", "commit.gpgsign", "false"]);
    fs::write(root.join("reviewed.txt"), "review fixture\n").expect("write reviewed file");
    run_git(root, &["add", "reviewed.txt"]);
    run_git(root, &["commit", "-q", "-m", "seed review fixture"]);
}

fn run_git(root: &Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .unwrap_or_else(|error| panic!("spawn git {args:?}: {error}"));
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn install_running_fixture(temp: &TempDir) -> PathBuf {
    let fixture = temp.path().join("newer ah fixture");
    if fs::hard_link(ah_bin(), &fixture).is_err() {
        fs::copy(ah_bin(), &fixture).expect("copy renamed ah fixture");
    }
    fixture
}

struct ReviewFixture {
    /// The run's own daemon (`ah review` is a workflow task on it), stopped
    /// before the fixture's directories go.
    daemon: PrivateDaemon,
    _temp: TempDir,
    repo: PathBuf,
    running_ah: PathBuf,
    old_ah: PathBuf,
    old_ah_marker: PathBuf,
    child_ah_bin_log: PathBuf,
    child_version_log: PathBuf,
    review_run: PathBuf,
    home: PathBuf,
    path: std::ffi::OsString,
}

impl ReviewFixture {
    fn new() -> Self {
        let temp = TempDir::new().expect("create review fixture tempdir");
        let repo = temp.path().join("repo");
        let old_bin_dir = temp.path().join("old bin");
        let home = temp.path().join("home");
        fs::create_dir_all(&repo).expect("create fixture repo");
        fs::create_dir_all(&old_bin_dir).expect("create old bin dir");
        fs::create_dir_all(&home).expect("create fixture home");
        seed_repo(&repo);

        let running_ah = install_running_fixture(&temp);
        let old_ah_marker = temp.path().join("old-ah-was-run");
        let old_ah = old_bin_dir.join("ah");
        make_executable(
            &old_ah,
            &format!(
                "#!/bin/sh\nprintf '%s\\n' invoked > '{}'\nexit 97\n",
                old_ah_marker.display()
            ),
        );

        let child_ah_bin_log = temp.path().join("child-ah-bin.log");
        let child_version_log = temp.path().join("child-version.log");
        let fake_codex = temp.path().join("fake codex");
        make_executable(
            &fake_codex,
            r#"#!/bin/sh
set -eu
if [ "${1:-}" = "--version" ]; then
  printf '%s\n' 'codex-cli 999.0.0-fixture'
  exit 0
fi
printf '%s\n' "$AH_BIN" > "$AH_TEST_CHILD_AH_BIN_LOG"
"$AH_BIN" --version > "$AH_TEST_CHILD_VERSION_LOG"
cat > "$AH_TEST_REVIEW_REPORT_FILE" <<'JSON'
{
  "summary": "recursive executable fixture completed",
  "fixes_applied": [],
  "blocking_issues": [],
  "warnings": [],
  "verdict": "pass"
}
JSON
"#,
        );

        let mut path_entries = vec![old_bin_dir];
        path_entries.extend(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        ));
        let path = std::env::join_paths(path_entries).expect("join fixture PATH");

        Self {
            daemon: PrivateDaemon::new(home.clone()),
            review_run: temp.path().join("review run with spaces"),
            _temp: temp,
            repo,
            running_ah,
            old_ah,
            old_ah_marker,
            child_ah_bin_log,
            child_version_log,
            home,
            path,
        }
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.running_ah);
        command
            .current_dir(&self.repo)
            .env("AH_BIN", &self.old_ah)
            .env("PATH", &self.path)
            .env("HOME", &self.home)
            .env("AH_HOME", &self.home)
            .env("AH_CODEX_BINARY", self._temp.path().join("fake codex"))
            .env("OPENAI_API_KEY", "sk-review-recursive-executable-fixture")
            .env("AH_TEST_CHILD_AH_BIN_LOG", &self.child_ah_bin_log)
            .env("AH_TEST_CHILD_VERSION_LOG", &self.child_version_log)
            .env(
                "AH_TEST_REVIEW_REPORT_FILE",
                self.review_run.join("ah-review-security.json"),
            );
        // Fenced, and AFTER `AH_BIN` names the stale `ah`: the daemon the run
        // starts must not adopt the suite's, and the stale `AH_BIN` is the
        // ambient condition under test.
        self.daemon.configure(&mut command);
        command
    }

    fn review_args(&self) -> Vec<std::ffi::OsString> {
        vec![
            "review".into(),
            "codebase".into(),
            "--agent".into(),
            "codex".into(),
            "--reviewers".into(),
            "security".into(),
            "--jobs".into(),
            "1".into(),
            "--working-copy".into(),
            "in-place".into(),
            "--no-sandbox".into(),
            "--home-isolation".into(),
            "host".into(),
            "--path".into(),
            "reviewed.txt".into(),
            "--output-dir".into(),
            self.review_run.clone().into_os_string(),
        ]
    }

    fn record_output(&self, test_name: &str, output: &Output) -> PathBuf {
        let log_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-cli-review-recursive");
        fs::create_dir_all(&log_dir).expect("create persistent test log directory");
        let log = log_dir.join(format!(
            "{test_name}-{}-{}.log",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock after epoch")
                .as_nanos()
        ));
        let body = format!(
            "status: {}\n--- stdout ---\n{}\n--- stderr ---\n{}\n",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        fs::write(&log, body).expect("write test log");
        log
    }
}

#[test]
fn live_review_pins_the_running_ah_when_ambient_path_names_an_older_version() {
    let fixture = ReviewFixture::new();
    let expected_version = Command::new(&fixture.running_ah)
        .arg("--version")
        .output()
        .expect("run renamed ah --version");
    assert!(expected_version.status.success());

    let output = fixture
        .command()
        .args(fixture.review_args())
        .output()
        .expect("run live review executable regression");
    let log = fixture.record_output("live-review-pins-running-ah-over-ambient-path", &output);
    assert!(
        output.status.success(),
        "live review failed; inspect {} ({} bytes)",
        log.display(),
        fs::metadata(&log).expect("log metadata").len()
    );
    assert!(
        !fixture.old_ah_marker.exists(),
        "the stale ambient ah executable was invoked; inspect {} ({} bytes)",
        log.display(),
        fs::metadata(&log).expect("log metadata").len()
    );

    let child_ah_bin = fs::read_to_string(&fixture.child_ah_bin_log)
        .expect("fake Codex should record its recursive AH_BIN");
    // The running build itself: the run's daemon was started from it and
    // launches the reviewer with it (`ExecArgs::with_daemon_from_this_build`),
    // where the run once handed its reviewers a private copy of itself.
    assert_eq!(
        Path::new(child_ah_bin.trim()),
        fixture.running_ah,
        "review child must receive the running ah executable; inspect {}",
        log.display()
    );
    assert_eq!(
        fs::read(&fixture.child_version_log).expect("read child ah version"),
        expected_version.stdout,
        "the recursively invoked ah version differs from the running fixture; inspect {}",
        log.display()
    );
}

#[test]
fn review_dry_run_keeps_human_readable_ah_command_without_executing_it() {
    let fixture = ReviewFixture::new();
    let mut args = fixture.review_args();
    args.push("--dry-run".into());
    let output = fixture.command().args(args).output().expect("run review dry run");
    let log = fixture.record_output("review-dry-run-command-display", &output);
    assert!(
        output.status.success(),
        "review dry run failed; inspect {} ({} bytes)",
        log.display(),
        fs::metadata(&log).expect("log metadata").len()
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.lines().any(|line| line.starts_with("security: ah codex ")),
        "dry run must display a portable human command, not its private executable path; inspect {}",
        log.display()
    );
    assert!(
        !fixture.old_ah_marker.exists(),
        "dry run unexpectedly executed the ambient ah; inspect {}",
        log.display()
    );
}
