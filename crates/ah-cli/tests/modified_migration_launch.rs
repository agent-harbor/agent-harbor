// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A launch against a state root whose database records an applied migration
//! under this build's version with another checksum — the fleet lockout of
//! `issues/2026-10-26-a-dev-build-of-an-unpushed-branch-migrated-a-fleet-hosts-release-database-with-a-colliding-version.org`
//! (2026-10-31: every interactive `ai --ah-lite` launch aborted with status
//! 134 and only a panic, "Failed to create local task manager", while `-p`
//! launches passed).
//!
//! The layer is the real `ah` binary against real SQLite files in a scratch
//! `AH_HOME`: each store is created by this build's own migrator (nothing is
//! copied from a host), then one applied row is rewritten into the
//! collision's shape — another migration's name and checksum under one of
//! this build's versions, as a dev build of a branch that numbered its
//! migration the same way leaves it. The launch is `ah claude` (what
//! `ai --ah-lite claude` runs) with a stand-in `claude` on `PATH`:
//! interactively, in a PTY, where the recorder's session viewer opens the
//! state database through `LocalTaskManager`, and with `-p`, recorded
//! headless, which does not.
//!
//! What the user must see is DBISO-AREQ6 (`specs/Local-State-Isolation.md`):
//! a message naming the store, its absolute path, the offending version with
//! its kind (`modified`) and the exact command that resolves it — the refusal
//! banner of `specs/Local-State-Messages.md` § "Refusal banner", printed by
//! every command, on stderr. A command that needs the store fails; none
//! panics. That is planned (DBISO-M3, after DBISO-M2) and not built, so today
//! each case is a **known failure**: [`known_failure`] runs the spec's
//! assertions, requires them to fail, and requires today's failure to be the
//! one the issue records, so the reproduction cannot rot unnoticed. When
//! DBISO lands and the spec's assertions pass, the case fails as an
//! unexpected pass: drop its `known_failure` wrapper and it is the
//! regression test.
//!
//! @tag local-state-isolation
//! @tag integration
//! @spec specs/Local-State-Isolation.md#DBISO-AREQ6
//! @spec specs/Local-State-Messages.md#refusal-banner

#![cfg(unix)]

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::FromRawFd;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use ah_test_process_tree::ProcessTree;
use sha2::{Digest, Sha384};
use sqlx::Connection;

/// The issue file this test reproduces.
const ISSUE: &str = "issues/2026-10-26-a-dev-build-of-an-unpushed-branch-migrated-a-fleet-hosts-release-database-with-a-colliding-version.org";

/// The version both migrations were numbered with, and the migration this
/// build embeds there.
const VERSION: i64 = 20261025000100;
const EMBEDDED: &str = "imported_sessions_recording_generation";

/// The other branch's migration recorded at [`VERSION`] (as the tracking
/// table stores a description: spaces for the file name's `_`), and SQL whose
/// checksum stands in for its file's. Any checksum other than the embedded
/// file's is the shape.
const RECORDED: &str = "session prompt snapshots";
const RECORDED_SQL: &str = "CREATE TABLE session_prompt_snapshots (id INTEGER PRIMARY KEY);";

/// The two stores of a state root (`AH_HOME`): the CLI's, which the session
/// viewer's `LocalTaskManager` opens, and the daemon's.
#[derive(Debug, Clone, Copy)]
enum Store {
    State,
    Daemon,
}

impl Store {
    fn file(self) -> &'static str {
        match self {
            Self::State => "state.db",
            Self::Daemon => "daemon.sqlite",
        }
    }

    /// The store's name in messages and in `ah db repair --store`.
    fn name(self) -> &'static str {
        match self {
            Self::State => "state",
            Self::Daemon => "daemon",
        }
    }
}

/// Per-test log file, named (with its size) in assertion messages.
struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-cli-test-logs");
        std::fs::create_dir_all(&dir).expect("create the test log directory");
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0);
        let path = dir.join(format!("{test}-{}-{nanos}.log", std::process::id()));
        let file = File::create(&path).expect("create the test log");
        Self { path, file }
    }

    fn line(&mut self, message: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", message.as_ref());
    }
}

impl std::fmt::Display for TestLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        write!(f, "log={} ({size} bytes)", self.path.display())
    }
}

