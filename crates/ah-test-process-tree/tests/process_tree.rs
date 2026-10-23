// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A `ProcessTree` tears down everything a test started — when it is
//! dropped, when the test panics, and when the test process receives a
//! termination signal — and leaves alone what the test did not start.
//!
//! The process tree is real: its root is this test binary re-run in a
//! fixture role (`process_tree_fixture`), which starts six `sleep`s, each
//! reachable by only some of the teardown's nets — the root's process group,
//! parent links from the root, the marker, and the process groups marked
//! processes lead:
//!
//! | `sleep`                                         | root's group | parent links | marker | marked leader's group |
//! |-------------------------------------------------|--------------|--------------|--------|-----------------------|
//! | in the root's group                             | yes          | yes          | yes    | yes                   |
//! | `setsid`, the root's child                      |              | yes          | yes    | yes                   |
//! | `setsid`, orphaned                              |              |              | yes    |                       |
//! | `setsid`, the root's child, no environment      |              | yes          |        |                       |
//! | in the root's group, orphaned, no environment   | yes          |              |        | yes                   |
//! | in a marked `setsid` leader's group, orphaned, no environment |  |            |        | yes                   |
//!
//! (the unmarked orphans ignore `SIGHUP`, see [`run_group_orphaner`]), so
//! dropping any one net leaves a `sleep` running — except the root's own
//! group: the root carries the marker and leads that group, so the sweep
//! reaches it too (the root's group is what reaches it when a root's
//! environment cannot be read).
//!
//! @tag integration

#![cfg(unix)]

use std::fs::File;
use std::io::Write as _;
use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use ah_proc_contain::walk;
use ah_test_process_tree::{MarkedProcess, ProcessTree, marked_processes};

/// Which fixture role this process plays (unset in a normal run).
const ROLE_ENV: &str = "AH_TEST_PROCESS_TREE_FIXTURE_ROLE";
/// The file a fixture creates once its processes are running.
const READY_ENV: &str = "AH_TEST_PROCESS_TREE_FIXTURE_READY";
/// The root that starts the escaping `sleep`s.
const ROLE_ESCAPING_ROOT: &str = "escaping-root";
/// A child of the escaping root that starts a `sleep` in the root's group
/// without its environment, writes its identity to the ready file, and exits
/// (orphaning it).
const ROLE_GROUP_ORPHANER: &str = "group-orphaner";
/// A process that owns a tree around an escaping root and waits to be
/// signalled.
const ROLE_SIGNALLED_OWNER: &str = "signalled-owner";
/// The fixture's test name, for re-running this binary in a role.
const FIXTURE_TEST: &str = "process_tree_fixture";
/// The processes of an escaping root that carry the marker: the root, the
/// group member, the `setsid` child, the `setsid` orphan and the `setsid`
/// group leader.
const MARKED: usize = 5;

/// Per-test log file, named (with its size) in assertion messages.
struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-test-process-tree-logs");
        std::fs::create_dir_all(&dir).expect("create test log dir");
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0);
        let path = dir.join(format!("{test}-{}-{nanos}.log", std::process::id()));
        let file = File::create(&path).expect("create test log");
        Self { path, file }
    }

    fn line(&mut self, message: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", message.as_ref());
    }

    fn processes(&mut self, title: &str, processes: &[MarkedProcess]) {
        self.line(format!("{title}:"));
        for process in processes {
            self.line(format!("  {process}"));
        }
    }

    /// A file next to the log, for a fixture.
    fn sibling(&self, suffix: &str) -> PathBuf {
        self.path.with_extension(suffix)
    }
}

impl std::fmt::Display for TestLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        write!(f, "log={} ({size} bytes)", self.path.display())
    }
}

/// Poll `condition` until it holds or `timeout` elapses.
fn wait_for(timeout: Duration, mut condition: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if condition() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// This test binary, re-run as the fixture in `role`, writing `ready` once
/// its processes run; its output goes to `<ready>.out`.
fn fixture_command(role: &str, ready: &Path) -> Command {
    let exe = std::env::current_exe().expect("the test binary");
    let mut command = Command::new(exe);
    command
        .args(["--exact", FIXTURE_TEST, "--nocapture"])
        .env(ROLE_ENV, role)
        .env(READY_ENV, ready)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(File::create(ready.with_extension("out")).expect("fixture output"));
    command
}

/// A process without the marker, by identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Unmarked {
    pid: i32,
    start: u64,
}

