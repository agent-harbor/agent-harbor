// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(target_os = "linux")]

//! A direct launch whose workspace is a ZFS clone bound over the source path
//! (`ah claude --working-copy cow-overlay --fs-snapshots zfs`):
//!
//! - records its workspace on its session row before the agent starts — the
//!   resolved provider and working-copy mode, the source path as the
//!   workspace path, and the clone's own path and dataset as its bound clone
//!   (`specs/CLI/README.md` § "Session Workspace Recording");
//! - and `ah session run <id> -- <command>` runs the command in a
//!   path-preserving view of that workspace: at the source path, seeing the
//!   agent's files, which the source checkout itself does not hold
//!   (`specs/CLI/session.md` § "ah session run"; `specs/TUI-PRD.md` § Task
//!   Window and Workspace Tools, "Where the tool runs").
//!
//! Milestone M2 of `milestones/2026-11-17-TUI-Workspace-Tools.milestones.org`
//! (operator's decisions of 2026-11-29).
//!
//! ## What runs
//!
//! The real `ah` binary, in an isolated `AH_HOME` with its own local daemon
//! (started by the launch itself, as in production), allocating a real ZFS
//! clone of the delegated test dataset through this checkout's snapshot
//! daemon, and binding it over the repository in the agent's mount
//! namespace. The agent keeps running until the test releases it, so the
//! session — and its clone — is live while `ah session run` is exercised.
//!
//! Isolation (`common/host_zfs_isolation.rs`): only the repository is on the
//! test dataset; `AH_HOME`, `HOME`, the stand-in agent and the files the test
//! and the agent exchange are under Cargo's per-target temporary directory,
//! outside the dataset the view replaces. `ah` reaches only the snapshot
//! daemon the test environment names, and the test ends by checking that no
//! branch snapshot appeared outside the test dataset. The session's bound
//! clone is adopted by the fixture's [`host_zfs_isolation::ZfsTestBranches`]
//! as soon as the session row names it, and destroyed when the test ends,
//! passed or failed: the private daemon whose ledger knew it goes away with
//! the fixture, so nothing else would ever reclaim it. It needs the test
//! dataset and that daemon, and fails, never skips, without them.
//!
//! ## The stand-in (why it is needed)
//!
//! The `claude` the launch runs is a shell script named by `AH_CLAUDE_BINARY`:
//! what is under test is what Agent Harbor records about the session's
//! workspace and how `ah session run` enters it, not what an agent does. The
//! script writes one file into its workspace, reports where it runs, and
//! waits to be released. It is given a placeholder key and a dead-end base
//! URL and proxy, so nothing can reach a provider. Nothing in Agent Harbor is
//! mocked.
//!
//! The full trail goes to a unique log under
//! `target/test-logs/session-run-snapshot/`; a failure prints its path.

use ah_process_output::ReliableOutput;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

#[path = "common/host_zfs_isolation.rs"]
mod host_zfs_isolation;

const AH: &str = env!("CARGO_BIN_EXE_ah");

/// How long any one step may take. A launch starts the fixture's daemon cold
/// and allocates a clone, which on a loaded host is most of a minute for a
/// debug build.
const STEP_BUDGET: Duration = Duration::from_secs(240);

/// The prompt the launch passes to the stand-in after `-p`.
const PROMPT: &str = "session run snapshot probe";

/// What the stand-in prints once released, so a launch that ran it to the
/// end is told apart from one that failed before it.
const AGENT_ANSWER: &str = "SESSION-RUN-SNAPSHOT-7c2d";

/// What the stand-in writes into its workspace: present in the clone, absent
/// from the source checkout.
const AGENT_FILE: &str = "agent-only.txt";
const AGENT_FILE_CONTENT: &str = "written-by-the-agent-41b9";

