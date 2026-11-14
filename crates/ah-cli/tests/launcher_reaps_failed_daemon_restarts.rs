// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(target_os = "linux")]

//! A long-lived `ah claude` launcher whose daemon goes away and cannot be
//! started again does not accumulate zombie `ah` children.
//!
//! On 2026-11-05 a host melted down (load about 11,700, the OOM killer took
//! the user's systemd). Three long-lived `ah claude` launchers of the 0.6.16
//! release held about 50,000 zombie `.ah-wrapped` children each — the `ah`
//! binary itself, at about 43 a minute. The launchers had been running since
//! 2026-11-02, when a newer build's migration locked the shared database out
//! of 0.6.16: the healthy daemon they had started with was replaced, every
//! daemon a 0.6.16 recorder started in its place exited during
//! initialisation, and each of those attempts stayed a zombie of its launcher
//! for the launcher's whole life (fixed by 7241cc749a; the launchers' shared
//! log holds about 7,500 "daemon exited during initialisation … respawning"
//! warnings an hour from 2026-11-02 10:00 to 2026-11-03 06:00).
//!
//! This is that scenario end to end, at the launcher a user runs:
//!
//! 1. A private daemon namespace is warmed up, so the launch finds a healthy
//!    daemon as the overnight launchers did.
//! 2. `ah claude --no-viewer` runs with the overnight launchers' flags and a
//!    stand-in agent (the production `AH_CLAUDE_BINARY` seam) that stays
//!    alive and runs its turn hooks every second, so the recorder keeps
//!    projecting activity events to the daemon.
//! 3. The daemon is killed, and from then on every daemon start fails: the
//!    production `AH_BIN` override names a wrapper that runs the real `ah`
//!    for everything except a daemon start, which records its pid and exits
//!    1 as a daemon refusing its database does.
//! 4. For [`OBSERVE`] the test samples, from `/proc`, every zombie whose
//!    parent is the launcher or one of its descendants, while the launcher
//!    keeps retrying through many start-up rounds.
//!
//! It asserts that the launcher itself (the recorded parent of each attempt)
//! made at least [`MIN_FAILED_STARTS`] failed start-up attempts (so the
//! scenario really ran many cycles), that no sample
//! saw more than one zombie in the launcher's tree (a just-exited attempt the
//! launcher is about to reap), that no zombie survived [`REAP_BUDGET`], and
//! that the tree holds none once [`REAP_BUDGET`] has passed after the
//! observation (which also covers the attempts of its last seconds).
//!
//! The lower layers are pinned by
//! `crates/ah-server/tests/detached_child_reaping.rs` (`spawn_detached`,
//! `ensure_daemon_running`) and `recorder_reaps_failed_daemon_starts.rs`
//! (`ah agent record` failing from its first start).
//!
//! Every process the launch starts is torn down by an
//! [`ah_test_process_tree::ProcessTree`] (environment marker, process group
//! and parent links), the daemon by [`private_daemon::PrivateDaemon`] (by the
//! PID in its PID file, and by its owner watchdog if this test is killed),
//! and the stand-in agent by the PID it recorded, on success and on panic
//! alike. Nothing is killed by name or command-line pattern: the test kills
//! only the PIDs it started (a `pkill -f` of the test's root used to sweep
//! up after these, and would also have hit any unrelated process whose
//! command line happened to name that path).
//!
//! @tag daemon
//! @tag recorder
//! @tag launcher
//! @spec specs/Auto-Daemonization.md

use ah_process_output::ReliableOutput;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

#[path = "common/private_daemon.rs"]
mod private_daemon;
use private_daemon::PrivateDaemon;

#[path = "common/recorded_process.rs"]
mod recorded_process;
use recorded_process::RecordedProcess;

const SUITE: &str = "launcher-reaps-failed-daemon-restarts";

/// How long the launcher keeps retrying against a daemon that cannot start.
/// The launcher makes about one failed start a second, so this is several
/// times [`MIN_FAILED_STARTS`] while the whole test stays inside nextest's
/// default 60 s budget.
const OBSERVE: Duration = Duration::from_secs(20);

/// Failed start-up attempts the launcher must have made during [`OBSERVE`]:
/// several `ensure_daemon_running` rounds of up to five spawns each.
const MIN_FAILED_STARTS: usize = 10;

/// The most zombies one sample may see in the launcher's tree: the attempt
/// that just exited and is about to be reaped.
const MAX_ZOMBIES_PER_SAMPLE: usize = 1;

/// How long a zombie may stay unreaped before it counts as leaked. Reaping
/// follows the exit at once; an unreaped child stays a zombie for its
/// parent's whole life, so a leak fails at this bound however wide it is.
const REAP_BUDGET: Duration = Duration::from_secs(5);