/// A scratch state root (`AH_HOME`) with both stores, created by this build;
/// the `collided` one records [`RECORDED`] at [`VERSION`].
struct StateRoot {
    /// Declared first, so it is dropped first: every process is torn down
    /// before the directories they use are removed.
    tree: ProcessTree,
    _tmp: tempfile::TempDir,
    ah_home: PathBuf,
    home: PathBuf,
    work: PathBuf,
    /// Holds the stand-in `claude` ([`STUB_CLAUDE`]), first on `PATH`.
    bin: PathBuf,
}

impl StateRoot {
    async fn new(test: &str, collided: Option<Store>) -> Self {
        let tmp = tempfile::tempdir().expect("tempdir");
        let ah_home = tmp.path().join("ah-home");
        let home = tmp.path().join("home");
        let work = tmp.path().join("work");
        let bin = tmp.path().join("bin");
        for dir in [&ah_home, &home, &work, &bin] {
            std::fs::create_dir_all(dir).expect("create a test directory");
        }
        let claude = bin.join("claude");
        std::fs::write(&claude, STUB_CLAUDE).expect("write the stand-in claude");
        std::fs::set_permissions(&claude, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .expect("make the stand-in claude executable");
        for store in [Store::State, Store::Daemon] {
            let path = ah_home.join(store.file());
            create_store(&path).await;
            if collided.is_some_and(|collided| collided.name() == store.name()) {
                record_the_collision(&path).await;
            }
        }
        Self {
            tree: ProcessTree::new(test),
            _tmp: tmp,
            ah_home,
            home,
            work,
            bin,
        }
    }

    fn path(&self, store: Store) -> PathBuf {
        self.ah_home.join(store.file())
    }

    /// `ah` with this root and nothing of the host's: its own home, no
    /// daemon or session of the caller's, no multiplexer.
    fn ah(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
        command
            .args(args)
            .current_dir(&self.work)
            .env("PATH", path_with(&self.bin))
            .env("AH_HOME", &self.ah_home)
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env("XDG_DATA_HOME", self.home.join(".local/share"))
            .env("XDG_STATE_HOME", self.home.join(".local/state"))
            .env("TMUX_TMPDIR", &self.home)
            .env("AH_DEV_MODE", "0")
            .env("NO_COLOR", "1")
            .env("TERM", "xterm-256color")
            .env_remove("TMUX")
            .env_remove("ZELLIJ")
            .env_remove("STY")
            .env_remove("AH_DAEMON_DB_PATH")
            .env_remove("AH_SESSION_ID")
            .env_remove("AH_TASK_MANAGER_SOCKET")
            .env_remove("AH_CMDTRACE_SOCKET")
            .env_remove("AH_RECORDINGS_DIR");
        command
    }
}

/// Create the store at `path` with this build's migrator.
async fn create_store(path: &Path) {
    let url = format!("sqlite:{}", path.display());
    let db = ah_local_db::Database::open(&url, &ah_local_db::PoolConfig::default())
        .await
        .unwrap_or_else(|error| panic!("create {}: {error}", path.display()));
    db.pool().close().await;
}

/// Rewrite the store's row at [`VERSION`] into the collision's shape: the
/// other branch's migration name and checksum, under this build's version.
async fn record_the_collision(path: &Path) {
    let url = format!("sqlite:{}", path.display());
    let mut connection = sqlx::SqliteConnection::connect(&url)
        .await
        .unwrap_or_else(|error| panic!("open {}: {error}", path.display()));
    let checksum = Sha384::digest(RECORDED_SQL.as_bytes()).to_vec();
    let updated = sqlx::query(
        "UPDATE ah_schema_migrations SET description = ?, checksum = ? WHERE version = ?",
    )
    .bind(RECORDED)
    .bind(checksum)
    .bind(VERSION)
    .execute(&mut connection)
    .await
    .unwrap_or_else(|error| panic!("rewrite {VERSION} in {}: {error}", path.display()));
    assert_eq!(
        updated.rows_affected(),
        1,
        "this build embeds {VERSION}_{EMBEDDED}, and the fresh store applied it"
    );
    connection.close().await.expect("close the store");
}

/// How one launch went.
#[derive(Debug)]
struct Launch {
    status: ExitStatus,
    timed_out: bool,
    /// Everything the process wrote (the PTY merges stdout and stderr; the
    /// headless case keeps stderr alone here).
    output: String,
}

impl Launch {
    fn panicked(&self) -> bool {
        self.output.contains("panicked at")
            // Release builds abort on a panic (status 134).
            || self.status.signal() == Some(libc::SIGABRT)
    }
}

/// Run `command` with a PTY of 120x40 as its controlling terminal, as an
/// interactive launch is, until it exits (or `timeout`, when it is killed).
fn run_in_pty(tree: &mut ProcessTree, mut command: Command, timeout: Duration) -> Launch {
    let mut master = -1;
    let mut slave = -1;
    let winsize = libc::winsize {
        ws_row: 40,
        ws_col: 120,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    #[cfg(target_vendor = "apple")]
    let mut winsize = winsize;
    // SAFETY: every pointer is valid for the call; the descriptors returned on
    // success are owned by the `File`s below.
    let result = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            #[cfg(target_vendor = "apple")]
            &mut winsize,
            #[cfg(not(target_vendor = "apple"))]
            &winsize,
        )
    };
    assert_ne!(result, -1, "openpty: {}", std::io::Error::last_os_error());
    // SAFETY: `openpty` succeeded and returned two new descriptors.
    let (mut master, slave) = unsafe { (File::from_raw_fd(master), File::from_raw_fd(slave)) };
    command
        .stdin(Stdio::from(slave.try_clone().expect("PTY stdin")))
        .stdout(Stdio::from(slave.try_clone().expect("PTY stdout")))
        .stderr(Stdio::from(slave));
    // SAFETY: between fork and exec this only makes the PTY the child's
    // controlling terminal, with async-signal-safe calls.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY as _, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    // Everything the launch starts carries the tree's marker (a daemon it
    // starts too), so tearing the tree down ends it all and releases the PTY.
    command.env(tree.marker(), "1");
    let mut child = command.spawn().expect("spawn ah");
    tree.adopt(child.id());
    drop(command);
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let mut buffer = [0u8; 8192];
        loop {
            match master.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(count) => bytes.extend_from_slice(&buffer[..count]),
            }
        }
        bytes
    });
    let (status, timed_out) = wait_for(&mut child, timeout);
    // A process the launch left behind holds the PTY open; end it so the
    // reader sees the end of the output.
    drop(tree.teardown());
    let bytes = reader.join().unwrap_or_default();
    Launch {
        status,
        timed_out,
        output: strip_ansi(&String::from_utf8_lossy(&bytes)),
    }
}

