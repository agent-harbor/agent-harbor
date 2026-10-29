// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A harness that dies mid-case must not leave its sandbox running.
//!
//! Layer 7 reaps a case's tree while the harness runs. When the harness
//! process is `SIGKILL`ed (nextest's timeout, a killed run) no code of it
//! runs, and its case cgroup is not killed until a later establishment in the
//! same cgroup sweeps it, which may never happen. What has to hold then is
//! the kernel's chain of parent-death signals: the harness's own
//! `PR_SET_PDEATHSIG` kills `sbx-helper`, and the helper's
//! launcher lifecycle (`sandbox_core::Sandbox::with_launcher_lifecycle`) kills
//! the setup helper (`agent-harbor-sandbox-setup`) and the PID-namespace init
//! behind it. Before the helper asked for that lifecycle, the chain ended at
//! `sbx-helper`: the setup helper was reparented to init and its workload
//! spun a core for hours, keeping its mount namespace (and the ZFS branch
//! snapshot clones it held) alive. See
//! issues/2026-10-24-leaked-safety-harness-sandboxes-spin-for-hours-and-pin-zfs-branch-snapshots.org.
//!
//! The test runs the harness in a child process (this binary, running the
//! ignored [`child_runs_a_case_until_it_is_killed`]), kills that child with
//! `SIGKILL` once its case's sandbox is running, and requires every
//! descendant to be gone within [`SURVIVOR_BOUND`].

#![cfg(target_os = "linux")]

mod support;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::time::{Duration, Instant};

use ah_proc_contain::linux::process_tree::{Descendant, ProcessTree};
use ah_proc_contain::retirement::Subreaper;
use ah_safety_harness::SafetyHarness;
use support::{Scratch, host_config_all_layers};

/// The child test's name, as libtest's `--exact` filter takes it.
const CHILD_TEST: &str = "child_runs_a_case_until_it_is_killed";

/// Set for the child only: the directory it reports into and keeps all of
/// its own directories under. Its absence makes the child test a no-op, so a
/// run with `--run-ignored all` passes it trivially.
const CHILD_DIR_ENV: &str = "AH_SAFETY_HARNESS_DEATH_CHILD_DIR";

/// The workload. It writes a file once the sandbox is running, then blocks
/// reading its standard input, which is a pipe whose only writer is the
/// PARENT test. So killing the harness (the child test) does not end it,
/// which is what makes this a test of the sandbox's death chain rather than
/// of the fixture; and if that chain is broken, the parent's cleanup closing
/// the pipe still ends it, so the test cannot leak a workload.
const WORKLOAD: &str = "printf ran > out; read _ # ah-safety-harness-death";

/// How long the descendants get to die once the harness is killed. The
/// chain is three parent-death signals, each delivered when the previous
/// process exits; seconds are two orders of magnitude more than it needs.
const SURVIVOR_BOUND: Duration = Duration::from_secs(10);

/// How long the child gets to establish and start its case.
const READY_BOUND: Duration = Duration::from_secs(60);

/// `SIGKILL` the harness while its case's sandbox is running, and require
/// that no descendant of the sandbox outlives it.
///
/// This process is made a child subreaper for the test, so the processes the
/// dead harness orphans are reparented here rather than to init. That changes
/// nothing about the parent-death signals under test (they fire on the death
/// of the parent, whoever adopts the orphan), and it lets the test see every
/// survivor as its own descendant, and kill and reap it in the failure path.
///
/// Mutation-proven: with `.with_launcher_lifecycle()` removed from
/// `crates/sbx-helper/src/main.rs`, this test fails, reporting
/// `agent-harbor-sandbox-setup` and the workload shell as survivors.
#[test]
fn a_harness_killed_mid_case_leaves_no_sandbox_running() {
    run_harness_and_end_it(HarnessEnd::Killed);
}

/// A harness test that **fails** mid-case (panics, so its destructors run)
/// must not leave its sandbox running either. The workload's standard input
/// is held by this parent, so only the harness's own teardown can end it.
#[test]
fn a_harness_that_fails_mid_case_leaves_no_sandbox_running() {
    run_harness_and_end_it(HarnessEnd::Panics);
}

/// A harness test that **crashes** mid-case (`abort()`: no destructor, no
/// handler — a self-inflicted `SIGKILL`) must not either: the parent-death
/// chain ends the sandbox.
#[test]
fn a_harness_that_crashes_mid_case_leaves_no_sandbox_running() {
    run_harness_and_end_it(HarnessEnd::Aborts);
}

/// How the child harness ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HarnessEnd {
    /// This test `SIGKILL`s it.
    Killed,
    /// It panics on its own once its case is running.
    Panics,
    /// It aborts on its own once its case is running.
    Aborts,
}

/// Set for the child only: how it ends (`panic`, `abort`; empty: wait to be
/// killed).
const CHILD_END_ENV: &str = "AH_SAFETY_HARNESS_DEATH_CHILD_END";

