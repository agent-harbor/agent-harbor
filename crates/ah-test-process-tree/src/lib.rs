// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tear down every process an integration test started.
//!
//! # Why this crate exists
//!
//! A live test that drives a real recorder starts a deep process tree: the
//! recorder, the launcher it runs, the agent, the agent's MCP servers and the
//! commands the agent runs. Any of them may leave its parent's process group
//! (`setsid`, which every Node.js `detached` spawn performs) or outlive its
//! parent (re-parented to `launchd`/init). A test that kills only its direct
//! child on a failure path leaves all of that running; such processes were
//! found on a development host 11–19 hours after the failed runs that
//! started them.
//!
//! # What a [`ProcessTree`] tears down
//!
//! Three nets, each catching what the previous one cannot:
//!
//! 1. **The process group.** Every root the tree spawns leads its own group
//!    (`process_group(0)`), which is signalled as a whole.
//! 2. **Parent links.** The descendants of each root that is still running
//!    are proven by parent links, which survive `setsid`, through
//!    [`ah_proc_contain::walk`], and signalled by identity (PID and start
//!    time), so even after their parent is gone.
//! 3. **The environment marker.** Every root is started with a per-tree
//!    environment variable ([`ProcessTree::marker`]), which its descendants
//!    inherit. Every process of this user that carries it is stopped and
//!    killed, pass after pass until none is left, whatever its group, session
//!    or parent — including one already re-parented to `launchd`/init, which no
//!    parent link leads to any more — and so is every process group a marked
//!    process leads: what joined such a group was started by the tree, whether
//!    or not its environment still shows the marker. That covers a process
//!    that cleared its environment, and one whose environment can no longer
//!    be read because it rewrote its argument area: on macOS
//!    `KERN_PROCARGS2` then returns no environment at all, which is what
//!    Node.js does when a program sets `process.title` (`npm exec` does).
//!    Marker names are unique per tree, so trees nest: a process started
//!    under two trees carries both markers.
//!
//! Everything the nets reach is stopped (`SIGSTOP`) before anything is
//! killed, so nothing forks past the teardown and no kill cuts the parent
//! link or removes the group leader another net still needs; then it is all
//! killed (`SIGKILL`), and the marker is swept until nothing carries it.
//!
//! # When
//!
//! * When the tree is dropped: after a passing test, and after a failed
//!   assertion or any other panic (unwinding drops it). A teardown that leaves
//!   a marked process running fails a test that has not already failed.
//! * When the test process receives `SIGTERM`, `SIGINT`, `SIGHUP` or `SIGQUIT`:
//!   every live tree is torn down, then the signal's default action is taken.
//!   That is how cargo-nextest ends a test that overruns its `slow-timeout`
//!   (`SIGTERM` to the test's process group, `SIGKILL` after the grace period)
//!   and what Ctrl-C delivers; the roots have left the test's process group, so
//!   the runner's group signal no longer reaches them by itself.
//!
//! A test process killed with `SIGKILL` runs no teardown; whatever it started
//! keeps running. On Linux the marker still names it -- every marker starts
//! with [`MARKER_PREFIX`], so `grep -l AH_TEST_PROCESS_TREE_ /proc/*/environ`
//! finds it -- and `scripts/cleanup-test-processes.sh`, which the test runner
//! calls at startup and exit, reclaims what it can attribute.
//!
//! On macOS the marker is not a usable handle on such a leak. `ps -E` reads
//! the environment from `KERN_PROCARGS2`, and the kernel redacts it there for
//! an Apple platform binary; `/bin/sh` is one. Measured on an m3 runner on
//! 2026-11-24, two orphaned `/bin/sh -c` loops printed 116 characters of argv
//! and no environment at all under `ps -E -ww -p`, root included, while a
//! nix-store `sleep` carrying the same marker printed 2913 characters with it.
//! A leaked process is attributed by its arguments there -- the private
//! test-run namespace (`.aht-<worktree hash>/run-<pid>`) it was given is in
//! them -- which is what `scripts/cleanup-test-processes.sh` matches.
//!
//! # Usage
//!
//! ```no_run
//! # #[cfg(unix)]
//! # fn example() -> std::io::Result<()> {
//! let mut tree = ah_test_process_tree::ProcessTree::new("my_test");
//! let child = tree.spawn(std::process::Command::new("sleep").arg("600"))?;
//! assert!(child.try_wait()?.is_none());
//! // Whatever happens next, `sleep` and anything it starts are torn down when
//! // `tree` is dropped.
//! # Ok(())
//! # }
//! ```
//!
//! # Stand-in executables
//!
//! A test that writes a stand-in program and runs it (or has the code under
//! test run it) writes it with [`write_executable`], which closes the race
//! that makes a freshly written file fail to execute with `ETXTBSY` while
//! other test threads spawn processes (see [`executable`]).
//!
//! # Reaping
//!
//! A test that proves code reaps the helpers it spawns asks the Linux-only
//! `children` module which of them are still children of the test process.
//!
//! Unix only: on other targets the crate is empty.

