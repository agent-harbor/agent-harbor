// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![cfg(target_os = "windows")]

//! End-to-end lifecycle of the AgentHarborFS **interpose session
//! backstore** that `ah sandbox` creates on Windows.
//!
//! # The defect
//!
//! `<volume>\AgentHarbor\agentharborfs-backstores\interpose-sessions`
//! accumulated one ~1.9 GB `agentharborfs-interpose-backstore-<rand>`
//! directory per sandbox session that did not end tidily. The backstore
//! was a `tempfile::TempDir`:
//!
//! - when `ah` was killed (harness timeout, `TerminateProcess`, `Ctrl+C`)
//!   no destructor ran, and nothing else ever looked at the directory;
//! - when `ah` exited normally but a background process of the sandbox tree
//!   was still being torn down by the kill-on-close job, that process still
//!   held a backstore file open without `FILE_SHARE_DELETE`, the
//!   `TempDir`'s `remove_dir_all` failed, and the failure was swallowed;
//! - the daemon was not in any job, so killing `ah` orphaned it.
//!
//! # What these tests pin
//!
//! - **(a)** a completed session — including one that leaves a background
//!   process holding a backstore file — leaves nothing behind;
//! - **(b)** a killed session's backstore is reclaimed by the next
//!   session's startup sweep;
//! - **(c)** a live session's backstore is never swept by another
//!   session's startup, and the live session keeps working.
//!
//! # How the tests reach the session backstore
//!
//! In the current Windows design the workspace drive is redirected to the
//! WinFsp branch by a per-process device map, so plain workspace writes are
//! served by the WinFsp host and never touch the interpose daemon. Paths
//! promoted with `--overlay` (overlay-backed caches, spec § 5.2 row 2) are
//! served by the daemon: their writes copy up into the session backstore,
//! and the daemon's first open materializes the workspace's lower layer
//! there too (which is why a leaked bench session weighed ~1.9 GB — a copy
//! of the Nim checkout). Every test therefore writes into an `--overlay`
//! directory, so the backstore under test is the one actually in use.
//!
//! Every test points `AH_AGENTHARBORFS_BACKSTORE_BASE` at its own temp
//! directory, so no test ever sweeps (or even lists) the machine's real
//! backstore base, and isolates `HOME` / `USERPROFILE` / `APPDATA` /
//! `CODEX_HOME`. Each test writes a unique log and reports its path on
//! failure.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

#[path = "common/bounded_command.rs"]
mod bounded_command;

const INTERPOSE_SESSIONS_DIR: &str = "interpose-sessions";
const LEASE_SUFFIX: &str = ".lease";

