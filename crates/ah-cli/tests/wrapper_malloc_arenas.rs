// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(all(target_os = "linux", target_env = "gnu"))]

//! An `ah claude` wrapper bounds glibc's `malloc` arenas from its start, and
//! the agent it launches does not inherit the bound
//! (specs/Process-Memory-Bounds.md, PMB-AREQ5).
//!
//! glibc has no call that reads `M_ARENA_MAX` back, so the test reads its
//! effect from outside: every arena but the main one lives in heaps of
//! `HEAP_MAX_SIZE` (64 MiB on 64-bit glibc), each an anonymous mapping that
//! starts on a 64 MiB boundary, read-write for the part in use and `PROT_NONE`
//! for the rest of the reservation (`new_heap` in glibc's `malloc/arena.c`,
//! <https://sourceware.org/git/?p=glibc.git;a=blob;f=malloc/arena.c>).
//! Without a bound glibc gives every thread that allocates an arena of its own
//! (up to eight per core), so an unbounded wrapper, with its runtime workers
//! and blocking threads, shows several such heaps a few seconds after start;
//! a wrapper bounded to `SERVER_MALLOC_ARENAS` arenas shows at most one fewer
//! than that (the main arena is the program break, not a heap). A heap of an
//! arena that outgrew 64 MiB would count twice, which a wrapper that has just
//! started does not reach.
//!
//! The bound must not reach the agent: `MALLOC_ARENA_MAX` is the variable
//! that would carry it, and the stand-in agent records its environment. The
//! launch unsets the variable first, so the agent can only have it from `ah`.
//!
//! The agent is a deterministic stand-in pinned through the production
//! `AH_CLAUDE_BINARY` seam: no LLM, no credentials, no network (the same
//! fixture as `memory_cap_wrapper_exit.rs`). Tmux runs on a private server
//! (`common/private_tmux.rs`) with `TMUX` unset, and the launch gets an
//! isolated `AH_HOME` and `HOME`, so the host's daemon and sessions are never
//! touched. No mocks: the real `ah claude` recorder and launcher run.

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use tempfile::TempDir;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

#[path = "common/private_tmux.rs"]
mod private_tmux;
use private_tmux::{PrivateTmux, shell_quote, tmux_available};

const SUITE: &str = "wrapper-malloc-arenas";

/// How long the stand-in agent may take to start under a loaded host.
const START_BUDGET: Duration = Duration::from_secs(120);

/// How long the wrappers run after the agent has started before their maps
/// are read: long enough for their runtime workers and blocking threads to
/// have allocated, which is when an unbounded glibc gives each an arena.
const SETTLE: Duration = Duration::from_secs(5);

/// glibc's `HEAP_MAX_SIZE` on 64-bit targets: `2 * DEFAULT_MMAP_THRESHOLD_MAX`
/// (`malloc/arena.c`). Every non-main arena heap is this size and aligned to
/// it.
const HEAP_MAX_SIZE: u64 = 64 * 1024 * 1024;

fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

fn write_script(path: &Path, body: &str) {
    ah_test_process_tree::write_executable(path, format!("#!/bin/sh\n{body}"))
        .expect("write a script");
}

