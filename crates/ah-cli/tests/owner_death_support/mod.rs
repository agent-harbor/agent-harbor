// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared by the owner-death tests (`sandbox_owner_death_linux`,
//! `agent_start_owner_death_linux`): a per-test scratch tree and log, this
//! test process as a child subreaper (so everything a run started stays its
//! descendant after the `ah` it killed is gone), and the check that no
//! process of a run survives. Only this test's own descendants are ever
//! signalled, in the failure path, to clean up.

#![allow(dead_code)] // Each test binary uses a different subset.

use std::collections::{HashMap, HashSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::time::{Duration, Instant};

pub const AH: &str = env!("CARGO_BIN_EXE_ah");

/// How long the workload may take to start (a cold sandbox launch).
pub const START_BOUND: Duration = Duration::from_secs(90);
/// How long the whole tree may take to disappear after the owner ends.
pub const GONE_BOUND: Duration = Duration::from_secs(15);

pub struct Harness {
    pub scratch: tempfile::TempDir,
    pub log_path: PathBuf,
    pub log: std::fs::File,
}

impl Harness {
    pub fn new(test: &str) -> Self {
        // SAFETY: plain prctl on this test's own process (nextest runs each
        // test in a process of its own).
        let rc = unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) };
        assert_eq!(rc, 0, "PR_SET_CHILD_SUBREAPER failed");
        let scratch = tempfile::Builder::new()
            .prefix("ah-owner-death-")
            .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
            .expect("scratch dir");
        for dir in ["home/.cache", "ws"] {
            std::fs::create_dir_all(scratch.path().join(dir)).expect("scratch subdir");
        }
        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/sandbox_owner_death_linux");
        std::fs::create_dir_all(&log_dir).expect("log dir");
        let log_path = log_dir.join(format!("{test}-{}.log", std::process::id()));
        let log = std::fs::File::create(&log_path).expect("log file");
        Self {
            scratch,
            log_path,
            log,
        }
    }

    pub fn ws(&self) -> PathBuf {
        self.scratch.path().join("ws")
    }

    pub fn note(&mut self, msg: impl AsRef<str>) {
        let _ = writeln!(self.log, "{}", msg.as_ref());
    }

    pub fn fail(&mut self, msg: impl AsRef<str>) -> ! {
        self.note(format!("FAILED: {}", msg.as_ref()));
        let size = std::fs::metadata(&self.log_path).map(|m| m.len()).unwrap_or(0);
        panic!(
            "{}\nfull log: {} ({size} bytes)",
            msg.as_ref(),
            self.log_path.display()
        );
    }
}

impl Harness {
    pub fn await_markers(&mut self, child: &mut Child, markers: &[&str]) {
        let deadline = Instant::now() + START_BOUND;
        loop {
            if markers.iter().all(|marker| self.ws().join(marker).exists()) {
                return;
            }
            if let Ok(Some(status)) = child.try_wait() {
                self.fail(format!(
                    "the launch ended ({status}) before its workload started"
                ));
            }
            if Instant::now() >= deadline {
                self.fail(format!(
                    "the workload did not create {markers:?} within {START_BOUND:?}"
                ));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// `(ppid, start, zombie)` of a process, from `/proc/<pid>/stat`.
pub fn stat(pid: i32) -> Option<(i32, u64, bool)> {
    let raw = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest: Vec<&str> = raw.get(raw.rfind(')')? + 1..)?.split_whitespace().collect();
    Some((
        rest.get(1)?.parse().ok()?,
        rest.get(19)?.parse().ok()?,
        rest.first() == Some(&"Z"),
    ))
}

pub fn cmdline(pid: i32) -> String {
    std::fs::read(format!("/proc/{pid}/cmdline"))
        .map(|raw| String::from_utf8_lossy(&raw).replace('\0', " ").trim().to_string())
        .unwrap_or_default()
}

/// Every live descendant of this process: `(pid, start time)`.
pub fn descendants() -> HashSet<(i32, u64)> {
    let me = std::process::id() as i32;
    let mut children: HashMap<i32, Vec<(i32, u64)>> = HashMap::new();
    for entry in std::fs::read_dir("/proc").expect("/proc").flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|name| name.parse::<i32>().ok()) else {
            continue;
        };
        if let Some((ppid, start, zombie)) = stat(pid) {
            if !zombie {
                children.entry(ppid).or_default().push((pid, start));
            }
        }
    }
    let mut found = HashSet::new();
    let mut stack = vec![me];
    while let Some(parent) = stack.pop() {
        for &(pid, start) in children.get(&parent).map(Vec::as_slice).unwrap_or_default() {
            if found.insert((pid, start)) {
                stack.push(pid);
            }
        }
    }
    found
}

pub fn reap_zombies() {
    // SAFETY: reaps this subreaper's exited children only.
    while unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) } > 0 {}
}

pub fn still_alive(processes: &HashSet<(i32, u64)>) -> Vec<(i32, u64)> {
    processes
        .iter()
        .copied()
        .filter(|(pid, start)| stat(*pid).is_some_and(|(_, now, zombie)| now == *start && !zombie))
        .collect()
}

/// Require every process in `tree` — and every descendant of this test — to
/// be gone within [`GONE_BOUND`]. On failure, kill and describe the survivors
/// (all of them this test's own descendants).
pub fn require_tree_gone(h: &mut Harness, tree: &HashSet<(i32, u64)>, what: &str) {
    let deadline = Instant::now() + GONE_BOUND;
    loop {
        reap_zombies();
        let mut survivors: HashSet<(i32, u64)> = still_alive(tree).into_iter().collect();
        survivors.extend(descendants());
        if survivors.is_empty() {
            h.note(format!("{what}: no process survived"));
            return;
        }
        if Instant::now() >= deadline {
            let described: Vec<String> =
                survivors.iter().map(|(pid, _)| format!("{pid}: {}", cmdline(*pid))).collect();
            for (pid, _) in &survivors {
                // SAFETY: a descendant of this test (or a member of the tree
                // it recorded), verified by start time just above.
                unsafe { libc::kill(*pid, libc::SIGKILL) };
            }
            reap_zombies();
            h.fail(format!(
                "{what}: {} process(es) survived for {GONE_BOUND:?}: {}",
                survivors.len(),
                described.join("; ")
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The workload: marks `started`, leaves a child in a session of its own that
/// marks `escaped`, and then waits on standard input (as does the child). An
/// asynchronous list gets `/dev/null` as its standard input (POSIX), so the
/// child reads the pipe through descriptor 3.
pub const RUNNING_WORKLOAD: &str = "exec 3<&0; touch started; \
     (setsid sh -c 'touch escaped; read _ <&3' &); \
     read _";

pub fn workspace_markers(ws: &Path) -> String {
    ["started", "escaped"]
        .iter()
        .map(|marker| format!("{marker}={}", ws.join(marker).exists()))
        .collect::<Vec<_>>()
        .join(" ")
}