/// `ah session run <id> -- …` on a live snapshot session runs at the source
/// path (`pwd` prints the path the agent works at), sees the file the agent
/// wrote into its clone (which the source checkout does not hold), writes
/// into the agent's workspace rather than the source, and exits with the
/// command's status. (A session whose clone is gone is refused rather than
/// run in the source checkout: `session_run`'s unit test
/// `a_snapshot_sessions_missing_clone_is_reported_not_replaced_by_the_source`.
/// Waiting here for the launch's own removal of the clone would make this
/// test about the launch's teardown, which it does not change.)
///
/// @tag tui-workspace-tools
/// @tag e2e
/// @tag zfs
/// @spec specs/CLI/session.md#ah-session-run
/// @spec specs/TUI-PRD.md#task-window-and-workspace-tools
#[test]
#[serial_test::file_serial(zfs_snapshot_lifecycle)]
fn e2e_session_run_in_a_snapshot_session_runs_in_its_path_preserving_view() {
    let mut fixture = Fixture::new("e2e_session_run_in_a_snapshot_session_runs_in_its_view");
    let session_id = fixture.launch_and_wait_for_the_agent();
    let repo = fixture.repo.clone();

    // Vacuity: the agent works at the source path, and its file is in its
    // clone only — the source checkout, which the caller sees, lacks it.
    assert_eq!(
        fixture.agent_pwd(),
        repo,
        "the agent runs at the source path (see {})",
        fixture.log_path.display()
    );
    assert!(
        !repo.join(AGENT_FILE).exists(),
        "vacuity: the source checkout does not hold the agent's file (see {})",
        fixture.log_path.display()
    );

    let elsewhere = fixture.root.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).expect("create the caller's directory");
    let probe = format!("pwd; cat {AGENT_FILE}; echo from-session-run > from-session-run.txt");
    let ran = fixture.ah_in(&elsewhere, &["session", "run", &session_id, "--", &probe]);
    assert!(
        ran.status.success(),
        "`ah session run {session_id}` succeeds in the snapshot session (see {}):\n{}",
        fixture.log_path.display(),
        describe(&ran)
    );
    let stdout = String::from_utf8_lossy(&ran.stdout).to_string();
    let mut lines = stdout.lines();
    assert_eq!(
        lines.next().map(PathBuf::from),
        Some(repo.clone()),
        "the command runs at the source path, where the agent works (see {}):\n{}",
        fixture.log_path.display(),
        describe(&ran)
    );
    assert_eq!(
        lines.next(),
        Some(AGENT_FILE_CONTENT),
        "the command sees the file the agent wrote into its workspace (see {}):\n{}",
        fixture.log_path.display(),
        describe(&ran)
    );
    // Its write lands in the agent's workspace, not in the source checkout.
    assert!(
        !repo.join("from-session-run.txt").exists(),
        "the command's write did not reach the source checkout (see {})",
        fixture.log_path.display()
    );
    let clone = fixture.recorded_clone_path(&session_id);
    assert_eq!(
        std::fs::read_to_string(clone.join("from-session-run.txt")).ok().as_deref(),
        Some("from-session-run\n"),
        "the command's write landed in the session's clone {} (see {})",
        clone.display(),
        fixture.log_path.display()
    );

    // The command's own status is this command's exit.
    let failed = fixture.ah_in(&elsewhere, &["session", "run", &session_id, "--", "exit 7"]);
    assert_eq!(
        failed.status.code(),
        Some(7),
        "a command that exits 7 makes `ah session run` exit 7 (see {}):\n{}",
        fixture.log_path.display(),
        describe(&failed)
    );

    fixture.release_and_wait_for_the_launch();
}