fn git(repo: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(repo)
        .reliable_output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn tmux_out(tmux: &PrivateTmux, args: &[&str]) -> String {
    let out = tmux.command().args(args).reliable_output().expect("run tmux");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Every variable of the test process that would change where a launch goes
/// or how its allocator behaves: all `AH_*` (the test wrapper's daemon and
/// socket paths, an enclosing session's markers), the dev shell's cache and
/// target locations, and glibc's own arena variable, so that the agent can
/// have `MALLOC_ARENA_MAX` only from `ah`.
fn ambient_names() -> Vec<String> {
    let mut names: Vec<String> = [
        "XDG_CACHE_HOME",
        "CARGO_HOME",
        "CARGO_TARGET_DIR",
        "IN_AGENT_SHELL",
        "LD_PRELOAD",
        "MALLOC_ARENA_MAX",
        "GLIBC_TUNABLES",
    ]
    .iter()
    .map(|name| name.to_string())
    .collect();
    names.extend(
        std::env::vars_os()
            .filter_map(|(name, _)| name.into_string().ok())
            .filter(|name| name.starts_with("AH_")),
    );
    names.sort();
    names.dedup();
    names
}

/// Kills the stand-in agent and stops the runner unit named after its
/// session, however the test ends.
struct Cleanup {
    pid_file: PathBuf,
    session_file: PathBuf,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        if let Some(pid) = read_trimmed(&self.pid_file) {
            let _ = Command::new("kill").args(["-KILL", &pid]).status();
        }
        if let Some(session) = read_trimmed(&self.session_file) {
            let _ = Command::new("systemctl")
                .args(["--user", "stop", "--quiet"])
                .arg(format!("ah-runner-{session}.service"))
                .status();
        }
    }
}

fn read_trimmed(path: &Path) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// One line of `/proc/<pid>/maps`.
struct Mapping {
    start: u64,
    end: u64,
    perms: String,
    anonymous: bool,
}

fn parse_maps(text: &str) -> Vec<Mapping> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let (start, end) = fields.next()?.split_once('-')?;
            let perms = fields.next()?.to_string();
            let _offset = fields.next()?;
            let _device = fields.next()?;
            let inode = fields.next()?;
            let path = fields.collect::<Vec<_>>().join(" ");
            Some(Mapping {
                start: u64::from_str_radix(start, 16).ok()?,
                end: u64::from_str_radix(end, 16).ok()?,
                perms,
                // glibc may name its arenas (`[anon: glibc: malloc arena]`,
                // the `glibc.mem.decorate_maps` tunable); other anonymous
                // mappings have no path.
                anonymous: inode == "0" && (path.is_empty() || path.starts_with("[anon:")),
            })
        })
        .collect()
}

/// The glibc arena heaps in `maps`: a read-write anonymous mapping starting
/// on a [`HEAP_MAX_SIZE`] boundary, followed by contiguous `PROT_NONE`
/// anonymous reservation (none once the heap is fully in use), the two
/// spanning exactly [`HEAP_MAX_SIZE`].
fn arena_heaps(maps: &[Mapping]) -> usize {
    let mut heaps = 0;
    for (index, mapping) in maps.iter().enumerate() {
        if !mapping.anonymous || mapping.perms != "rw-p" || mapping.start % HEAP_MAX_SIZE != 0 {
            continue;
        }
        let heap_end = mapping.start + HEAP_MAX_SIZE;
        let mut end = mapping.end;
        for next in &maps[index + 1..] {
            if end >= heap_end || next.start != end || !next.anonymous || next.perms != "---p" {
                break;
            }
            end = next.end;
        }
        if end == heap_end {
            heaps += 1;
        }
    }
    heaps
}

/// The executable `pid` runs, if it is still running.
fn exe_of(pid: u32) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/exe")).ok()
}

fn parent_of(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // `pid (comm) state ppid ...`: the command may hold spaces and `)`.
    let after_comm = &stat[stat.rfind(')')? + 1..];
    after_comm.split_whitespace().nth(1)?.parse().ok()
}

fn thread_count(pid: u32) -> usize {
    std::fs::read_dir(format!("/proc/{pid}/task")).map_or(0, |dir| dir.count())
}

fn cmdline_of(pid: u32) -> String {
    std::fs::read(format!("/proc/{pid}/cmdline"))
        .map(|bytes| String::from_utf8_lossy(&bytes).replace('\0', " ").trim().to_string())
        .unwrap_or_default()
}

