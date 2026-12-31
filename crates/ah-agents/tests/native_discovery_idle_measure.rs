// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Measures what native-session discovery costs on a host of many recorders
//! (`specs/AHR-Event-Fusion.md` § "Discovery wakeups"). It is a measurement,
//! not a gate: it is ignored by default, and the gates are the
//! `discovery_wakeups` tests of `session_watchers::recorder_ingest`.
//!
//! With `AH_MEASURE_DAEMON=1` the busy measurement subscribes every recorder
//! to one native-watch hub served on a socket, as the daemon serves it
//! (`specs/AHR-Event-Fusion.md` § "Discovery wakeups through the daemon").
//!
//! Two measurements:
//!
//! * `measure_idle_claude_discovery`: `AH_MEASURE_WATCHERS` (default 8)
//!   recorder session watchers on a real Claude Code config directory,
//!   `AH_MEASURE_CLAUDE_CONFIG_DIR` (read only: discovery never writes into a
//!   native home), each for its own temporary workspace, so none of them ever
//!   finds a session of its own and every one stays idle, as a recorder whose
//!   agent waits for input does.
//! * `measure_busy_claude_home`: the shape of a fleet host,
//!   `AH_MEASURE_WATCHERS` (default 30) recorders sharing one temporary
//!   Claude Code config directory, each with a session of its own in its own
//!   project directory, appended to every `AH_MEASURE_APPEND_MS` (default
//!   250) milliseconds, as a hundred working sessions do. Each recorder
//!   follows its own session; what the others write should cost it nothing.
//!
//! * `measure_idle_followed_sessions`: an idle wrapper,
//!   `AH_MEASURE_WATCHERS` (default 1) recorders each following a session of
//!   its own that was written once and is then left alone, as a session whose
//!   agent waits for input (`specs/AHR-Event-Fusion.md` § "Tail wakeups").
//!   It also reports this process's context switches, its threads' wakeups.
//!
//! After a warm-up each samples for `AH_MEASURE_SECS` (default 30) seconds
//! this process's CPU time and read syscalls (Linux), the file-system events
//! the discovery watches received and the passes they ran, and on macOS the
//! CPU time of `fseventsd`, which delivers every FSEvents stream's events,
//! and prints them. Run with
//! `cargo nextest run -p ah-agents --test native_discovery_idle_measure
//!  --run-ignored only --no-capture`.
//!
//! No mock: the watchers, the config directory and the kernel counters are
//! the real ones.

#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use ah_agents::session_watchers::recorder_ingest::{
    DiscoveryStats, prepare_recorder_session_watcher, spawn_recorder_session_watcher,
};
use ah_core::observed_events::AgentType;
use ah_process_output::ReliableOutput as _;

fn env_number(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|value| value.parse().ok()).unwrap_or(default)
}

/// This process's user plus system CPU time.
fn process_cpu() -> Duration {
    // SAFETY: `getrusage` writes into the zeroed struct it is given.
    let usage = unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_SELF, &mut usage);
        usage
    };
    let time = |tv: libc::timeval| {
        Duration::from_secs(tv.tv_sec as u64) + Duration::from_micros(tv.tv_usec as u64)
    };
    time(usage.ru_utime) + time(usage.ru_stime)
}

/// This process's read syscalls (`syscr` in `/proc/self/io`), where known.
fn read_syscalls() -> Option<u64> {
    std::fs::read_to_string("/proc/self/io")
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("syscr: ")?.trim().parse().ok())
}

/// This process's context switches, voluntary and not, summed over its
/// threads (`/proc/self/task/*/status`): how often its threads woke.
fn context_switches() -> Option<u64> {
    let mut total = 0;
    for task in std::fs::read_dir("/proc/self/task").ok()? {
        let Ok(status) = std::fs::read_to_string(task.ok()?.path().join("status")) else {
            continue;
        };
        total += status
            .lines()
            .filter_map(|line| {
                line.strip_prefix("voluntary_ctxt_switches:")
                    .or_else(|| line.strip_prefix("nonvoluntary_ctxt_switches:"))
            })
            .filter_map(|value| value.trim().parse::<u64>().ok())
            .sum::<u64>();
    }
    Some(total)
}