fn run_harness_and_end_it(end: HarnessEnd) {
    let scratch = Scratch::new("sl7-death-");
    let subreaper = Subreaper::acquire().expect("become a child subreaper");
    let mut cleanup = Cleanup {
        child: None,
        workload_input: None,
        cgroup_tag: None,
        _subreaper: subreaper,
    };
    assert!(
        ProcessTree::of_this_process().living_descendants().is_empty(),
        "this test process already has descendants, so its survivor check would not be its own"
    );

    let child = Command::new(std::env::current_exe().expect("this test binary"))
        .args([CHILD_TEST, "--exact", "--include-ignored", "--nocapture"])
        .env(CHILD_DIR_ENV, &scratch.path)
        .env(
            CHILD_END_ENV,
            match end {
                HarnessEnd::Killed => "",
                HarnessEnd::Panics => "panic",
                HarnessEnd::Aborts => "abort",
            },
        )
        // The workload's standard input; see `WORKLOAD`.
        .stdin(Stdio::piped())
        .stdout(std::fs::File::create(scratch.path.join("child.out")).expect("child.out"))
        .stderr(std::fs::File::create(scratch.path.join("child.err")).expect("child.err"))
        .spawn()
        .expect("spawn the child harness");
    let child_pid = child.id();
    cleanup.cgroup_tag = Some(format!("-{child_pid}-"));
    let child = cleanup.child.insert(child);
    // Held apart from the child: `Child::wait` closes the child's stdin
    // before it waits, and that would end the workload by itself and hide a
    // survivor from this test.
    cleanup.workload_input = child.stdin.take();

    let ready = scratch.path.join("ready");
    let deadline = Instant::now() + READY_BOUND;
    while !ready.exists() {
        if let Some(status) = child.try_wait().expect("poll the child harness") {
            panic!(
                "the child harness exited ({status}) before its case was running:\n{}",
                child_output(&scratch.path)
            );
        }
        assert!(
            Instant::now() < deadline,
            "the child harness did not start its case within {READY_BOUND:?}:\n{}",
            child_output(&scratch.path)
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    // The sandbox, as it runs: everything below the harness.
    let sandbox: Vec<Descendant> = ProcessTree::of_this_process()
        .living_descendants()
        .into_iter()
        .filter(|d| d.pid() != child_pid)
        .collect();
    let described = describe(&sandbox);
    assert!(
        described.contains("agent-harbor-sandbox-setup") && described.contains(WORKLOAD),
        "the case's sandbox is not running as expected (want the setup helper and the \
         workload): {described}"
    );

    if end != HarnessEnd::Killed {
        std::fs::write(scratch.path.join("go"), b"").expect("tell the child to end");
    }
    if end == HarnessEnd::Killed {
        // The harness dies without running any code of its own.
        child.kill().expect("SIGKILL the child harness");
        child.wait().expect("collect the child harness");
    } else {
        // It ends itself; the case's sandbox may not outlive it.
        let deadline = Instant::now() + READY_BOUND;
        let status = loop {
            if let Some(status) = child.try_wait().expect("poll the child harness") {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "the child harness did not end by itself ({end:?})"
            );
            std::thread::sleep(Duration::from_millis(50));
        };
        assert!(
            !status.success(),
            "the child harness was meant to fail ({end:?}): {status}"
        );
    }

    let deadline = Instant::now() + SURVIVOR_BOUND;
    let survivors = loop {
        reap_adopted_zombies();
        let survivors = ProcessTree::of_this_process().living_descendants();
        if survivors.is_empty() || Instant::now() >= deadline {
            break survivors;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(
        survivors.is_empty(),
        "{} process(es) of the dead harness's sandbox survived it by {SURVIVOR_BOUND:?}: {}\n\
         (the sandbox before the kill: {described})",
        survivors.len(),
        describe(&survivors)
    );
}

/// The harness the parent kills. Ignored, because it only means something as
/// that parent's child, and a no-op without [`CHILD_DIR_ENV`].
#[test]
#[ignore = "the child process of the a_harness_*_mid_case_leaves_no_sandbox_running tests"]
fn child_runs_a_case_until_it_is_killed() {
    let Some(dir) = std::env::var_os(CHILD_DIR_ENV).map(PathBuf::from) else {
        return;
    };
    // Everything this harness creates lives under the parent's scratch
    // directory, its harness root and home probe included: it is killed
    // without running a destructor, and the parent's scratch removes them. The
    // harness root goes directly in it, because the veto socket's path
    // under the root has to fit a Unix socket address.
    let own = ah_safety_harness::fixtures::Scratch::new_in(&dir, "c-");
    let home = dir.join("home");
    std::fs::create_dir(&home).expect("a private home directory");
    let mut config = host_config_all_layers(&own.path);
    config.base_dir = dir.clone();
    config.host_home = Some(home);
    let harness = SafetyHarness::establish(config).unwrap_or_else(|e| panic!("{e}"));

    // Far longer than the parent waits, so it is the kill that ends the
    // case, never its wall clock.
    let case = harness
        .open_case_with_limit("killed", Duration::from_secs(120))
        .expect("open a case");
    let mut command = harness.command("/bin/sh").args(["-c", WORKLOAD]).build().expect("build");
    command.stdin(Stdio::inherit()).stdout(Stdio::null()).stderr(Stdio::null());
    let mut workload = command.spawn().expect("spawn the case's workload");
    case.adopt(workload.id()).expect("adopt the workload");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !harness.workspace().join("out").exists() {
        assert!(
            Instant::now() < deadline,
            "the sandboxed workload never ran"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let mut ready = std::fs::File::create(dir.join("ready")).expect("ready");
    writeln!(ready, "{}", workload.id()).expect("write ready");
    drop(ready);

    let end = std::env::var(CHILD_END_ENV).unwrap_or_default();
    if !end.is_empty() {
        // Let the parent look at the running sandbox first.
        let deadline = Instant::now() + Duration::from_secs(30);
        while !dir.join("go").exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    match end.as_str() {
        // A failing test: the case and the harness are dropped as it unwinds.
        "panic" => panic!("the child harness fails mid-case, as asked"),
        // A crash: nothing of this process runs any more.
        "abort" => std::process::abort(),
        _ => {}
    }

    // Wait to be killed. Bounded, so a parent that never kills does not
    // leave this running; the case then reaps its tree on drop.
    std::thread::sleep(Duration::from_secs(90));
    let report = case.finish();
    let _ = workload.wait();
    panic!("the parent never killed this harness: {report:?}");
}

/// The failure path's cleanup: whatever the assertions found, nothing this
/// test started may outlive it.
struct Cleanup {
    child: Option<Child>,
    /// The writing end of the workload's standard input.
    workload_input: Option<ChildStdin>,
    /// `-<child pid>-`, which names the dead child's case cgroups.
    cgroup_tag: Option<String>,
    _subreaper: Subreaper,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
        // Closes the workload's standard input, which ends it even if
        // nothing below could kill it.
        drop(self.workload_input.take());
        let deadline = Instant::now() + SURVIVOR_BOUND;
        loop {
            reap_adopted_zombies();
            let alive = ProcessTree::of_this_process().living_descendants();
            if alive.is_empty() || Instant::now() >= deadline {
                break;
            }
            for descendant in &alive {
                // SAFETY: `kill` on a pid listed as this process's
                // descendant a moment ago. A direct child (every orphan is
                // one, this process being their subreaper) keeps its pid
                // until this process reaps it.
                unsafe { libc::kill(descendant.pid() as libc::pid_t, libc::SIGKILL) };
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if let Some(tag) = &self.cgroup_tag {
            remove_dead_case_cgroups(tag);
        }
    }
}

/// Reap every exited child this subreaper adopted.
fn reap_adopted_zombies() {
    loop {
        // SAFETY: plain non-blocking `waitpid` on this process's children.
        let pid = unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) };
        if pid <= 0 {
            break;
        }
    }
}

/// Remove the case cgroups the killed child left (named
/// `<case>-<child pid>-<nonce>` under this process's own cgroup), killing
/// anything still in one first. A no-op on the subreaper tier, which has no
/// cgroup.
fn remove_dead_case_cgroups(tag: &str) {
    let Ok(body) = std::fs::read_to_string("/proc/self/cgroup") else {
        return;
    };
    let Some(own) = body.lines().find_map(|line| line.strip_prefix("0::")) else {
        return;
    };
    let base = Path::new("/sys/fs/cgroup")
        .join(own.trim().trim_start_matches('/'))
        .join("ah-safety-cases");
    let Ok(entries) = std::fs::read_dir(&base) else {
        return;
    };
    for entry in entries.flatten() {
        if !entry.file_name().to_string_lossy().contains(tag) {
            continue;
        }
        let path = entry.path();
        let _ = std::fs::write(path.join("cgroup.kill"), "1");
        let deadline = Instant::now() + SURVIVOR_BOUND;
        while std::fs::remove_dir(&path).is_err() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// Each process as `pid (ppid): command line`.
fn describe(processes: &[Descendant]) -> String {
    let lines: Vec<String> = processes
        .iter()
        .map(|d| {
            let cmdline = std::fs::read(format!("/proc/{}/cmdline", d.pid()))
                .map(|raw| {
                    let full = String::from_utf8_lossy(&raw).replace('\0', " ");
                    // The helper's argv is a page of bind mounts; its tail
                    // (the workload) is what identifies it.
                    let chars: Vec<char> = full.trim().chars().collect();
                    let tail = chars.len().saturating_sub(120);
                    let prefix = if tail > 0 { "..." } else { "" };
                    format!("{prefix}{}", chars[tail..].iter().collect::<String>())
                })
                .unwrap_or_else(|_| "<gone>".to_string());
            format!("{} ({}): {cmdline}", d.pid(), d.parent())
        })
        .collect();
    format!("[{}]", lines.join("; "))
}

fn child_output(dir: &Path) -> String {
    let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap_or_default();
    format!(
        "--- stdout ---\n{}\n--- stderr ---\n{}",
        read("child.out"),
        read("child.err")
    )
}