impl Unmarked {
    fn parse(line: &str) -> Option<Self> {
        let mut words = line.split_whitespace();
        let pid = words.next()?.parse().ok()?;
        let start = words.next()?.parse().ok()?;
        Some(Self { pid, start })
    }

    fn of(pid: u32) -> Self {
        let pid = i32::try_from(pid).expect("a pid");
        let start = walk::start_time(pid).expect("a running process's start time");
        Self { pid, start }
    }

    fn line(self) -> String {
        format!("{} {}\n", self.pid, self.start)
    }

    fn has_exited(self) -> bool {
        walk::read_stat(self.pid).is_none_or(|stat| stat.zombie || stat.start != self.start)
    }
}

/// The escaping root's processes, once they all run.
struct EscapingRoot {
    root: i32,
    /// The root and its three marked `sleep`s.
    marked: Vec<MarkedProcess>,
    /// The three `sleep`s without the environment (no marker).
    unmarked: Vec<Unmarked>,
}

impl EscapingRoot {
    /// Read what the root at `root` started, once its ready file says it
    /// runs.
    fn read(root: i32, marker: &str, ready: &Path, log: &mut TestLog) -> Self {
        let unmarked: Vec<Unmarked> = std::fs::read_to_string(ready)
            .unwrap_or_default()
            .lines()
            .filter_map(Unmarked::parse)
            .collect();
        let mut marked = Vec::new();
        wait_for(Duration::from_secs(10), || {
            marked = marked_processes(marker);
            marked.len() >= MARKED
        });
        log.line(format!("root {root}, marker {marker}"));
        log.processes("marked", &marked);
        log.line(format!("unmarked: {unmarked:?}"));
        let escaping = Self {
            root,
            marked,
            unmarked,
        };
        assert!(
            escaping.marked.len() == MARKED
                && escaping.group_member().is_some()
                && escaping.linked_escapee().is_some()
                && escaping.orphan().is_some()
                && escaping.unmarked.len() == 3
                && escaping.unmarked.iter().all(|process| !process.has_exited()),
            "the root runs a group member, a setsid child, a setsid orphan and a setsid group \
             leader (all marked), and three unmarked sleeps: {log}"
        );
        escaping
    }

    /// The `sleep` in the root's process group.
    fn group_member(&self) -> Option<&MarkedProcess> {
        self.marked
            .iter()
            .find(|process| process.pid != self.root && process.pgid == self.root)
    }

    /// The `sleep` that left the group (and session) but is still the root's
    /// child.
    fn linked_escapee(&self) -> Option<&MarkedProcess> {
        self.marked
            .iter()
            .find(|process| process.ppid == self.root && process.pgid != self.root)
    }

    /// The `sleep` outside the group whose parent is no process of the tree:
    /// no process group and no parent link leads to it.
    fn orphan(&self) -> Option<&MarkedProcess> {
        self.marked.iter().find(|process| {
            process.pid != self.root
                && process.pgid != self.root
                && !self.marked.iter().any(|parent| parent.pid == process.ppid)
        })
    }

    /// Assert that none of these processes runs any more, and nothing
    /// carries `marker`.
    fn assert_torn_down(&self, marker: &str, log: &mut TestLog) {
        let mut left = Vec::new();
        let gone = wait_for(Duration::from_secs(5), || {
            left = marked_processes(marker);
            left.is_empty()
                && self.marked.iter().all(MarkedProcess::has_exited)
                && self.unmarked.iter().all(|process| process.has_exited())
        });
        log.processes("left", &left);
        let running: Vec<String> = self
            .marked
            .iter()
            .filter(|process| !process.has_exited())
            .map(ToString::to_string)
            .chain(
                self.unmarked
                    .iter()
                    .filter(|process| !process.has_exited())
                    .map(|process| format!("unmarked {process:?}")),
            )
            .collect();
        assert!(
            gone,
            "nothing the test started is running: marked {left:?}, still running {running:?}: \
             {log}"
        );
    }
}