/// The CPU time `fseventsd` has used, where there is one (macOS): `ps`
/// prints it as `[[dd-]hh:]mm:ss.ss`.
fn fseventsd_cpu() -> Option<Duration> {
    // Elsewhere there is no `fseventsd`, and running `ps` would count its
    // reads and switches as this process's.
    if !cfg!(target_os = "macos") {
        return None;
    }
    let output = std::process::Command::new("ps")
        .args(["-A", "-o", "time=,comm="])
        .reliable_output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let line = text.lines().find(|line| line.trim_end().ends_with("/fseventsd"))?;
    let time = line.split_whitespace().next()?;
    let (days, rest) = match time.split_once('-') {
        Some((days, rest)) => (days.parse::<f64>().ok()?, rest),
        None => (0.0, time),
    };
    let seconds = rest.split(':').try_fold(0.0_f64, |total, part| {
        Some(total * 60.0 + part.parse::<f64>().ok()?)
    })?;
    Some(Duration::from_secs_f64(days * 86_400.0 + seconds))
}

/// One Claude Code user record of session `session_id` in `cwd`.
fn claude_record(cwd: &Path, session_id: &str, content: &str) -> String {
    let mut line = serde_json::json!({
        "parentUuid": null,
        "isSidechain": false,
        "userType": "external",
        "cwd": cwd,
        "sessionId": session_id,
        "version": "measure",
        "type": "user",
        "message": {"role": "user", "content": content},
        "uuid": uuid::Uuid::new_v4().to_string(),
        "timestamp": chrono::Utc::now().to_rfc3339(),
    })
    .to_string();
    line.push('\n');
    line
}

struct Sample {
    cpu: Duration,
    reads: Option<u64>,
    switches: Option<u64>,
    fseventsd: Option<Duration>,
    events: u64,
    passes: u64,
    started: Instant,
}

impl Sample {
    fn take(stats: &[Arc<DiscoveryStats>]) -> Self {
        Self {
            cpu: process_cpu(),
            reads: read_syscalls(),
            switches: context_switches(),
            fseventsd: fseventsd_cpu(),
            events: stats.iter().map(|stats| stats.watch_events()).sum(),
            passes: stats.iter().map(|stats| stats.passes()).sum(),
            started: Instant::now(),
        }
    }

    /// The line of what happened since `before`.
    fn report(&self, before: &Self, label: &str, watchers: u64) -> String {
        let elapsed = self.started.duration_since(before.started).as_secs_f64();
        let cpu = self.cpu.saturating_sub(before.cpu);
        let reads =
            self.reads.zip(before.reads).map(|(after, before)| after.saturating_sub(before));
        let switches_per_s = self
            .switches
            .zip(before.switches)
            .map(|(after, before)| after.saturating_sub(before) as f64 / elapsed);
        let fseventsd = self
            .fseventsd
            .zip(before.fseventsd)
            .map(|(after, before)| 100.0 * after.saturating_sub(before).as_secs_f64() / elapsed);
        format!(
            "MEASURE {label} watchers={watchers} seconds={elapsed:.1} cpu_ms={} \
             cpu_pct_of_one_core={:.2} read_syscalls={reads:?} watch_events={} \
             watch_events_per_s={:.1} passes={} context_switches_per_s={} \
             fseventsd_cpu_pct={}",
            cpu.as_millis(),
            100.0 * cpu.as_secs_f64() / elapsed,
            self.events - before.events,
            (self.events - before.events) as f64 / elapsed,
            self.passes - before.passes,
            switches_per_s.map_or_else(|| "n/a".to_owned(), |rate| format!("{rate:.1}")),
            fseventsd.map_or_else(|| "n/a".to_owned(), |pct| format!("{pct:.1}")),
        )
    }
}

/// A stand-in for the daemon's task-manager socket that serves only
/// native-watch subscribers, through one hub, as the daemon does
/// (`ah_server::recorder::RecordingAggregator`): the measurement of
/// discovery through the daemon (`AH_MEASURE_DAEMON=1`).
fn serve_native_watch(
    socket: &Path,
) -> ah_agents::session_watchers::native_watch_hub::NativeWatchHub {
    use ah_agents::session_watchers::native_watch_hub::{
        NativeWatchHub, serve_native_watch_subscriber,
    };
    use ah_core::task_manager_wire::TaskManagerMessage;
    let mut listener = ah_ipc::IpcListener::bind(socket).expect("bind the socket");
    let hub = NativeWatchHub::spawn();
    let serving = hub.clone();
    tokio::spawn(async move {
        while let Ok(mut stream) = listener.accept().await {
            let hub = serving.clone();
            tokio::spawn(async move {
                if let Ok(TaskManagerMessage::RegisterNativeWatchSubscriber(first)) =
                    TaskManagerMessage::read_from(&mut stream).await
                {
                    let _ = serve_native_watch_subscriber(&hub, stream, &first).await;
                }
            });
        }
    });
    hub
}