#![cfg(unix)]

pub mod children;
pub mod executable;
mod scan;

pub use executable::{retry_while_text_file_busy, write_executable, write_executable_with_mode};

use std::collections::BTreeMap;
use std::io;
use std::os::unix::process::CommandExt as _;
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use ah_proc_contain::walk;

pub use scan::{MarkedProcess, marked_processes};

/// What every tree's marker variable starts with.
pub const MARKER_PREFIX: &str = "AH_TEST_PROCESS_TREE_";

/// The signals that tear every live tree down before their default action.
const TERMINATION_SIGNALS: [libc::c_int; 4] =
    [libc::SIGTERM, libc::SIGINT, libc::SIGHUP, libc::SIGQUIT];

/// How long the marker sweep keeps killing before it reports survivors.
const SWEEP_BUDGET: Duration = Duration::from_secs(10);

/// The pause between sweep passes (killed processes need a moment to exit).
const SWEEP_PAUSE: Duration = Duration::from_millis(20);

/// How long a killed root this tree owns is waited for.
const REAP_BUDGET: Duration = Duration::from_secs(5);

/// The longest test-name part of a marker.
const MAX_MARKER_NAME: usize = 48;

/// Walk passes before the descendants of a root that keeps starting new ones
/// are taken as they are (each pass stops every one it proves, so a tree
/// settles in two).
const MAX_WALK_PASSES: usize = 16;

/// A root: a process this tree spawned, leading its own process group.
struct Root {
    pid: i32,
    /// Its start time when spawned (`0` if it could not be read: no walk).
    start: u64,
    /// The handle, when this tree owns (and so reaps) the process.
    child: Option<Child>,
}

/// What the termination-signal path needs to tear a tree down.
#[derive(Clone)]
struct Registration {
    marker: String,
    roots: Vec<(i32, u64)>,
}

/// Every live tree, by id, for the termination-signal path.
static LIVE: Mutex<BTreeMap<u64, Registration>> = Mutex::new(BTreeMap::new());

/// Tree ids (and the uniqueness of markers within this process).
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Whether the termination-signal thread was started.
static SIGNAL_TEARDOWN: OnceLock<()> = OnceLock::new();

/// Every process one test starts (see the crate docs). Dropping it tears
/// them all down.
pub struct ProcessTree {
    id: u64,
    test: String,
    marker: String,
    roots: Vec<Root>,
}