/// Spawn the escaping root as a root of `tree` and wait until its processes
/// run.
fn start_escaping_root(tree: &mut ProcessTree, log: &mut TestLog) -> EscapingRoot {
    let ready = log.sibling("root.ready");
    let marker = tree.marker().to_owned();
    let root = tree
        .spawn(&mut fixture_command(ROLE_ESCAPING_ROOT, &ready))
        .expect("spawn the escaping root");
    let root_pid = i32::try_from(root.id()).expect("a pid");
    let started = wait_for(Duration::from_secs(30), || {
        ready.exists() || matches!(root.try_wait(), Ok(Some(_)))
    });
    assert!(
        started && ready.exists(),
        "the escaping root started its processes (output {}): {log}",
        ready.with_extension("out").display()
    );
    EscapingRoot::read(root_pid, &marker, &ready, log)
}

/// A process this test started without a tree, killed when dropped.
struct Bystander(Child);

impl Drop for Bystander {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Tearing a tree down kills the root, the member of its process group, the
/// child that left the group with `setsid`, the orphan in a session of its
/// own that only the marker leads to, and the two `sleep`s without the
/// marker that only the group or only the parent links lead to — and spares
/// a process the test started outside the tree.
#[test]
fn test_teardown_kills_the_group_the_tree_below_and_escaped_orphans() {
    let mut log = TestLog::new("teardown_kills_everything");
    let mut bystander = Bystander(
        Command::new("sleep")
            .arg("600")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn the bystander"),
    );
    let mut tree = ProcessTree::new("teardown_kills_everything");
    let marker = tree.marker().to_owned();
    let escaping = start_escaping_root(&mut tree, &mut log);

    let survivors = tree.teardown();
    log.processes("survivors", &survivors);
    assert!(
        survivors.is_empty(),
        "the teardown reports no survivor: {log}"
    );
    escaping.assert_torn_down(&marker, &mut log);
    assert!(
        matches!(bystander.0.try_wait(), Ok(None)),
        "a process the test started outside the tree is left running: {log}"
    );
}

/// A test that panics mid-flight — its processes running — tears its tree
/// down as it unwinds.
#[test]
fn test_a_panicking_test_tears_its_tree_down() {
    let mut log = TestLog::new("panicking_test");
    let mut started: Option<(String, EscapingRoot)> = None;
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut tree = ProcessTree::new("panicking_test");
        let escaping = start_escaping_root(&mut tree, &mut log);
        started = Some((tree.marker().to_owned(), escaping));
        panic!("a deliberate failure, with the tree's processes running");
    }));
    assert!(outcome.is_err(), "the test body panicked: {log}");
    let Some((marker, escaping)) = started else {
        panic!("the tree's processes were started before the panic: {log}");
    };
    escaping.assert_torn_down(&marker, &mut log);
}

/// A process this test started outside every tree, in a process group of its
/// own, killed with that group when dropped (a shell bystander's `sleep`
/// included).
struct GroupBystander {
    what: &'static str,
    child: Child,
}

impl GroupBystander {
    fn spawn(what: &'static str, command: &mut Command) -> Self {
        let child = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .expect("spawn a bystander");
        Self { what, child }
    }

    fn pid(&self) -> i32 {
        i32::try_from(self.child.id()).expect("a pid")
    }

    /// Whether it still runs: neither exited nor stopped.
    fn is_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None)) && !is_stopped_child(self.pid())
    }
}

impl Drop for GroupBystander {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            // SAFETY: plain syscall on the group this test's own child leads;
            // it is not reaped yet, so the group's ID cannot name another.
            unsafe {
                libc::kill(-self.pid(), libc::SIGKILL);
            }
        }
        let _ = self.child.wait();
    }
}