/// The direct launch records its workspace on its session row in the local
/// state database before the agent starts: provider `zfs`, working copy
/// `cow-overlay`, the source path as the workspace path, and the bound clone
/// — the clone's own path, which holds the agent's file, and its dataset,
/// the filesystem that path is on. `ah session show` reports it as an
/// isolated run, not as `in_place`.
///
/// @tag e2e
/// @tag zfs
/// @spec specs/CLI/README.md#session-workspace-recording
/// @spec specs/CLI/session.md
#[test]
#[serial_test::file_serial(zfs_snapshot_lifecycle)]
fn e2e_a_direct_snapshot_launch_records_its_workspace() {
    let mut fixture = Fixture::new("e2e_a_direct_snapshot_launch_records_its_workspace");
    let session_id = fixture.launch_and_wait_for_the_agent();
    let repo = fixture.repo.clone();

    let row = fixture.session_row(&session_id);
    let config: serde_json::Value = row
        .runtime_config
        .as_deref()
        .and_then(|raw| serde_json::from_str(raw).ok())
        .unwrap_or_else(|| {
            panic!(
                "the session row carries its runtime configuration (see {}): {row:?}",
                fixture.log_path.display()
            )
        });
    fixture.record(&format!("runtime_config: {config:#}"));
    let workspace = &config["workspace"];
    assert_eq!(
        workspace["snapshotProvider"],
        "zfs",
        "the resolved provider is recorded (see {}): {config}",
        fixture.log_path.display()
    );
    assert_eq!(
        workspace["workingCopy"],
        "cow-overlay",
        "the resolved working-copy mode is recorded (see {}): {config}",
        fixture.log_path.display()
    );
    assert_eq!(
        workspace["mountPath"].as_str().map(PathBuf::from),
        Some(repo.clone()),
        "the workspace path is the source path the agent works at (see {}): {config}",
        fixture.log_path.display()
    );
    let clone =
        workspace["boundClone"]["clonePath"]
            .as_str()
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                panic!(
                    "the bound clone's path is recorded (see {}): {config}",
                    fixture.log_path.display()
                )
            });
    assert_eq!(
        std::fs::read_to_string(clone.join(AGENT_FILE)).ok().as_deref().map(str::trim),
        Some(AGENT_FILE_CONTENT),
        "the recorded clone {} is the agent's workspace (see {})",
        clone.display(),
        fixture.log_path.display()
    );
    let dataset = workspace["boundClone"]["dataset"].as_str().unwrap_or_default().to_string();
    let test_dataset = host_zfs_isolation::zfs_test_dataset();
    assert!(
        dataset.starts_with(&format!("{test_dataset}-ah_")),
        "the recorded dataset {dataset:?} is a clone of the test dataset {test_dataset} (see {})",
        fixture.log_path.display()
    );
    assert_eq!(
        mount_source_of(&clone).as_deref(),
        Some(dataset.as_str()),
        "the recorded clone path {} is on the recorded dataset (see {})",
        clone.display(),
        fixture.log_path.display()
    );

    // What the operator reads: the resolved provider and the bound clone.
    let shown = fixture.ah_in(fixture.root.path(), &["session", "show", &session_id]);
    let text = combined(&shown);
    assert!(
        shown.status.success() && text.contains("(provider: zfs)") && text.contains("Isolated:"),
        "`ah session show` reports the isolated run (see {}):\n{}",
        fixture.log_path.display(),
        describe(&shown)
    );
    assert!(
        text.contains(&dataset) && !text.contains("provider: in_place"),
        "`ah session show` names the clone's dataset and never `in_place` (see {}):\n{}",
        fixture.log_path.display(),
        describe(&shown)
    );

    fixture.release_and_wait_for_the_launch();
}

/// One test's launch: everything but the repository under one temporary root
/// outside the test dataset; the repository on the test dataset.
struct Fixture {
    root: tempfile::TempDir,
    /// The repository's directory on the test dataset, removed on drop.
    repo_dir: Option<tempfile::TempDir>,
    /// The canonical repository path: the source path.
    repo: PathBuf,
    ah_home: PathBuf,
    agent_dir: PathBuf,
    /// Where the stand-in and the test exchange files, outside the dataset.
    control: PathBuf,
    socket: String,
    host_snapshots: host_zfs_isolation::HostBranchSnapshots,
    /// Removes the session's bound clone (adopted once the session row names
    /// it) from the test dataset when the test ends, and fails the test if
    /// it cannot. The launch's own end may already have removed it; this is
    /// what stops a failing test, or a launch that kept it, from leaving it
    /// on the shared dataset for good.
    zfs: host_zfs_isolation::ZfsTestBranches,
    launch: Option<Child>,
    log: std::cell::RefCell<std::fs::File>,
    log_path: PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let socket = host_zfs_isolation::isolated_snapshots_socket();
        let dataset_root = host_zfs_isolation::zfs_fixture_root();
        let host_snapshots = host_zfs_isolation::HostBranchSnapshots::capture();
        // Before the launch allocates anything, so the guard can tell what
        // this test created from what was already on the test dataset.
        let zfs = host_zfs_isolation::ZfsTestBranches::capture(name);