impl ProcessTree {
    /// A tree for the test named `test` (the name goes into its marker, for
    /// diagnostics), with a marker unique on this host: the test name, this
    /// process's PID, a per-process sequence number and the time.
    #[must_use]
    pub fn new(test: &str) -> Self {
        tear_down_on_termination_signals();
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let name: String = test
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .take(MAX_MARKER_NAME)
            .collect();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.subsec_nanos())
            .unwrap_or(0);
        let marker = format!("{MARKER_PREFIX}{name}_{}_{id}_{nanos}", std::process::id());
        lock_live().insert(
            id,
            Registration {
                marker: marker.clone(),
                roots: Vec::new(),
            },
        );
        Self {
            id,
            test: test.to_string(),
            marker,
            roots: Vec::new(),
        }
    }

    /// The name of the environment variable every process of this tree
    /// carries.
    #[must_use]
    pub fn marker(&self) -> &str {
        &self.marker
    }

    /// Make `command` start a root of this tree: it carries the marker and
    /// leads its own process group. For a command spawned elsewhere (a Tokio
    /// command, through `as_std_mut`), pass the child's PID to
    /// [`ProcessTree::adopt`] right after spawning it.
    pub fn tag<'c>(&self, command: &'c mut Command) -> &'c mut Command {
        command.env(&self.marker, &self.test).process_group(0)
    }

    /// Spawn `command` as a root of this tree, which owns the child: it is
    /// waited for when the tree is torn down.
    pub fn spawn(&mut self, command: &mut Command) -> io::Result<&mut Child> {
        self.tag(command);
        let child = command.spawn()?;
        let pid = pid_of(child.id());
        let index = self.roots.len();
        self.add_root(pid, Some(child));
        match self.roots.get_mut(index).and_then(|root| root.child.as_mut()) {
            Some(child) => Ok(child),
            None => Err(io::Error::other("the spawned root was not recorded")),
        }
    }

    /// Run `command` as a root of this tree to completion and collect its
    /// output, as [`Command::output`] does (standard input from `/dev/null`,
    /// standard output and error captured — whatever the command set). What
    /// it leaves running is torn down with the tree.
    pub fn output(&mut self, command: &mut Command) -> io::Result<Output> {
        self.tag(command)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = command.spawn()?;
        self.add_root(pid_of(child.id()), None);
        child.wait_with_output()
    }

    /// Take the process `pid` — spawned from a command [`ProcessTree::tag`]ged
    /// by this tree, owned and reaped by the caller — as a root of this tree.
    pub fn adopt(&mut self, pid: u32) {
        self.add_root(pid_of(pid), None);
    }

    fn add_root(&mut self, pid: i32, child: Option<Child>) {
        // Read while the root is an unreaped child: its PID cannot name
        // another process yet.
        let start = walk::start_time(pid).unwrap_or(0);
        self.roots.push(Root { pid, start, child });
        self.register();
    }

    fn register(&self) {
        if let Some(registration) = lock_live().get_mut(&self.id) {
            registration.roots = self.roots.iter().map(|root| (root.pid, root.start)).collect();
        }
    }

    /// The live processes that carry this tree's marker.
    #[must_use]
    pub fn marked(&self) -> Vec<MarkedProcess> {
        marked_processes(&self.marker)
    }

    /// Tear the tree down now (see the crate docs), waiting for the roots it
    /// owns. Returns the marked processes still running afterwards (none,
    /// unless a process could not be killed). The tree stays usable; dropping
    /// it tears down whatever was started since.
    pub fn teardown(&mut self) -> Vec<MarkedProcess> {
        let roots: Vec<(i32, u64)> = self.roots.iter().map(|root| (root.pid, root.start)).collect();
        let survivors = tear_down(&self.marker, &roots);
        let deadline = Instant::now() + REAP_BUDGET;
        for root in &mut self.roots {
            if let Some(child) = root.child.as_mut() {
                while matches!(child.try_wait(), Ok(None)) && Instant::now() < deadline {
                    std::thread::sleep(SWEEP_PAUSE);
                }
            }
        }
        self.roots.clear();
        self.register();
        survivors
    }
}