/// How long the launch may take to start the stand-in agent. It takes about
/// 2.5 s on an idle host; the bound keeps the warm-up, this wait, [`OBSERVE`]
/// and the final [`REAP_BUDGET`] inside nextest's default 60 s, so a slow
/// launch fails here with the launch output rather than as a bare timeout.
const AGENT_START_BUDGET: Duration = Duration::from_secs(15);

const SAMPLE_INTERVAL: Duration = Duration::from_millis(200);

fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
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

fn recorded_pids(file: &Path) -> Vec<u32> {
    std::fs::read_to_string(file)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.split_whitespace().next()?.parse().ok())
        .collect()
}

/// The parent of each failed daemon start, as the wrapper recorded it
/// (`<pid> <parent>` per line).
fn recorded_parents(file: &Path) -> Vec<u32> {
    std::fs::read_to_string(file)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.split_whitespace().nth(1)?.parse().ok())
        .collect()
}

/// One process as `/proc/<pid>/stat` describes it.
struct Proc {
    ppid: u32,
    state: char,
    comm: String,
}

fn process_table() -> BTreeMap<u32, Proc> {
    let mut table = BTreeMap::new();
    for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|name| name.parse::<u32>().ok()) else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue;
        };
        let (Some(open), Some(close)) = (stat.find('('), stat.rfind(')')) else {
            continue;
        };
        let comm = stat[open + 1..close].to_string();
        let mut rest = stat[close + 1..].split_whitespace();
        let state = rest.next().and_then(|s| s.chars().next()).unwrap_or('?');
        let ppid = rest.next().and_then(|p| p.parse().ok()).unwrap_or(0);
        table.insert(pid, Proc { ppid, state, comm });
    }
    table
}

/// The zombies whose parent is `root` or one of its descendants, as
/// `(pid, parent, comm)`. Read from `/proc` only: nothing here waits for any
/// pid, so the count is exactly what the launcher's tree has not reaped.
fn zombies_in_tree(root: u32) -> Vec<(u32, u32, String)> {
    let table = process_table();
    let mut children: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for (pid, proc) in &table {
        children.entry(proc.ppid).or_default().push(*pid);
    }
    let mut tree = BTreeSet::from([root]);
    let mut queue = vec![root];
    while let Some(pid) = queue.pop() {
        for child in children.get(&pid).into_iter().flatten() {
            if tree.insert(*child) {
                queue.push(*child);
            }
        }
    }
    table
        .iter()
        .filter(|(_, proc)| proc.state == 'Z' && tree.contains(&proc.ppid))
        .map(|(pid, proc)| (*pid, proc.ppid, proc.comm.clone()))
        .collect()
}

/// Kills, however the test ends, the stand-in agent by the PID it recorded
/// (and the start time read when the test saw it start, so a reused PID is
/// never signalled). Runs after the process tree's own teardown, which
/// reaches the agent as well; this keeps the agent from outliving a test
/// whose tree could not prove it. The failed daemon attempts exit by
/// themselves, and the daemon is [`PrivateDaemon`]'s.
#[derive(Default)]
struct AgentStop {
    agent: Option<RecordedProcess>,
}

impl Drop for AgentStop {
    fn drop(&mut self) {
        if let Some(agent) = self.agent {
            agent.kill();
        }
    }
}