/// The `ah` wrapper processes of this launch: the foreground recorder (the
/// pane's process, `exec`ed by the launch script) and every `ah` among the
/// agent's ancestors (the `--no-record` launcher, wherever its runner placed
/// it), skipping single-threaded re-execs that only wait for their child.
fn wrapper_pids(recorder: u32, agent: u32) -> Vec<u32> {
    let ah = ah_bin().canonicalize().expect("canonical ah binary");
    let is_ah = |pid: u32| exe_of(pid).is_some_and(|exe| exe == ah);
    let mut pids = Vec::new();
    if is_ah(recorder) {
        pids.push(recorder);
    }
    let mut pid = agent;
    while let Some(parent) = parent_of(pid).filter(|&parent| parent > 1) {
        if is_ah(parent) && !pids.contains(&parent) {
            pids.push(parent);
        }
        pid = parent;
    }
    pids
}

#[test]
fn an_ah_claude_wrapper_bounds_its_arenas_and_its_agent_does_not_inherit_the_bound() {
    let mut log = FailureLog::new(SUITE, "wrapper-arenas");
    if !tmux_available() {
        log.note("tmux is not installed; the test cannot run its pane");
        panic!("tmux is required: {}", log.path().display());
    }
    let arenas = usize::try_from(ah_rest_server::allocator::SERVER_MALLOC_ARENAS)
        .expect("a positive arena bound");
    let root = TempDir::new().expect("temp root");
    let base = root.path().canonicalize().expect("canonical root");
    let (ah_home, home, repo, scripts) = (
        base.join("ah-home"),
        base.join("home"),
        base.join("repo"),
        base.join("scripts"),
    );
    for dir in [&ah_home, &home, &repo, &scripts] {
        std::fs::create_dir_all(dir).expect("create fixture dir");
    }
    std::fs::write(ah_home.join("config.toml"), "").expect("empty AH config");
    git(&repo, &["init", "-q"]);
    git(
        &repo,
        &[
            "-c",
            "user.email=t@example.invalid",
            "-c",
            "user.name=T",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ],
    );

    let pid_file = base.join("agent.pid");
    let session_file = base.join("agent.session");
    let env_file = base.join("agent.env");
    let agent = scripts.join("fake-claude");
    // The environment is written before the pid, so a pid on disk means the
    // environment is complete.
    write_script(
        &agent,
        &format!(
            "if [ \"$1\" = \"--version\" ]; then echo '2.1.312 (Claude Code)'; exit 0; fi\n\
             env > '{env}'\n\
             echo \"$AH_SESSION_ID\" > '{session}'\n\
             echo \"$$\" > '{pid}'\n\
             i=0\n\
             while :; do i=$((i+1)); echo \"stand-in agent line $i\"; sleep 0.2; done\n",
            env = env_file.display(),
            pid = pid_file.display(),
            session = session_file.display(),
        ),
    );
    let _cleanup = Cleanup {
        pid_file: pid_file.clone(),
        session_file,
    };

    let mut prelude = String::new();
    for name in ambient_names() {
        prelude.push_str(&format!("unset {name}\n"));
    }
    for (name, value) in [
        ("HOME", home.display().to_string()),
        ("AH_HOME", ah_home.display().to_string()),
        ("AH_CACHE_HOME", ah_home.join("cache").display().to_string()),
        ("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key".to_string()),
        ("AH_CLAUDE_BINARY", agent.display().to_string()),
        ("AH_LOG_LEVEL", "info".to_string()),
        ("AH_LOG_FILE", base.join("ah.log").display().to_string()),
    ] {
        prelude.push_str(&format!("export {name}={}\n", shell_quote(&value)));
    }
    let launch = scripts.join("launch.sh");
    write_script(
        &launch,
        &format!(
            "{prelude}cd {repo}\nexec {ah} claude --no-sandbox --working-copy in-place --cwd {repo}\n",
            repo = shell_quote(&repo.display().to_string()),
            ah = shell_quote(&ah_bin().display().to_string()),
        ),
    );

    let tmux_dir = TempDir::new().expect("tmux dir");
    let tmux = PrivateTmux::start(tmux_dir.path(), "wrapper-arenas", "sleep 3600\n", 120, 40);
    let command = format!("sh {}", shell_quote(&launch.display().to_string()));
    let pane = tmux_out(
        &tmux,
        &["new-window", "-d", "-P", "-F", "#{pane_id}", &command],
    );
    let recorder: u32 = tmux_out(
        &tmux,
        &["display-message", "-p", "-t", &pane, "#{pane_pid}"],
    )
    .parse()
    .expect("the pane's pid");

    let started = Instant::now();
    let agent_pid = loop {
        if let Some(pid) = read_trimmed(&pid_file).and_then(|pid| pid.parse::<u32>().ok()) {
            break pid;
        }
        if started.elapsed() > START_BUDGET {
            log.note(&format!(
                "launch pane:\n{}",
                tmux_out(&tmux, &["capture-pane", "-p", "-J", "-S", "-", "-t", &pane])
            ));
            panic!(
                "the stand-in agent did not start within {START_BUDGET:?} (see {})",
                log.path().display()
            );
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    std::thread::sleep(SETTLE);

    let wrappers = wrapper_pids(recorder, agent_pid);
    let mut report = Vec::new();
    for &pid in &wrappers {
        let maps = std::fs::read_to_string(format!("/proc/{pid}/maps")).unwrap_or_default();
        let heaps = arena_heaps(&parse_maps(&maps));
        let threads = thread_count(pid);
        log.note(&format!(
            "pid {pid} ({}): {threads} threads, {heaps} arena heaps",
            cmdline_of(pid)
        ));
        report.push((pid, threads, heaps));
    }
    let agent_env = std::fs::read_to_string(&env_file).unwrap_or_default();

    assert!(
        report.iter().any(|&(pid, ..)| pid == recorder),
        "the pane runs the `ah claude` recorder (pid {recorder}) (see {})",
        log.path().display()
    );
    for &(pid, threads, heaps) in &report {
        // Only a process with threads besides its main one can have a second
        // arena at all; the single-threaded re-execs are not what is bounded.
        if threads > 1 {
            assert!(
                heaps < arenas,
                "wrapper pid {pid} ({}) runs {threads} threads over {heaps} arena heaps: more \
                 than the {arenas} arenas `ah` bounds a wrapper to, less the main arena \
                 (see {})",
                cmdline_of(pid),
                log.path().display()
            );
        }
    }
    assert!(
        !agent_env.is_empty(),
        "the stand-in agent recorded its environment (see {})",
        log.path().display()
    );
    assert!(
        !agent_env.lines().any(|line| line.starts_with("MALLOC_ARENA_MAX=")),
        "the agent inherited MALLOC_ARENA_MAX from `ah`: the wrapper's arena bound must stay \
         in the wrapper (see {})",
        log.path().display()
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The heap pattern is recognised, partly or fully in use, and nothing
    /// else is taken for one: a misaligned region, a file mapping, a thread
    /// stack (guard page first) and a reservation that is too short.
    #[test]
    fn arena_heaps_are_recognised_in_maps() {
        let maps = "\
7f0000000000-7f0000021000 rw-p 00000000 00:00 0 \n\
7f0000021000-7f0004000000 ---p 00000000 00:00 0 \n\
7f0004000000-7f0008000000 rw-p 00000000 00:00 0 [anon: glibc: malloc arena]\n\
7f0010000000-7f0010001000 ---p 00000000 00:00 0 \n\
7f0010001000-7f0014000000 rw-p 00000000 00:00 0 \n\
7f0020000000-7f0020021000 rw-p 00000000 fd:01 1234 /usr/lib/libfoo.so\n\
7f0020021000-7f0024000000 ---p 00000000 00:00 0 \n\
7f0030001000-7f0030021000 rw-p 00000000 00:00 0 \n\
7f0030021000-7f0034001000 ---p 00000000 00:00 0 \n\
7f0040000000-7f0040021000 rw-p 00000000 00:00 0 \n\
7f0040021000-7f0042000000 ---p 00000000 00:00 0 \n";
        assert_eq!(arena_heaps(&parse_maps(maps)), 2);
    }
}