impl Drop for ProcessTree {
    fn drop(&mut self) {
        let survivors = self.teardown();
        lock_live().remove(&self.id);
        if survivors.is_empty() {
            return;
        }
        let listed: Vec<String> = survivors.iter().map(ToString::to_string).collect();
        let message = format!(
            "the teardown of test {}'s process tree left {} process(es) carrying {} running: {}",
            self.test,
            survivors.len(),
            self.marker,
            listed.join("; ")
        );
        if std::thread::panicking() {
            report(&message);
        } else {
            panic!("{message}");
        }
    }
}

/// Write `message` to the test's standard error.
///
/// Test-support output (the "Test Code" exception of
/// `specs/Logging-Guidelines.md`): a test process configures no logging, and
/// what this reports — a teardown that could not kill a process, while the
/// test is already failing or the process is ending on a signal — has to reach
/// the output the test runner captures.
#[allow(clippy::disallowed_methods)]
fn report(message: &str) {
    eprintln!("ah-test-process-tree: {message}");
}

/// `pid` as a `pid_t` (PIDs always fit).
fn pid_of(pid: u32) -> i32 {
    i32::try_from(pid).unwrap_or(i32::MAX)
}

fn lock_live() -> std::sync::MutexGuard<'static, BTreeMap<u64, Registration>> {
    LIVE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether `pid` is this process's own child that it has not reaped (running,
/// stopped or exited): its PID — and so the process group it leads — cannot
/// name another process (`waitid(…, WNOWAIT)` succeeds only for the caller's
/// own child and changes nothing).
fn is_unreaped_child(pid: i32) -> bool {
    let Ok(id) = libc::id_t::try_from(pid) else {
        return false;
    };
    // SAFETY: `siginfo_t` is plain data; `waitid` with `WNOWAIT` changes no
    // state.
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        libc::waitid(
            libc::P_PID,
            id,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        ) == 0
    }
}

/// Signal the process group `root` leads, only while `root` is this
/// process's unreaped child (see [`is_unreaped_child`]).
fn signal_group(root: i32, signal: libc::c_int) {
    if root > 1 && is_unreaped_child(root) {
        // SAFETY: plain syscall on a group whose ID is reserved (above).
        unsafe {
            libc::kill(-root, signal);
        }
    }
}

/// The teardown of one tree. Everything any net reaches is frozen
/// (`SIGSTOP`) before anything is killed: a kill re-parents its victim's
/// children, cutting the parent links the walk follows, and leaves a group
/// without the live leader whose identity makes the group safe to signal.
///
/// 1. Freeze each root's group; prove (by parent links, through
///    [`walk::Guard`]) and stop each running root's descendants, pass after
///    pass until no new one appears; stop every marked process and the groups
///    marked processes lead.
/// 2. Kill the groups marked processes lead and the marked processes, each
///    root's group, and every proven descendant (by identity, so even one
///    whose parent is gone by then).
/// 3. Sweep the marker until nothing carries it.
///
/// Returns the marked processes still running.
fn tear_down(marker: &str, roots: &[(i32, u64)]) -> Vec<MarkedProcess> {
    for &(root, _) in roots {
        signal_group(root, libc::SIGSTOP);
    }
    let mut walker = walk::Walker::with_capacity(1024);
    let mut guards = Vec::new();
    for &(root, start) in roots {
        if start == 0 || walk::read_stat(root).is_none_or(|stat| stat.zombie) {
            continue;
        }
        let Some(mut guard) = walk::Guard::new(root, start) else {
            continue;
        };
        for _ in 0..MAX_WALK_PASSES {
            let known = guard.member_count();
            walker.remember(&mut guard);
            guard.signal_members(libc::SIGSTOP);
            if guard.member_count() == known {
                break;
            }
        }
        guards.push(guard);
    }
    let frozen = freeze(marked_processes(marker));

    kill_frozen(&frozen);
    for &(root, _) in roots {
        signal_group(root, libc::SIGKILL);
    }
    for guard in &mut guards {
        guard.signal_members(libc::SIGKILL);
    }
    sweep(marker)
}