fn ah_binary_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(dir: &Path, test: &str) -> Self {
        let path = dir.join(format!("{test}.log"));
        let file = std::fs::File::create(&path).expect("create test log");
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

/// Everything one test owns: an isolated backstore base, isolated profile
/// directories, a git workspace, and a log directory that survives the
/// test so a failure can be inspected.
struct Fixture {
    _root: tempfile::TempDir,
    base: PathBuf,
    workspace: PathBuf,
    /// Promoted with `--overlay`: writes here are served by the interpose
    /// daemon and land in its session backstore.
    cache: PathBuf,
    profile: PathBuf,
    logs: PathBuf,
}

impl Fixture {
    fn new(test: &str) -> Self {
        let root = tempfile::Builder::new()
            .prefix("ah-backstore-lifecycle-")
            .tempdir()
            .expect("fixture root");
        let base = root.path().join("backstore-base");
        let workspace = root.path().join("workspace");
        let profile = root.path().join("profile");
        let cache = root.path().join("cache");
        for dir in [&base, &workspace, &profile, &cache] {
            std::fs::create_dir_all(dir).expect("fixture dir");
        }
        for sub in ["AppData/Roaming", "AppData/Local", ".codex"] {
            std::fs::create_dir_all(profile.join(sub)).expect("profile dir");
        }
        let status = Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(&workspace)
            .status()
            .expect("git init");
        assert!(status.success(), "git init failed");
        std::fs::write(workspace.join("lower.txt"), b"lower\n").expect("seed workspace");

        let logs = std::env::temp_dir()
            .join("ah-cli-test-logs")
            .join(format!("{test}-{}", std::process::id()));
        std::fs::create_dir_all(&logs).expect("log dir");
        Self {
            _root: root,
            base,
            workspace,
            cache,
            profile,
            logs,
        }
    }

    fn sessions_dir(&self) -> PathBuf {
        self.base.join(INTERPOSE_SESSIONS_DIR)
    }

    /// `<cache>\<name>`, spelled for a `cmd.exe` script.
    fn cached(&self, name: &str) -> String {
        self.cache.join(name).display().to_string()
    }

    /// `ah sandbox --fs-snapshots agentharborfs-interpose
    /// --overlay <cache> -- cmd /c <script>`.
    fn sandbox_command(&self, script: &str) -> Command {
        let mut cmd = Command::new(ah_binary_path());
        cmd.args([
            "sandbox",
            "--fs-snapshots",
            "agentharborfs-interpose",
            "--overlay",
        ])
        .arg(&self.cache)
        .args(["--", "cmd.exe", "/d", "/c", script])
        .current_dir(&self.workspace)
        .env("AH_AGENTHARBORFS_BACKSTORE_BASE", &self.base)
        .env("HOME", &self.profile)
        .env("USERPROFILE", &self.profile)
        .env("APPDATA", self.profile.join("AppData").join("Roaming"))
        .env("LOCALAPPDATA", self.profile.join("AppData").join("Local"))
        .env("CODEX_HOME", self.profile.join(".codex"))
        .stdin(Stdio::null());
        cmd
    }

    fn run(&self, log: &mut TestLog, script: &str) -> bounded_command::BoundedOutput {
        let out =
            bounded_command::output_within(self.sandbox_command(script), Duration::from_secs(300));
        log.line(format!(
            "--- run `{script}` -> {:?}\n--- stdout\n{}\n--- stderr\n{}",
            out.status_code, out.stdout, out.stderr
        ));
        out
    }

    /// Start a session in the background; its output goes to files (a
    /// killed `ah`'s children could otherwise hold our pipes open).
    fn spawn(&self, name: &str, script: &str) -> Child {
        let stdout = std::fs::File::create(self.logs.join(format!("{name}.stdout"))).unwrap();
        let stderr = std::fs::File::create(self.logs.join(format!("{name}.stderr"))).unwrap();
        let mut cmd = self.sandbox_command(script);
        cmd.stdout(stdout).stderr(stderr);
        cmd.spawn().expect("spawn ah sandbox")
    }

    fn read_output(&self, name: &str) -> String {
        let out =
            std::fs::read_to_string(self.logs.join(format!("{name}.stdout"))).unwrap_or_default();
        let err =
            std::fs::read_to_string(self.logs.join(format!("{name}.stderr"))).unwrap_or_default();
        format!("--- {name} stdout\n{out}\n--- {name} stderr\n{err}")
    }
}

/// cmd.exe cannot search a `PATH` longer than this many characters: past it,
/// every bare command name — `ping` included — "is not recognized"
/// (<https://learn.microsoft.com/en-us/troubleshoot/windows-client/shell-experience/command-line-string-limitation>;
/// measured 2026-10-13: 8191 resolves, 8192 does not). The long-lived
/// sessions below sleep with `ping`, so a `PATH` past it ends them at once.
const CMD_EXE_MAX_SEARCHABLE_PATH_CHARS: usize = 8191;

/// The length of this process's `PATH`, which `ah sandbox` hands its child
/// (prefixed with `ah`'s directory unless that is already on it).
fn host_path_chars() -> usize {
    use std::os::windows::ffi::OsStrExt as _;
    std::env::var_os("PATH").map(|p| p.encode_wide().count()).unwrap_or(0)
}

/// Why a session that had to stay alive ended on its own, for the panic
/// message: its exit status and captured output.
fn ended_early(child: &mut Child, fx: &Fixture, name: &str) -> Option<String> {
    let status = child.try_wait().ok().flatten()?;
    Some(format!(
        "the `{name}` session ENDED on its own ({status:?}) while it had to be \
         running — its sleeper never ran, so whatever is asserted next is a \
         consequence, not the cause. The test process's PATH is {} characters \
         (cmd.exe searches at most {CMD_EXE_MAX_SEARCHABLE_PATH_CHARS}). {}",
        host_path_chars(),
        fx.read_output(name)
    ))
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default();
    names.sort();
    names
}

/// The one live session under `sessions`: its directory (and the path its
/// lease has, or would have), once the directory holds at least one
/// upper-layer entry. Deliberately does not require the lease to exist, so
/// that against a build without leases the tests fail on the *behaviour*
/// they pin rather than on the layout.
fn wait_for_session_with_content(sessions: &Path, timeout: Duration) -> Option<(PathBuf, PathBuf)> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        for name in entries(sessions) {
            if name.ends_with(LEASE_SUFFIX) {
                continue;
            }
            let dir = sessions.join(&name);
            if dir.is_dir() && !entries(&dir).is_empty() {
                return Some((dir, sessions.join(format!("{name}{LEASE_SUFFIX}"))));
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    None
}

/// Wait until no process holds `lease` any more — i.e. the killed `ah` and
/// everything in its kill-on-close jobs have been reaped. Only a
/// precondition for the next step; the reclaim itself is the product's.
fn wait_until_unheld(lease: &Path, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(file) = std::fs::OpenOptions::new().read(true).open(lease) {
            if file.try_lock().is_ok() {
                let _ = file.unlock();
                return true;
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

/// (a) A session whose command leaves a background process holding a
/// backstore file open (without `FILE_SHARE_DELETE`, as cmd's redirect
/// does) must still leave nothing behind when `ah` returns.
#[test]
fn completed_session_leaves_no_backstore_even_with_a_background_straggler() {
    const TEST: &str = "completed_session_leaves_no_backstore";
    let fx = Fixture::new(TEST);
    let mut log = TestLog::new(&fx.logs, TEST);

    let script = format!(
        "echo written> {upper} & start /b ping -n 30 127.0.0.1 >{held}",
        upper = fx.cached("upper.txt"),
        held = fx.cached("held.txt"),
    );
    let out = fx.run(&mut log, &script);
    assert_eq!(out.status_code, Some(0), "sandbox failed; {log}");
    assert!(
        entries(&fx.cache).is_empty(),
        "precondition: overlay writes must land in the session backstore, not the host \
         cache directory (found {:?}); {log}",
        entries(&fx.cache)
    );
    assert!(
        fx.sessions_dir().is_dir(),
        "precondition: the session backstore must have been placed under the isolated \
         base {}; {log}",
        fx.base.display()
    );
    let left = entries(&fx.sessions_dir());
    log.line(format!("left behind: {left:?}"));
    assert!(
        left.is_empty(),
        "a completed sandbox session left {left:?} in {}; {log}",
        fx.sessions_dir().display()
    );
}

/// (b) Killing `ah` mid-session (no destructor runs) leaves its backstore
/// behind; the next session's startup sweep must reclaim it.
#[test]
fn killed_session_backstore_is_reclaimed_by_the_next_session() {
    const TEST: &str = "killed_session_backstore_is_reclaimed";
    let fx = Fixture::new(TEST);
    let mut log = TestLog::new(&fx.logs, TEST);

    let script = format!(
        "echo doomed> {} & ping -n 120 127.0.0.1 >nul",
        fx.cached("upper.txt")
    );
    let mut victim = fx.spawn("victim", &script);
    let found = wait_for_session_with_content(&fx.sessions_dir(), Duration::from_secs(120));
    let Some((victim_dir, victim_lease)) = found else {
        if let Some(why) = ended_early(&mut victim, &fx, "victim") {
            panic!("{why}; {log}");
        }
        let _ = victim.kill();
        let _ = victim.wait();
        panic!(
            "the victim session never materialised a backstore under {} ({:?}); {}; {log}",
            fx.sessions_dir().display(),
            entries(&fx.sessions_dir()),
            fx.read_output("victim")
        );
    };
    log.line(format!("victim backstore {}", victim_dir.display()));
    // The test is about a session killed while it runs; one that already
    // ended by itself proves nothing about the sweep.
    if let Some(why) = ended_early(&mut victim, &fx, "victim") {
        panic!("{why}; {log}");
    }

    // TerminateProcess: exactly what a harness timeout does.
    victim.kill().expect("kill ah");
    let _ = victim.wait();
    assert!(
        victim_dir.is_dir(),
        "precondition: a killed ah cannot remove its own backstore; {log}"
    );
    assert!(
        !victim_lease.exists() || wait_until_unheld(&victim_lease, Duration::from_secs(30)),
        "after `ah` was killed its lease stayed held for 30 s: the \
         agentharborfs-daemon (or a sandboxed process) outlived it instead of \
         dying with ah's kill-on-close jobs; {}; {log}",
        fx.read_output("victim")
    );

    let out = fx.run(&mut log, &format!("echo next> {}", fx.cached("next.txt")));
    assert_eq!(out.status_code, Some(0), "follow-up session failed; {log}");
    let left = entries(&fx.sessions_dir());
    log.line(format!("left behind after follow-up: {left:?}"));
    assert!(
        !victim_dir.exists() && !victim_lease.exists(),
        "the killed session's backstore {} was not reclaimed by the next session's \
         startup sweep (left: {left:?}); {log}",
        victim_dir.display()
    );
    assert!(left.is_empty(), "left: {left:?}; {log}");
}

/// (c) Starting a session sweeps; it must never touch a session that is
/// still running, which must go on to read back what it wrote.
#[test]
fn live_session_backstore_survives_another_sessions_startup_sweep() {
    const TEST: &str = "live_session_backstore_survives_sweep";
    let fx = Fixture::new(TEST);
    let mut log = TestLog::new(&fx.logs, TEST);

    let upper = fx.cached("upper.txt");
    let mut live = fx.spawn(
        "live",
        &format!("echo still-here> {upper} & ping -n 15 127.0.0.1 >nul & type {upper}"),
    );
    let found = wait_for_session_with_content(&fx.sessions_dir(), Duration::from_secs(120));
    let Some((live_dir, live_lease)) = found else {
        if let Some(why) = ended_early(&mut live, &fx, "live") {
            panic!("{why}; {log}");
        }
        let _ = live.kill();
        let _ = live.wait();
        panic!(
            "the live session never materialised a backstore ({:?}); {}; {log}",
            entries(&fx.sessions_dir()),
            fx.read_output("live")
        );
    };
    let before = entries(&live_dir);
    log.line(format!(
        "live backstore {} holds {before:?}",
        live_dir.display()
    ));

    let out = fx.run(&mut log, &format!("echo other> {}", fx.cached("other.txt")));
    assert_eq!(out.status_code, Some(0), "concurrent session failed; {log}");
    let after = entries(&live_dir);
    log.line(format!("after concurrent session: {after:?}"));
    if !(live_dir.is_dir() && live_lease.is_file()) {
        // A session that ended by itself removed its own backstore; that is
        // not the sweep's doing, so say what actually happened.
        if let Some(why) = ended_early(&mut live, &fx, "live") {
            panic!("{why}; {log}");
        }
    }
    assert!(
        live_dir.is_dir() && live_lease.is_file(),
        "a concurrent session's startup sweep removed a LIVE session's backstore; {log}"
    );
    let lost: Vec<&String> = before.iter().filter(|name| !after.contains(name)).collect();
    assert!(lost.is_empty(), "a live backstore lost {lost:?}; {log}");

    let status = live.wait().expect("wait live session");
    let output = fx.read_output("live");
    log.line(&output);
    assert!(
        status.success(),
        "the live session failed: {status:?}; {log}"
    );
    assert!(
        output.contains("still-here"),
        "the live session could not read back what it wrote; {log}"
    );
    let left = entries(&fx.sessions_dir());
    assert!(left.is_empty(), "left: {left:?}; {log}");
}

/// The premise of (a)–(c), pinned on its own: the sandboxed `cmd.exe`
/// resolves a System32 tool by its bare name, as `cmd.exe` on the host does.
/// The long-lived sessions above sleep with `ping`; when it "is not
/// recognized" they end at once and the lifecycle tests report a
/// consequence (a vanished backstore) instead of the cause.
///
/// Regression test for agent-harbor-pm `issues/2026-10-12-the-backstore-
/// lifecycle-tests-sandboxed-cmd-cannot-find-ping-under-nextest.md`: under
/// nextest the test process's `PATH` was 8402 characters — mostly entries
/// naming no directory, inherited from the user's environment — and cmd.exe
/// searches no `PATH` longer than 8191. `scripts/run-test-suite.sh` now drops
/// duplicate and missing entries (`scripts/lib/windows-search-path.sh`), and
/// `ah sandbox` no longer adds a second copy of its own directory.
#[test]
fn sandboxed_cmd_resolves_a_system32_tool_by_bare_name() {
    const TEST: &str = "sandboxed_cmd_resolves_system32_tool";
    let fx = Fixture::new(TEST);
    let mut log = TestLog::new(&fx.logs, TEST);
    let path_chars = host_path_chars();
    log.line(format!("test process PATH: {path_chars} characters"));

    let out = fx.run(&mut log, "where ping");
    assert!(
        out.status_code == Some(0) && out.stdout.to_ascii_lowercase().contains("ping.exe"),
        "the sandboxed cmd.exe could not resolve `ping` by its name (exit {:?}). The \
         test process's PATH is {path_chars} characters and cmd.exe searches at most \
         {CMD_EXE_MAX_SEARCHABLE_PATH_CHARS}: past that it resolves no bare name at \
         all, inside the sandbox or out; {log}",
        out.status_code
    );
}