/// Run `command` without a terminal (stdin closed), keeping its stdout and
/// stderr together in `output`.
fn run_headless(
    tree: &mut ProcessTree,
    mut command: Command,
    output: &Path,
    timeout: Duration,
) -> Launch {
    let file = File::create(output).expect("output file");
    command
        .env(tree.marker(), "1")
        .stdin(Stdio::null())
        .stdout(file.try_clone().expect("output file"))
        .stderr(file);
    let mut child = command.spawn().expect("spawn ah");
    tree.adopt(child.id());
    let (status, timed_out) = wait_for(&mut child, timeout);
    drop(tree.teardown());
    Launch {
        status,
        timed_out,
        output: strip_ansi(&std::fs::read_to_string(output).unwrap_or_default()),
    }
}

fn wait_for(child: &mut std::process::Child, timeout: Duration) -> (ExitStatus, bool) {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait().expect("poll ah") {
            return (status, false);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            return (child.wait().expect("reap ah"), true);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// `text` without ANSI escape sequences (the session viewer draws with them).
fn strip_ansi(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\u{1b}' {
            plain.push(ch);
            continue;
        }
        match chars.next() {
            Some('[') => {
                for ch in chars.by_ref() {
                    if ('@'..='~').contains(&ch) {
                        break;
                    }
                }
            }
            Some(']') => {
                while let Some(ch) = chars.next() {
                    if ch == '\u{7}' {
                        break;
                    }
                    if ch == '\u{1b}' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    plain
}

/// The stand-in `claude`: it says it ran, with its arguments, and exits.
const STUB_CLAUDE: &str = "#!/bin/sh\necho \"stub-claude-ran $*\"\n";

/// What [`STUB_CLAUDE`] prints when it ran: one word, since the session
/// viewer redraws the agent's output and the PTY capture loses its spaces.
const AGENT_RAN: &str = "stub-claude-ran";

/// `PATH` with `bin` first.
fn path_with(bin: &Path) -> std::ffi::OsString {
    let mut dirs = vec![bin.to_path_buf()];
    dirs.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    std::env::join_paths(dirs).expect("a PATH")
}

/// The launch both shapes share: `ah claude` recording the agent directly,
/// with no sandbox around it (the launch, not the sandbox, is under test)
/// and no command-trace monitoring (no shim is injected into the agent).
const LAUNCH: [&str; 3] = ["claude", "--no-sandbox", "--no-monitoring"];

/// An interactive launch, as `ai --ah-lite claude` makes one: `ah claude`
/// in a PTY, which records the agent with its session viewer.
fn interactive_launch(root: &mut StateRoot) -> Launch {
    let command = root.ah(&LAUNCH);
    run_in_pty(&mut root.tree, command, Duration::from_secs(120))
}

/// A `-p` launch, as `ai --ah-lite claude -p …` makes one: no terminal, the
/// prompt passed through to the agent, which is recorded headless.
fn headless_launch(root: &mut StateRoot) -> Launch {
    let mut args = LAUNCH.to_vec();
    args.extend(["--", "-p", "say hi"]);
    let output = root.home.join("headless.output");
    let command = root.ah(&args);
    run_headless(&mut root.tree, command, &output, Duration::from_secs(120))
}

/// What DBISO-AREQ6 and the refusal banner require of a launch against a
/// root whose `store` is unrecognized: each violation, in words.
fn spec_violations(
    launch: &Launch,
    root: &StateRoot,
    store: Store,
    needs_store: bool,
) -> Vec<String> {
    let mut violations = Vec::new();
    if launch.timed_out {
        violations.push("the launch did not end".to_owned());
    }
    if launch.panicked() {
        violations.push("the launch panicked".to_owned());
    }
    let path = root.path(store).display().to_string();
    let banner = launch.output.lines().find(|line| {
        line.starts_with("ah: error: ") && line.contains(&path) && line.contains(store.name())
    });
    if banner.is_none() {
        violations.push(format!(
            "no `ah: error:` line names the {} database and its path {path}",
            store.name()
        ));
    }
    let modified =
        format!("modified: {VERSION} (applied: session_prompt_snapshots; this build: {EMBEDDED})");
    if !launch.output.contains(&modified) {
        violations.push(format!("no `{modified}` line"));
    }
    let repair = format!("ah db repair --store {}", store.name());
    if !launch.output.contains(&repair) {
        violations.push(format!(
            "the command that resolves it, `{repair}`, is not named"
        ));
    }
    if needs_store && launch.status.success() {
        violations.push("a launch that needs the store succeeded without it".to_owned());
    }
    violations
}

/// Run a case that the spec's behaviour does not yet hold for.
///
/// `violations` are the spec's assertions that fail; `today` checks that
/// the launch failed the way [`ISSUE`] records (an `Err` when it did not).
/// The case passes while both hold: the spec's assertions fail, for the
/// recorded reason. It fails when the spec's assertions pass (DBISO fixed it:
/// remove this wrapper so the case asserts the spec alone) and when today's
/// failure changed (the reproduction no longer reproduces what the issue
/// records: find out why before touching the test).
fn known_failure(log: &mut TestLog, violations: Vec<String>, today: Result<(), String>) {
    log.line(format!(
        "spec violations (expected, {ISSUE}): {violations:#?}"
    ));
    log.line(format!("today's failure as recorded: {today:?}"));
    assert!(
        !violations.is_empty(),
        "UNEXPECTED PASS: the launch now behaves as DBISO-AREQ6 requires. Remove the \
         known_failure wrapper so this case is the regression test, and update {ISSUE}: {log}"
    );
    if let Err(changed) = today {
        panic!(
            "the known failure changed: {changed}. The case still violates the spec \
             ({violations:?}), but not the way {ISSUE} records: {log}"
        );
    }
}

/// The negative control: with both stores intact, both launches run the
/// agent and succeed, with no panic and no error. Without it, the known
/// failures below could be failures of the harness.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn launches_against_an_intact_state_root_run_the_agent() {
    const TEST: &str = "launches_against_an_intact_state_root_run_the_agent";
    let mut log = TestLog::new(TEST);
    let mut root = StateRoot::new(TEST, None).await;
    for (shape, launch) in [
        ("interactive", interactive_launch(&mut root)),
        ("headless", headless_launch(&mut root)),
    ] {
        log.line(format!("{shape}: {launch:#?}"));
        assert!(
            !launch.timed_out && launch.status.success() && !launch.panicked(),
            "the {shape} launch succeeds: {log}"
        );
        assert!(
            !launch.output.contains("ah: error:"),
            "the {shape} launch reports no error: {log}"
        );
        assert!(
            launch.output.contains(AGENT_RAN),
            "the {shape} launch ran the agent: {log}"
        );
    }
}

/// `state.db` collided — the store `LocalTaskManager` opens: the interactive
/// launch must refuse with the banner and exit 1. Today it panics in
/// `ah-tui`'s `record.rs` ("Failed to create local task manager", wrapping
/// the runner's "migration 20261025000100 was previously applied but has
/// been modified"), which names neither store, path nor fix; a release build
/// aborts there with status 134.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interactive_launch_refuses_a_state_database_with_a_modified_migration() {
    const TEST: &str = "interactive_launch_refuses_a_state_database_with_a_modified_migration";
    let mut log = TestLog::new(TEST);
    let mut root = StateRoot::new(TEST, Some(Store::State)).await;
    let launch = interactive_launch(&mut root);
    log.line(format!("interactive: {launch:#?}"));
    let violations = spec_violations(&launch, &root, Store::State, true);
    let today = if launch.panicked()
        && launch.output.contains("Failed to create local task manager")
        && launch.output.contains(&format!(
            "migration {VERSION} was previously applied but has been modified"
        ))
        && !launch.output.contains(AGENT_RAN)
    {
        Ok(())
    } else {
        Err("the interactive launch did not panic creating the local task manager".to_owned())
    };
    known_failure(&mut log, violations, today);
}

/// `state.db` collided, headless (`-p`): the recorder never opens it, so the
/// launch runs — but every command must still print the banner for the
/// unrecognized store (Local-State-Messages.md § "Refusal banner"). Today it
/// says nothing: the store's state reaches no one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn headless_launch_reports_a_state_database_with_a_modified_migration() {
    const TEST: &str = "headless_launch_reports_a_state_database_with_a_modified_migration";
    let mut log = TestLog::new(TEST);
    let mut root = StateRoot::new(TEST, Some(Store::State)).await;
    let launch = headless_launch(&mut root);
    log.line(format!("headless: {launch:#?}"));
    let violations = spec_violations(&launch, &root, Store::State, false);
    let today = if launch.status.success()
        && !launch.panicked()
        && launch.output.contains(AGENT_RAN)
        && !launch.output.contains("previously applied but has been modified")
    {
        Ok(())
    } else {
        Err("the headless launch no longer succeeds silently".to_owned())
    };
    known_failure(&mut log, violations, today);
}

/// `daemon.sqlite` collided — the shape the operator's report names: the
/// banner must name the daemon database on every launch. Today the launch
/// runs the agent and prints one line, "could not open the session database
/// at sqlite:…/daemon.sqlite, so this run registers no session", with the
/// runner's error: the path, but not the store, the migrations or the fix
/// (and it is prefixed `ah review:` on an `ah claude` launch).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interactive_launch_reports_a_daemon_database_with_a_modified_migration() {
    const TEST: &str = "interactive_launch_reports_a_daemon_database_with_a_modified_migration";
    let mut log = TestLog::new(TEST);
    let mut root = StateRoot::new(TEST, Some(Store::Daemon)).await;
    let launch = interactive_launch(&mut root);
    log.line(format!("interactive: {launch:#?}"));
    let violations = spec_violations(&launch, &root, Store::Daemon, false);
    let unregistered = format!(
        "could not open the session database at sqlite:{}, so this run registers no session",
        root.path(Store::Daemon).display()
    );
    let today = if launch.status.success()
        && !launch.panicked()
        && launch.output.contains(AGENT_RAN)
        && launch.output.contains(&unregistered)
        && launch.output.contains(&format!(
            "migration {VERSION} was previously applied but has been modified"
        )) {
        Ok(())
    } else {
        Err("the launch no longer runs the agent unregistered with only the open error".to_owned())
    };
    known_failure(&mut log, violations, today);
}