/// Stop each of `marked` that its PID still names (start time), then the
/// process group each of those leads. Returns the ones stopped.
fn freeze(marked: Vec<MarkedProcess>) -> Vec<MarkedProcess> {
    let mut frozen = Vec::with_capacity(marked.len());
    for process in marked {
        if process.is_current() {
            // SAFETY: plain syscall on a process just identified.
            unsafe {
                libc::kill(process.pid, libc::SIGSTOP);
            }
            frozen.push(process);
        }
    }
    for process in &frozen {
        if process.pgid == process.pid && process.is_current() {
            // SAFETY: plain syscall on the group a stopped, identified
            // process leads (a live leader keeps the group's ID reserved).
            unsafe {
                libc::kill(-process.pid, libc::SIGSTOP);
            }
        }
    }
    frozen
}

/// Kill each of `frozen` — the group it leads first, while the leader keeps
/// its ID reserved — once its identity is checked again (it is stopped, so it
/// can no longer exit on its own). A PID that names another process now is
/// resumed instead.
fn kill_frozen(frozen: &[MarkedProcess]) {
    for process in frozen {
        if !process.is_current() {
            // SAFETY: plain syscall.
            unsafe {
                libc::kill(process.pid, libc::SIGCONT);
            }
            continue;
        }
        // SAFETY: plain syscalls on the identified process and the group it
        // leads.
        unsafe {
            if process.pgid == process.pid {
                libc::kill(-process.pid, libc::SIGKILL);
            }
            libc::kill(process.pid, libc::SIGKILL);
        }
    }
}

/// Kill every process carrying `marker` and the process groups they lead,
/// pass after pass (each one [`freeze`] then [`kill_frozen`], so none forks
/// past a pass), until none is left or [`SWEEP_BUDGET`] runs out. Returns
/// the marked processes still running.
fn sweep(marker: &str) -> Vec<MarkedProcess> {
    let deadline = Instant::now() + SWEEP_BUDGET;
    loop {
        let marked = marked_processes(marker);
        if marked.is_empty() || Instant::now() >= deadline {
            return marked;
        }
        kill_frozen(&freeze(marked));
        std::thread::sleep(SWEEP_PAUSE);
    }
}

/// Tear down every live tree, without reaping (the process is about to
/// end).
fn tear_down_every_live_tree() {
    let registrations: Vec<Registration> = lock_live().values().cloned().collect();
    for registration in registrations {
        let survivors = tear_down(&registration.marker, &registration.roots);
        if !survivors.is_empty() {
            report(&format!(
                "{} process(es) carrying {} survived the teardown",
                survivors.len(),
                registration.marker
            ));
        }
    }
}

/// Start (once per process) the thread that tears every live tree down when
/// a termination signal arrives, then takes the signal's default action.
fn tear_down_on_termination_signals() {
    SIGNAL_TEARDOWN.get_or_init(|| {
        let mut signals = match signal_hook::iterator::Signals::new(TERMINATION_SIGNALS) {
            Ok(signals) => signals,
            Err(error) => {
                report(&format!(
                    "termination signals will not tear process trees \
                     down: {error}"
                ));
                return;
            }
        };
        let spawned = std::thread::Builder::new()
            .name("ah-test-process-tree-signals".to_string())
            .spawn(move || {
                if let Some(signal) = signals.forever().next() {
                    tear_down_every_live_tree();
                    let _ = signal_hook::low_level::emulate_default_handler(signal);
                    // Not reached for these signals (their default action
                    // ends the process); exit the way a shell reports it.
                    std::process::exit(128 + signal);
                }
            });
        if let Err(error) = spawned {
            report(&format!(
                "termination signals will not tear process trees down: \
                 {error}"
            ));
        }
    });
}