/// Whether `pid`, a child of this process that has not been reaped, is
/// stopped (`waitpid(WUNTRACED)` reports a stopped child).
fn is_stopped_child(pid: i32) -> bool {
    let mut status = 0;
    // SAFETY: plain syscall on this process's own child; `WNOHANG` never
    // blocks.
    let reported = unsafe { libc::waitpid(pid, &mut status, libc::WUNTRACED | libc::WNOHANG) };
    reported == pid && libc::WIFSTOPPED(status)
}

/// A teardown signals only what carries its tree's marker *exactly*: a
/// process whose environment or arguments merely resemble the marker — a
/// variable whose name extends it or falls one character short of it, a
/// value holding `<marker>=`, the marker as an argument — and the processes
/// of another live tree of the same test name (whose marker differs only in
/// its sequence number and time) are neither killed nor stopped.
#[test]
fn test_teardown_spares_lookalike_markers_and_other_trees() {
    let mut log = TestLog::new("lookalike_markers");
    let mut tree = ProcessTree::new("lookalike_markers");
    let mut other = ProcessTree::new("lookalike_markers");
    let marker = tree.marker().to_owned();
    log.line(format!("marker {marker}, other tree's {}", other.marker()));
    let shorter = marker.get(..marker.len() - 1).expect("a marker").to_owned();
    let sleep = sleep_program().to_string_lossy().into_owned();
    let mut bystanders = vec![
        GroupBystander::spawn(
            "a variable named the marker and a digit",
            sleep_command().env(format!("{marker}0"), "1"),
        ),
        GroupBystander::spawn(
            "a variable named the marker and a suffix",
            sleep_command().env(format!("{marker}_1"), "1"),
        ),
        GroupBystander::spawn(
            "a variable named the marker but its last character",
            sleep_command().env(&shorter, "1"),
        ),
        GroupBystander::spawn(
            "a value holding `<marker>=`",
            sleep_command().env("AH_TEST_LOOKALIKE", format!("{marker}=1")),
        ),
        GroupBystander::spawn(
            "the marker as an argument",
            Command::new("/bin/sh").args(["-c", &format!("'{sleep}' 600; :"), &marker]),
        ),
    ];
    let member = Unmarked::of(tree.spawn(&mut sleep_command()).expect("spawn the member").id());
    let other_member = Unmarked::of(
        other.spawn(&mut sleep_command()).expect("spawn the other tree's member").id(),
    );

    let mut marked = Vec::new();
    let found = wait_for(Duration::from_secs(5), || {
        marked = marked_processes(&marker);
        !marked.is_empty()
    });
    log.processes("marked", &marked);
    assert!(
        found && marked.iter().map(|process| process.pid).eq([member.pid]),
        "only the tree's own process carries its marker: {log}"
    );

    let survivors = tree.teardown();
    log.processes("survivors", &survivors);
    assert!(
        survivors.is_empty() && wait_for(Duration::from_secs(5), || member.has_exited()),
        "the tree's own process is torn down: {log}"
    );
    for bystander in &mut bystanders {
        let running = bystander.is_running();
        log.line(format!(
            "bystander {} (pid {}): running {running}",
            bystander.what,
            bystander.pid()
        ));
        assert!(
            running,
            "a bystander with {} is neither killed nor stopped: {log}",
            bystander.what
        );
    }
    assert!(
        !other_member.has_exited() && !is_stopped_child(other_member.pid),
        "the other tree's process is neither killed nor stopped: {log}"
    );
}