        let root = tempfile::Builder::new()
            .prefix("session-run-snapshot-")
            .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
            .expect("tempdir");
        let ah_home = root.path().join("ah-home");
        let agent_dir = root.path().join("agent");
        let control = root.path().join("control");
        for dir in [&ah_home, &agent_dir, &control, &root.path().join("home")] {
            std::fs::create_dir_all(dir).expect("create a fixture directory");
        }
        let repo_dir = tempfile::Builder::new()
            .prefix("session-run-snapshot-")
            .tempdir_in(&dataset_root)
            .expect("a directory on the ZFS test dataset");
        let repo = std::fs::canonicalize(repo_dir.path()).expect("canonical repository path");
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.email", "fixture@test.invalid"]);
        git(&repo, &["config", "user.name", "Fixture"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("README.md"), "session run snapshot fixture\n").expect("seed");
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "base"]);

        let log_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/session-run-snapshot");
        std::fs::create_dir_all(&log_dir).expect("create the test log directory");
        let log_path = log_dir.join(format!("{name}-{}.log", std::process::id()));
        let log = std::fs::File::create(&log_path).expect("create the test log");
        zfs.set_hint(format!("see {}", log_path.display()));
        let fixture = Self {
            root,
            repo_dir: Some(repo_dir),
            repo,
            ah_home,
            agent_dir,
            control,
            socket,
            host_snapshots,
            zfs,
            launch: None,
            log: std::cell::RefCell::new(log),
            log_path,
        };
        fixture.record(&format!(
            "repository {} on the test dataset; snapshot daemon {}",
            fixture.repo.display(),
            fixture.socket
        ));
        fixture
    }

    /// Write the stand-in `claude`: it notes the session id and the
    /// directory it runs in, writes [`AGENT_FILE`] into its workspace, says
    /// it is ready and waits (bounded) for the release, then prints
    /// [`AGENT_ANSWER`] and exits 0.
    fn stand_in(&self) -> PathBuf {
        let script = self.agent_dir.join("claude");
        let control = shell_quote(&self.control.to_string_lossy());
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\n\
                 for arg in \"$@\"; do\n\
                 \x20 if [ \"$arg\" = --version ]; then echo '2.1.272 (Claude Code)'; exit 0; fi\n\
                 done\n\
                 c={control}\n\
                 printf '%s' \"$AH_SESSION_ID\" > \"$c/session-id.tmp\" && mv \"$c/session-id.tmp\" \"$c/session-id\"\n\
                 pwd -P > \"$c/agent-pwd\"\n\
                 echo {AGENT_FILE_CONTENT} > {AGENT_FILE}\n\
                 touch \"$c/agent-ready\"\n\
                 i=0\n\
                 while [ ! -e \"$c/release\" ]; do i=$((i+1)); [ \"$i\" -lt 2400 ] || exit 4; sleep 0.1; done\n\
                 echo {AGENT_ANSWER}\n\
                 exit 0\n"
            ),
        )
        .expect("write the stand-in agent");
        let mut permissions = std::fs::metadata(&script).expect("stat").permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
        std::fs::set_permissions(&script, permissions).expect("chmod");
        script
    }

    /// Start a recorded foreground `ah claude` launch with a ZFS `cow-overlay`
    /// workspace in the repository, wait until its agent is running in the
    /// clone, adopt the clone's dataset for teardown, and return the session
    /// id the launch handed it.
    fn launch_and_wait_for_the_agent(&mut self) -> String {
        let script = self.stand_in();
        let argv = [
            "claude",
            "--no-sandbox",
            "--home-isolation",
            "host",
            "--working-copy",
            "cow-overlay",
            "--fs-snapshots",
            "zfs",
            "--",
            "-p",
            PROMPT,
        ];
        let mut invocation = self.ah_command(&self.repo, &argv);
        invocation
            .env("AH_CLAUDE_BINARY", script)
            .env("ANTHROPIC_API_KEY", "placeholder-not-a-key")
            .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
            .env("HTTPS_PROXY", "http://127.0.0.1:9")
            .env("HTTP_PROXY", "http://127.0.0.1:9")
            .env("NO_PROXY", "127.0.0.1,localhost");
        let stdout = std::fs::File::create(self.root.path().join("launch.stdout")).expect("stdout");
        let stderr = std::fs::File::create(self.root.path().join("launch.stderr")).expect("stderr");
        {
            use std::os::unix::process::CommandExt as _;
            invocation.process_group(0);
        }
        let child = invocation
            .stdin(Stdio::null())
            .stdout(stdout)
            .stderr(stderr)
            .spawn()
            .expect("spawn ah claude");
        self.record(&format!("$ ah {} (pid {})", argv.join(" "), child.id()));
        self.launch = Some(child);

        let ready = self.control.join("agent-ready");
        let deadline = Instant::now() + STEP_BUDGET;
        while !ready.exists() {
            if let Some(status) = self.launch.as_mut().and_then(|child| child.try_wait().ok()?) {
                self.record_launch_output();
                panic!(
                    "the launch ended ({status}) before its agent was running (see {})",
                    self.log_path.display()
                );
            }
            if Instant::now() >= deadline {
                self.record_launch_output();
                panic!(
                    "the agent was not running within {STEP_BUDGET:?} (see {})",
                    self.log_path.display()
                );
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let session_id = std::fs::read_to_string(self.control.join("session-id"))
            .ok()
            .map(|id| id.trim().to_string())
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| {
                panic!(
                    "the agent was handed its session id (see {})",
                    self.log_path.display()
                )
            });
        // The launch records the bound clone before its agent starts, so it
        // is known by now. No `ah branch` command owns this clone, so the
        // guard destroys it by its dataset name when the test ends.
        let dataset = self.recorded_clone_dataset(&session_id);
        self.record(&format!(
            "adopting the session's bound clone {dataset} for teardown"
        ));
        self.zfs.adopt_dataset(&dataset);
        session_id
    }

    /// Where the agent said it runs.
    fn agent_pwd(&self) -> PathBuf {
        PathBuf::from(
            std::fs::read_to_string(self.control.join("agent-pwd"))
                .expect("the agent noted where it runs")
                .trim(),
        )
    }

    /// Release the agent and wait for the launch to end; it must succeed and
    /// have run the agent to its end.
    fn release_and_wait_for_the_launch(&mut self) {
        std::fs::write(self.control.join("release"), b"").expect("release the agent");
        let mut child = self.launch.take().expect("a running launch");
        let deadline = Instant::now() + STEP_BUDGET;
        let status = loop {
            match child.try_wait().expect("wait on the launch") {
                Some(status) => break status,
                None if Instant::now() >= deadline => {
                    // SAFETY: a plain signal to the group this child leads.
                    unsafe { libc::killpg(child.id() as libc::pid_t, libc::SIGKILL) };
                    let _ = child.wait();
                    self.record_launch_output();
                    panic!(
                        "the launch did not end within {STEP_BUDGET:?} of its release (see {})",
                        self.log_path.display()
                    );
                }
                None => std::thread::sleep(Duration::from_millis(50)),
            }
        };
        let stdout = self.record_launch_output();
        assert!(
            status.success() && stdout.contains(AGENT_ANSWER),
            "the launch ran its agent to the end and succeeded ({status}; see {})",
            self.log_path.display()
        );
    }

    /// Copy the launch's output into the log; returns its stdout and stderr.
    fn record_launch_output(&self) -> String {
        let read =
            |name: &str| std::fs::read_to_string(self.root.path().join(name)).unwrap_or_default();
        let text = format!(
            "--- launch stdout ---\n{}\n--- launch stderr ---\n{}",
            read("launch.stdout"),
            read("launch.stderr")
        );
        self.record(&text);
        text
    }

    /// The session's row in the fixture daemon's database.
    fn session_row(&self, session_id: &str) -> ah_local_db::SessionRecord {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime for the database read");
        let path = self.ah_home.join("daemon.sqlite");
        let row = runtime.block_on(async {
            let database =
                ah_local_db::Database::open_sqlite_path(&path, &ah_local_db::PoolConfig::default())
                    .await
                    .unwrap_or_else(|error| panic!("open {}: {error}", path.display()));
            let tenant =
                match ah_local_db::SessionStore::tenant_id_for_session(database.pool(), session_id)
                    .await
                    .expect("read the session's tenant")
                {
                    Some(id) => ah_local_db::TenantContext::new(
                        ah_local_db::TenantId::new(&id).expect("a tenant id"),
                    ),
                    None => ah_local_db::TenantContext::default(),
                };
            ah_local_db::SessionStore::new(database.pool(), &tenant)
                .get(session_id)
                .await
                .expect("read the session row")
        });
        row.unwrap_or_else(|| {
            panic!(
                "the launch registered session {session_id} (see {})",
                self.log_path.display()
            )
        })
    }

    /// The clone path the session's row records as its bound clone.
    fn recorded_clone_path(&self, session_id: &str) -> PathBuf {
        let row = self.session_row(session_id);
        row.runtime_config
            .as_deref()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
            .and_then(|config| {
                config["workspace"]["boundClone"]["clonePath"].as_str().map(PathBuf::from)
            })
            .unwrap_or_else(|| {
                panic!(
                    "the session row records its bound clone (see {}): {row:?}",
                    self.log_path.display()
                )
            })
    }

    /// The dataset the session's row records as its bound clone.
    fn recorded_clone_dataset(&self, session_id: &str) -> String {
        let row = self.session_row(session_id);
        row.runtime_config
            .as_deref()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
            .and_then(|config| {
                config["workspace"]["boundClone"]["dataset"]
                    .as_str()
                    .filter(|dataset| !dataset.is_empty())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| {
                panic!(
                    "the session row records its bound clone's dataset (see {}): {row:?}",
                    self.log_path.display()
                )
            })
    }

    /// `ah <argv>` in `dir`, isolated from the developer's daemon,
    /// configuration, agent session and provider credentials, and reaching
    /// only the test snapshot daemon.
    fn ah_command(&self, dir: &Path, argv: &[&str]) -> Command {
        let mut invocation = Command::new(AH);
        ah_test_private_daemon::apply_env(
            &mut invocation,
            &ah_test_private_daemon::private_daemon_env(self.root.path(), &self.ah_home),
        );
        invocation
            .current_dir(dir)
            .env("AH_FS_SNAPSHOTS_DAEMON_SOCKET", &self.socket)
            .env("XDG_CONFIG_HOME", self.root.path().join("home/.config"))
            .env_remove("AH_PRIORITY")
            .env_remove("AH_TASK_MANAGER_SOCKET")
            .env_remove("AH_SESSION_ID")
            .env_remove("AH_SUPERVISOR_SESSION_ID")
            .env_remove("AH_NOTIFY_SESSION_ID")
            .env_remove("AH_PARENT_SESSION_ID")
            .env_remove("AH_TENANT_ID")
            .env_remove("AH_BRANCH_ID")
            .env_remove("AH_BRANCH_PATH")
            .env_remove("AH_BRANCH_EXEC_PATH")
            .env_remove("AH_BRANCH_EXEC_INODE")
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .env_remove("AH_TMUX_SOCKET")
            .env_remove("AH_RECORDER_IPC_SOCKET")
            .env_remove("AH_REQUEST_CAPTURE_ACTIVE")
            .env("GIT_AUTHOR_NAME", "fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@test.invalid")
            .env("GIT_COMMITTER_NAME", "fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@test.invalid")
            .args(argv);
        for (key, _) in std::env::vars_os() {
            let key = key.to_string_lossy();
            if key.starts_with("CLAUDE") || key.starts_with("ANTHROPIC") {
                invocation.env_remove(key.as_ref());
            }
        }
        invocation
    }

    /// `ah <argv>` in `dir`, run to completion within the budget and logged.
    fn ah_in(&self, dir: &Path, argv: &[&str]) -> Output {
        let output = run_within_budget(self.ah_command(dir, argv));
        self.record(&format!(
            "$ (cd {}) ah {}\n{}",
            dir.display(),
            argv.join(" "),
            describe(&output)
        ));
        output
    }

    fn record(&self, text: &str) {
        use std::io::Write as _;
        let _ = writeln!(self.log.borrow_mut(), "{text}");
    }
}

impl Drop for Fixture {
    /// Release and stop the launch this test started, remove the session's
    /// clone from the test dataset, stop the daemon it started, remove the
    /// repository, and check that no branch snapshot appeared outside the
    /// test dataset; on failure, point at the log.
    fn drop(&mut self) {
        if let Some(mut child) = self.launch.take() {
            let _ = std::fs::write(self.control.join("release"), b"");
            let deadline = Instant::now() + Duration::from_secs(60);
            while matches!(child.try_wait(), Ok(None)) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(100));
            }
            if matches!(child.try_wait(), Ok(None)) {
                // SAFETY: a plain signal to the group this child leads.
                unsafe { libc::killpg(child.id() as libc::pid_t, libc::SIGKILL) };
            }
            let _ = child.wait();
            self.record_launch_output();
        }
        // Only once the launch has ended: its agent's mount namespace binds
        // the clone, which cannot be destroyed while in use. The guard
        // destroys through the isolated snapshot daemon, not the private
        // `ah` daemon, so stopping that daemon afterwards is fine. A teardown
        // failure is held until the daemon is stopped and the repository
        // removed, so it does not leave them behind too.
        let teardown = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.zfs.finish();
        }));
        if let Some(pid) = ah_test_private_daemon::stop_private_daemon(&self.ah_home) {
            self.record(&format!("stopped daemon pid {pid}"));
        }
        drop(self.repo_dir.take());
        let panicking = std::thread::panicking() || teardown.is_err();
        if panicking {
            let size = std::fs::metadata(&self.log_path).map(|meta| meta.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.log_path.display());
        }
        if let Err(payload) = teardown {
            std::panic::resume_unwind(payload);
        }
        if !panicking {
            self.host_snapshots.assert_none_new(&format!("see {}", self.log_path.display()));
        }
    }
}