/// Start a Claude Code recorder watcher for `workspace` on `config_dir`,
/// subscribed to the native-watch hub at `daemon` when one is given.
fn start_watcher(
    config_dir: &Path,
    workspace: &Path,
    stop: &Arc<AtomicBool>,
    daemon: Option<&Path>,
) -> (
    Arc<DiscoveryStats>,
    tokio::sync::mpsc::Receiver<ah_agents::SessionFileEvent>,
) {
    std::fs::create_dir_all(workspace).expect("workspace");
    let env = vec![(
        "CLAUDE_CONFIG_DIR".to_owned(),
        config_dir.to_string_lossy().into_owned(),
    )];
    let plan = prepare_recorder_session_watcher(&AgentType::ClaudeCode, &env, workspace)
        .expect("prepare the watch plan")
        .with_agent_pid(Some(std::process::id()))
        .with_native_watch_sockets(daemon.map(Path::to_path_buf));
    let stats = plan.discovery_stats();
    let events = spawn_recorder_session_watcher(AgentType::ClaudeCode, plan, Arc::clone(stop))
        .expect("Claude Code has a recorder watcher");
    (stats, events)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
// A measurement's result is its printed line, read by whoever runs it with
// `--no-capture`; it is never part of a gated run (ignored by default).
#[allow(clippy::disallowed_methods)]
#[ignore = "measurement against a real Claude config directory; see the module docs"]
async fn measure_idle_claude_discovery() {
    let Ok(config_dir) = std::env::var("AH_MEASURE_CLAUDE_CONFIG_DIR") else {
        eprintln!("AH_MEASURE_CLAUDE_CONFIG_DIR is not set; nothing measured");
        return;
    };
    let watchers = env_number("AH_MEASURE_WATCHERS", 8);
    let seconds = env_number("AH_MEASURE_SECS", 30);
    let temp = tempfile::TempDir::new().expect("temporary workspaces");
    let stop = Arc::new(AtomicBool::new(false));
    let mut receivers = Vec::new();
    let mut stats = Vec::new();
    for index in 0..watchers {
        let (watcher_stats, events) = start_watcher(
            Path::new(&config_dir),
            &temp.path().join(format!("workspace-{index}")),
            &stop,
            None,
        );
        stats.push(watcher_stats);
        receivers.push(events);
    }
    tokio::time::sleep(Duration::from_secs(3)).await;
    let before = Sample::take(&stats);
    tokio::time::sleep(Duration::from_secs(seconds)).await;
    let after = Sample::take(&stats);
    stop.store(true, Ordering::Relaxed);
    println!("{}", after.report(&before, "idle", watchers));
    drop(receivers);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
// As above: the printed line is the result.
#[allow(clippy::disallowed_methods)]
#[ignore = "measurement of many recorders on one busy home; see the module docs"]
async fn measure_busy_claude_home() {
    let watchers = env_number("AH_MEASURE_WATCHERS", 30);
    let seconds = env_number("AH_MEASURE_SECS", 30);
    let append_every = Duration::from_millis(env_number("AH_MEASURE_APPEND_MS", 250));
    let temp = tempfile::TempDir::new().expect("temporary home");
    // Canonical: FSEvents and Claude Code both see `/var` as `/private/var`.
    let base = std::fs::canonicalize(temp.path()).expect("canonical temporary home");
    let config_dir = base.join("claude-config");
    std::fs::create_dir_all(config_dir.join("projects")).expect("projects");
    std::fs::create_dir_all(config_dir.join("sessions")).expect("registry");
    let stop = Arc::new(AtomicBool::new(false));
    let mut receivers = Vec::new();
    let mut stats = Vec::new();
    let mut sessions: Vec<(PathBuf, PathBuf, String)> = Vec::new();
    let daemon_socket = base.join("task-manager.sock");
    let hub = std::env::var_os("AH_MEASURE_DAEMON").map(|_| serve_native_watch(&daemon_socket));
    for index in 0..watchers {
        let workspace = base.join(format!("workspace-{index}"));
        let (watcher_stats, events) = start_watcher(
            &config_dir,
            &workspace,
            &stop,
            hub.as_ref().map(|_| daemon_socket.as_path()),
        );
        stats.push(watcher_stats);
        receivers.push(events);
        let project = config_dir
            .join("projects")
            .join(ah_agents::claude_code::session_store::claude_project_dir_for_cwd(&workspace));
        let session_id = uuid::Uuid::new_v4().to_string();
        sessions.push((
            workspace,
            project.join(format!("{session_id}.jsonl")),
            session_id,
        ));
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    for (workspace, transcript, session_id) in &sessions {
        std::fs::create_dir_all(transcript.parent().expect("project")).expect("project");
        std::fs::write(transcript, claude_record(workspace, session_id, "START"))
            .expect("transcript");
    }
    // Every recorder drains what it is forwarded, as the recorder does.
    let drained = receivers
        .into_iter()
        .map(|mut events| tokio::spawn(async move { while events.recv().await.is_some() {} }))
        .collect::<Vec<_>>();
    let appending = Arc::new(AtomicBool::new(true));
    let appender = {
        let appending = Arc::clone(&appending);
        std::thread::spawn(move || {
            let mut round = 0_u64;
            while appending.load(Ordering::Relaxed) {
                for (workspace, transcript, session_id) in &sessions {
                    let line = claude_record(workspace, session_id, &format!("TURN_{round}"));
                    if let Ok(mut file) = std::fs::OpenOptions::new().append(true).open(transcript)
                    {
                        let _ = file.write_all(line.as_bytes());
                    }
                }
                round += 1;
                std::thread::sleep(append_every);
            }
        })
    };
    tokio::time::sleep(Duration::from_secs(5)).await;
    let before = Sample::take(&stats);
    tokio::time::sleep(Duration::from_secs(seconds)).await;
    let after = Sample::take(&stats);
    appending.store(false, Ordering::Relaxed);
    let _ = appender.join();
    stop.store(true, Ordering::Relaxed);
    let label = if hub.is_some() { "busy-daemon" } else { "busy" };
    let subscribed = stats.iter().filter(|stats| stats.daemon_watch()).count();
    println!(
        "{} subscribed={subscribed} hub_watchers={}",
        after.report(&before, label, watchers),
        hub.as_ref().map_or(0, |hub| hub.stats().watchers())
    );
    for task in drained {
        let _ = tokio::time::timeout(Duration::from_secs(20), task).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
// As above: the printed line is the result.
#[allow(clippy::disallowed_methods)]
#[ignore = "measurement of idle recorders following their sessions; see the module docs"]
async fn measure_idle_followed_sessions() {
    let watchers = env_number("AH_MEASURE_WATCHERS", 1);
    let seconds = env_number("AH_MEASURE_SECS", 30);
    let temp = tempfile::TempDir::new().expect("temporary home");
    let base = std::fs::canonicalize(temp.path()).expect("canonical temporary home");
    let config_dir = base.join("claude-config");
    std::fs::create_dir_all(config_dir.join("projects")).expect("projects");
    std::fs::create_dir_all(config_dir.join("sessions")).expect("registry");
    let daemon_socket = base.join("task-manager.sock");
    let hub = std::env::var_os("AH_MEASURE_DAEMON").map(|_| serve_native_watch(&daemon_socket));
    let stop = Arc::new(AtomicBool::new(false));
    let mut stats = Vec::new();
    let mut drained = Vec::new();
    for index in 0..watchers {
        let workspace = base.join(format!("workspace-{index}"));
        let (watcher_stats, mut events) = start_watcher(
            &config_dir,
            &workspace,
            &stop,
            hub.as_ref().map(|_| daemon_socket.as_path()),
        );
        stats.push(watcher_stats);
        let project = config_dir
            .join("projects")
            .join(ah_agents::claude_code::session_store::claude_project_dir_for_cwd(&workspace));
        std::fs::create_dir_all(&project).expect("project");
        let session_id = uuid::Uuid::new_v4().to_string();
        std::fs::write(
            project.join(format!("{session_id}.jsonl")),
            claude_record(&workspace, &session_id, "START"),
        )
        .expect("transcript");
        drained.push(tokio::spawn(async move {
            while events.recv().await.is_some() {}
        }));
    }
    // Found, followed, read to its end; discovery's follow-up passes after
    // the new transcripts (5 s) end; then the sessions idle.
    tokio::time::sleep(Duration::from_secs(8)).await;
    let before = Sample::take(&stats);
    tokio::time::sleep(Duration::from_secs(seconds)).await;
    let after = Sample::take(&stats);
    stop.store(true, Ordering::Relaxed);
    let label = if hub.is_some() {
        "idle-followed-daemon"
    } else {
        "idle-followed"
    };
    println!("{}", after.report(&before, label, watchers));
    for task in drained {
        let _ = tokio::time::timeout(Duration::from_secs(20), task).await;
    }
}