/// A termination signal to a test process — what cargo-nextest sends a test
/// that overruns its timeout — tears down every live tree in it before the
/// signal's default action ends it. Trees nest: the processes of the inner
/// tree carry the outer tree's marker too.
#[test]
fn test_a_termination_signal_tears_every_live_tree_down() {
    let mut log = TestLog::new("termination_signal");
    let mut outer = ProcessTree::new("termination_signal");
    let outer_marker = outer.marker().to_owned();
    let ready = log.sibling("owner.ready");
    let owner = outer
        .spawn(&mut fixture_command(ROLE_SIGNALLED_OWNER, &ready))
        .expect("spawn the signalled owner");
    let owner_pid = i32::try_from(owner.id()).expect("a pid");
    let started = wait_for(Duration::from_secs(60), || {
        ready.exists() || matches!(owner.try_wait(), Ok(Some(_)))
    });
    let inner = std::fs::read_to_string(&ready).unwrap_or_default();
    assert!(
        started && !inner.is_empty(),
        "the owner started its tree (output {}): {log}",
        ready.with_extension("out").display()
    );
    let root = marked_processes(&inner)
        .into_iter()
        .find(|process| process.ppid == owner_pid)
        .map(|process| process.pid)
        .unwrap_or_default();
    let escaping = EscapingRoot::read(root, &inner, &owner_root_ready(&ready), &mut log);
    let outer_pids: Vec<i32> =
        marked_processes(&outer_marker).iter().map(|process| process.pid).collect();
    assert!(
        escaping.marked.iter().all(|process| outer_pids.contains(&process.pid)),
        "the inner tree's processes carry the outer tree's marker too: {log}"
    );

    // SAFETY: plain syscall on this test's own unreaped child.
    unsafe {
        libc::kill(owner_pid, libc::SIGTERM);
    }
    let mut status = None;
    wait_for(Duration::from_secs(30), || {
        status = owner.try_wait().ok().flatten();
        status.is_some()
    });
    log.line(format!("owner {owner_pid} exit: {status:?}"));
    assert_eq!(
        status.and_then(|status| status.signal()),
        Some(libc::SIGTERM),
        "the owner ended by the signal's default action: {log}"
    );
    escaping.assert_torn_down(&inner, &mut log);
}

/// The `sleep` on `PATH` (the fixture clears some `sleep`s' environment, so
/// the lookup cannot be left to them).
fn sleep_program() -> PathBuf {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .map(|dir| dir.join("sleep"))
        .find(|candidate| candidate.is_file())
        .expect("sleep on PATH")
}

/// `sleep 600`, its standard streams on `/dev/null`.
fn sleep_command() -> Command {
    let mut command = Command::new(sleep_program());
    command
        .arg("600")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

/// Make the child start a session (and group) of its own before it runs.
fn start_a_session(command: &mut Command) -> &mut Command {
    // SAFETY: `setsid` is async-signal-safe, the only call between `fork`
    // and `exec`.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        })
    }
}

/// The escaping root (see the module docs), then it waits to be torn down.
/// Its ready file lists the unmarked `sleep`s.
///
/// `clippy::zombie_processes` is allowed deliberately: the root never reaps
/// its `sleep`s — it is torn down while they run, which is the point.
#[allow(clippy::zombie_processes)]
fn run_escaping_root(ready: &Path) -> ! {
    let _member = sleep_command().spawn().expect("spawn the group member");
    let _linked = start_a_session(&mut sleep_command()).spawn().expect("spawn the setsid child");
    // In a session of its own, orphaned: the forked child starts the session,
    // forks the process that runs `sleep`, and exits.
    let mut orphan = sleep_command();
    // SAFETY: `setsid`, `fork` and `_exit` are async-signal-safe; the new
    // child returns to `exec`, and the intermediate process exits without
    // running anything else.
    unsafe {
        orphan.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            match libc::fork() {
                -1 => Err(std::io::Error::last_os_error()),
                0 => Ok(()),
                _ => libc::_exit(0),
            }
        });
    }
    let _ = orphan.spawn().expect("spawn the orphan").wait();
    let unmarked_linked = start_a_session(sleep_command().env_clear())
        .spawn()
        .expect("spawn the unmarked setsid child");
    // A marked group leader in a session of its own, with an unmarked orphan
    // (ignoring `SIGHUP`, see `run_group_orphaner`) in its group: the shell
    // starts the orphan from a subshell that exits, then becomes `sleep`.
    let leader_orphan_pid = ready.with_extension("leader.pid");
    let sleep = sleep_program().to_string_lossy().into_owned();
    let _leader = start_a_session(Command::new("/bin/sh").args([
        "-c",
        "(trap '' HUP; /usr/bin/env -i \"$0\" 600 & echo $! > \"$1\"); exec \"$0\" 600",
        &sleep,
        &leader_orphan_pid.to_string_lossy(),
    ]))
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .spawn()
    .expect("spawn the setsid group leader");
    let mut leader_orphan = String::new();
    assert!(
        wait_for(Duration::from_secs(10), || {
            leader_orphan = std::fs::read_to_string(&leader_orphan_pid).unwrap_or_default();
            leader_orphan.ends_with('\n')
        }),
        "the group leader started its orphan"
    );
    let leader_orphan: u32 = leader_orphan.trim().parse().expect("the orphan's pid");
    let orphaner_ready = ready.with_extension("orphaner.ready");
    let orphaner = fixture_command(ROLE_GROUP_ORPHANER, &orphaner_ready)
        .spawn()
        .expect("spawn the group orphaner")
        .wait();
    assert!(
        orphaner.is_ok_and(|status| status.success()),
        "the group orphaner ran"
    );
    let unmarked_orphan =
        std::fs::read_to_string(&orphaner_ready).expect("the group orphaner's ready file");
    std::fs::write(
        ready,
        format!(
            "{}{unmarked_orphan}{}",
            Unmarked::of(unmarked_linked.id()).line(),
            Unmarked::of(leader_orphan).line()
        ),
    )
    .expect("write the ready file");
    park()
}