#[test]
fn a_long_lived_launcher_does_not_accumulate_zombies_while_its_daemon_cannot_start() {
    let mut log = FailureLog::new(SUITE, "daemon-restarts-keep-failing");
    // Short and under /tmp: Unix socket paths are bounded at 108 bytes.
    let root = tempfile::Builder::new().prefix("ah-lrfd-").tempdir_in("/tmp").expect("tempdir");
    let base = root.path().canonicalize().expect("canonical root");
    let (home, ah_home, repo, bin, runtime, xdg) = (
        base.join("u"),
        base.join("h"),
        base.join("repo"),
        base.join("bin"),
        base.join("r"),
        base.join("x"),
    );
    for dir in [&home, &ah_home, &repo, &bin, &runtime, &xdg] {
        std::fs::create_dir_all(dir).expect("create fixture directory");
    }
    std::fs::write(ah_home.join("config.toml"), "").expect("empty AH config");
    git(&repo, &["init", "-q", "--initial-branch=main"]);
    git(
        &repo,
        &[
            "-c",
            "user.email=t@example.invalid",
            "-c",
            "user.name=T",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ],
    );

    let agent_pid_file = base.join("agent.pid");
    let failed_starts = base.join("failed-daemon-starts");
    let fail_flag = base.join("daemon-cannot-start");
    let mut agent_stop = AgentStop::default();
    let daemon = PrivateDaemon::new(&ah_home);

    // The stand-in agent stays alive and, every second, runs the turn hooks
    // `ah claude` installs for Claude Code (`agent fs snapshot --activity`
    // against the recorder socket named in its `--settings`), as a working
    // agent does on every turn. Each one makes the launcher's recorder
    // project an activity event to the daemon, which is what makes it try to
    // start the daemon again; terminal output alone sends the daemon nothing.
    let agent = bin.join("claude");
    ah_test_process_tree::write_executable(
        &agent,
        format!(
            "#!/bin/sh\n\
             case \"$1\" in --version) echo '2.1.312 (Claude Code)'; exit 0 ;; esac\n\
             echo $$ > '{pid}'\n\
             sock=$(printf '%s\\n' \"$*\" | sed -n 's/.*--recorder-socket \\([^ ]*\\).*/\\1/p' | head -n 1)\n\
             while :; do\n\
               echo \"stand-in agent tick $(date +%s)\"\n\
               '{ah}' agent fs snapshot --recorder-socket \"$sock\" --activity resumed >/dev/null 2>&1\n\
               '{ah}' agent fs snapshot --recorder-socket \"$sock\" --activity awaiting-input >/dev/null 2>&1\n\
               sleep 1\n\
             done\n",
            pid = agent_pid_file.display(),
            ah = ah_bin().display(),
        ),
    )
    .expect("write the stand-in agent");

    // Every daemon start fails once the flag exists, the way a daemon that
    // refuses a database a newer build migrated exits during initialisation.
    // `$$` is the process the launcher forked (no `exec` before the exit).
    let wrapper = bin.join("ah-daemon-cannot-start");
    ah_test_process_tree::write_executable(
        &wrapper,
        format!(
            "#!/bin/sh\n\
             case \" $* \" in *' daemon serve '*|*' server start '*)\n\
               if [ -e '{flag}' ]; then echo \"$$ $PPID\" >> '{pids}'; exit 1; fi ;;\n\
             esac\n\
             exec '{ah}' \"$@\"\n",
            flag = fail_flag.display(),
            pids = failed_starts.display(),
            ah = ah_bin().display(),
        ),
    )
    .expect("write the daemon wrapper");

    // A clean environment: nothing of the developer's or an enclosing agent
    // session's (`AH_*`, `TMUX`, the command-trace `LD_PRELOAD`, the shared
    // `XDG_RUNTIME_DIR`) reaches the launch.
    let command = |args: &[&str]| {
        let mut command = Command::new(&wrapper);
        command
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("LANG", "C.UTF-8")
            .env("TERM", "dumb")
            .env(
                "USER",
                std::env::var_os("USER").unwrap_or_else(|| "test".into()),
            )
            .env("HOME", &home)
            .env("XDG_RUNTIME_DIR", &runtime)
            // `TMUX` is cleared above; a private socket directory keeps any
            // `tmux` the launch might run away from the developer's server.
            .env("TMUX_TMPDIR", &runtime)
            .env("XDG_STATE_HOME", xdg.join("state"))
            .env("XDG_DATA_HOME", xdg.join("data"))
            .env("XDG_CONFIG_HOME", xdg.join("config"))
            .env("XDG_CACHE_HOME", xdg.join("cache"))
            .env("AH_CACHE_HOME", ah_home.join("cache"))
            .env("AH_BIN", &wrapper)
            .env("AH_CLAUDE_BINARY", &agent)
            .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
            .current_dir(&repo)
            .stdin(Stdio::null())
            .args(args);
        daemon.configure(&mut command);
        command
    };

    let mut tree = ah_test_process_tree::ProcessTree::new("launcher_reaps_failed_daemons");

    // 1. A healthy daemon, as the overnight launchers found at their start.
    let warm = tree
        .output(&mut command(&["session", "list", "--json"]))
        .expect("run the daemon warm-up");
    log.output("daemon warm-up", &warm);
    assert!(
        daemon.pid_file().exists(),
        "the warm-up did not start the private daemon; log {} daemon log {}",
        log.path().display(),
        daemon.log_file().display()
    );

    // 2. The long-lived launcher.
    let launch_out = base.join("launch.out");
    let mut launch = command(&[
        "claude",
        "--no-viewer",
        "--no-sandbox",
        "--working-copy",
        "in-place",
        "--fs-snapshots",
        "disable",
        "--home-isolation",
        "host",
        "--",
        "--dangerously-skip-permissions",
    ]);
    launch
        .stdout(std::fs::File::create(&launch_out).expect("launch stdout"))
        .stderr(Stdio::from(
            std::fs::File::options().append(true).open(&launch_out).expect("launch stderr"),
        ));
    let launcher = tree.spawn(&mut launch).expect("spawn ah claude");
    let launcher_pid = launcher.id();
    log.note(&format!(
        "launcher pid {launcher_pid}; output {}",
        launch_out.display()
    ));

    let started = Instant::now();
    while recorded_pids(&agent_pid_file).is_empty() {
        let exited = launcher.try_wait().ok().flatten();
        if exited.is_some() || started.elapsed() > AGENT_START_BUDGET {
            log.note(&format!(
                "launch output:\n{}",
                std::fs::read_to_string(&launch_out).unwrap_or_default()
            ));
            panic!(
                "the launch never started its agent (exit {exited:?} after {:?}); log {}",
                started.elapsed(),
                log.path().display()
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    agent_stop.agent = RecordedProcess::capture(&agent_pid_file);
    log.note(&format!("agent started after {:?}", started.elapsed()));

    // 3. The daemon goes away and can never start again.
    std::fs::write(&fail_flag, "").expect("arm the failing daemon");
    daemon.stop();

    // 4. Sample the launcher's tree while it keeps retrying.
    let mut first_seen: BTreeMap<u32, Instant> = BTreeMap::new();
    let mut leaked: BTreeMap<u32, (u32, String)> = BTreeMap::new();
    let mut max_per_sample = 0usize;
    let mut worst_sample = Vec::new();
    let observe_from = Instant::now();
    let mut launcher_exited = None;
    while observe_from.elapsed() < OBSERVE {
        if let Some(status) = launcher.try_wait().ok().flatten() {
            launcher_exited = Some(status);
            break;
        }
        let now = Instant::now();
        let zombies = zombies_in_tree(launcher_pid);
        if zombies.len() > max_per_sample {
            max_per_sample = zombies.len();
            worst_sample = zombies.clone();
        }
        let current: BTreeSet<u32> = zombies.iter().map(|(pid, _, _)| *pid).collect();
        first_seen.retain(|pid, _| current.contains(pid));
        for (pid, parent, comm) in zombies {
            let seen = *first_seen.entry(pid).or_insert(now);
            if now.duration_since(seen) >= REAP_BUDGET {
                leaked.insert(pid, (parent, comm));
            }
        }
        std::thread::sleep(SAMPLE_INTERVAL);
    }
    // The attempts of the last few seconds had less than REAP_BUDGET to be
    // reaped in the loop above; give them that long now, with the launcher
    // still running, and require an empty tree.
    let settle_from = Instant::now();
    let mut final_zombies = zombies_in_tree(launcher_pid);
    while !final_zombies.is_empty() && settle_from.elapsed() < REAP_BUDGET {
        std::thread::sleep(SAMPLE_INTERVAL);
        final_zombies = zombies_in_tree(launcher_pid);
    }
    let attempts = recorded_pids(&failed_starts);
    let from_launcher = recorded_parents(&failed_starts)
        .into_iter()
        .filter(|parent| *parent == launcher_pid)
        .count();
    log.note(&format!(
        "after {:?}: {} failed daemon start(s), {from_launcher} spawned by the launcher; most zombies in one sample {max_per_sample} \
         {worst_sample:?}; zombies at the end {}; leaked (unreaped > {REAP_BUDGET:?}) {}",
        observe_from.elapsed(),
        attempts.len(),
        final_zombies.len(),
        leaked.len()
    ));
    log.note(&format!(
        "launch output:\n{}",
        std::fs::read_to_string(&launch_out).unwrap_or_default()
    ));

    let survivors = tree.teardown();
    drop(daemon);

    assert!(
        launcher_exited.is_none(),
        "the launcher exited ({launcher_exited:?}) while its agent was still running, so the \
         scenario proves nothing; log {}",
        log.path().display()
    );
    assert!(
        from_launcher >= MIN_FAILED_STARTS,
        "the launcher itself made only {from_launcher} failed daemon start(s) in {OBSERVE:?} \
         ({} in all), fewer than the {MIN_FAILED_STARTS} the scenario needs; log {}",
        attempts.len(),
        log.path().display()
    );
    assert!(
        leaked.is_empty() && max_per_sample <= MAX_ZOMBIES_PER_SAMPLE && final_zombies.is_empty(),
        "the launcher's tree accumulates zombies while its daemon cannot start: {} of {} \
         failed daemon start(s) stayed unreaped longer than {REAP_BUDGET:?}, one sample saw \
         {max_per_sample} zombies (at most {MAX_ZOMBIES_PER_SAMPLE} allowed), {} still there \
         {REAP_BUDGET:?} after the observation; leaked (pid -> parent, comm) {leaked:?}; log {}",
        leaked.len(),
        attempts.len(),
        final_zombies.len(),
        log.path().display()
    );
    assert!(
        survivors.is_empty(),
        "the teardown left processes running: {survivors:?}"
    );
}