/// The source (for ZFS, the dataset) of the mount `path` is on, from this
/// process's mount table: the mount with the longest mount point containing
/// `path` (`/proc/self/mountinfo`, field 5 the mount point, the field after
/// `-` and the filesystem type the source; see proc_pid_mountinfo(5)).
fn mount_source_of(path: &Path) -> Option<String> {
    let table = std::fs::read_to_string("/proc/self/mountinfo").ok()?;
    table
        .lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split(' ').collect();
            let point = PathBuf::from(fields.get(4)?.replace("\\040", " "));
            let separator = fields.iter().position(|field| *field == "-")?;
            let source = fields.get(separator + 2)?.to_string();
            path.starts_with(&point).then_some((point, source))
        })
        .max_by_key(|(point, _)| point.components().count())
        .map(|(_, source)| source)
}

fn describe(output: &Output) -> String {
    format!(
        "status {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn combined(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// `value` as one POSIX shell word.
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

/// Run `invocation`, killing its whole process group (which it leads, and
/// which this test started) if it outstays the budget.
fn run_within_budget(mut invocation: Command) -> Output {
    use std::os::unix::process::CommandExt as _;

    invocation.process_group(0);
    let mut child = invocation
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn ah");
    let pid = child.id();
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let (out_tx, out_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = stdout.read_to_end(&mut buffer);
        let _ = out_tx.send(buffer);
    });
    let (err_tx, err_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = stderr.read_to_end(&mut buffer);
        let _ = err_tx.send(buffer);
    });

    let deadline = Instant::now() + STEP_BUDGET;
    let status = loop {
        match child.try_wait().expect("wait on ah") {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                // SAFETY: a plain signal to the group this child leads.
                unsafe { libc::killpg(pid as libc::pid_t, libc::SIGKILL) };
                break child.wait().expect("reap the killed ah");
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    Output {
        status,
        stdout: out_rx.recv().unwrap_or_default(),
        stderr: err_rx.recv().unwrap_or_default(),
    }
}

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@test.invalid")
        .env("GIT_COMMITTER_NAME", "fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@test.invalid")
        .reliable_output()
        .unwrap_or_else(|error| panic!("git {args:?} in {}: {error}", dir.display()));
    assert!(
        output.status.success(),
        "git {args:?} in {} failed: {}{}",
        dir.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