/// A `sleep` in this process's group (the root's) without the environment;
/// its identity goes to the ready file, and this process exits, orphaning it
/// (hence `clippy::zombie_processes`: it is deliberately never reaped).
///
/// It ignores `SIGHUP`, as `nohup`-started daemons do: a stopped member of a
/// process group that becomes orphaned is sent `SIGHUP` and `SIGCONT`
/// (POSIX `_exit`, "orphaned process group"), so without it the group's
/// freeze alone would end it once the root dies, and the group kill would go
/// untested.
#[allow(clippy::zombie_processes)]
fn run_group_orphaner(ready: &Path) -> ! {
    let mut command = sleep_command();
    command.env_clear();
    // SAFETY: `signal` is async-signal-safe, the only call between `fork`
    // and `exec`; an ignored disposition survives `exec`.
    unsafe {
        command.pre_exec(|| {
            libc::signal(libc::SIGHUP, libc::SIG_IGN);
            Ok(())
        });
    }
    let orphan = command.spawn().expect("spawn the unmarked group orphan");
    std::fs::write(ready, Unmarked::of(orphan.id()).line()).expect("write the ready file");
    std::process::exit(0)
}

/// Where the signalled owner's escaping root writes its ready file.
fn owner_root_ready(owner_ready: &Path) -> PathBuf {
    owner_ready.with_extension("root.ready")
}

/// The signalled owner: a tree around an escaping root, then it waits for
/// the signal.
fn run_signalled_owner(ready: &Path) -> ! {
    let mut tree = ProcessTree::new("signalled_owner");
    let root_ready = owner_root_ready(ready);
    tree.spawn(&mut fixture_command(ROLE_ESCAPING_ROOT, &root_ready))
        .expect("spawn the escaping root");
    assert!(
        wait_for(Duration::from_secs(30), || root_ready.exists()),
        "the escaping root started"
    );
    assert!(
        wait_for(Duration::from_secs(10), || tree.marked().len() >= MARKED),
        "the escaping root's processes run"
    );
    std::fs::write(ready, tree.marker()).expect("write the ready file");
    park()
}

fn park() -> ! {
    loop {
        std::thread::sleep(Duration::from_secs(30));
    }
}

/// Fixture entry point: a no-op in a normal run.
#[test]
fn process_tree_fixture() {
    let Some(role) = std::env::var_os(ROLE_ENV) else {
        return;
    };
    let ready = PathBuf::from(std::env::var_os(READY_ENV).expect("the fixture's ready file"));
    match role.to_str() {
        Some(ROLE_ESCAPING_ROOT) => run_escaping_root(&ready),
        Some(ROLE_GROUP_ORPHANER) => run_group_orphaner(&ready),
        Some(ROLE_SIGNALLED_OWNER) => run_signalled_owner(&ready),
        other => panic!("unknown fixture role {other:?}"),
    }
}
