// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Every test in this file wires up unix-only APIs (std::os::unix,
// PermissionsExt, UnixStream, tokio::net::UnixStream); nothing here
// runs on Windows in practice, so gate the whole test target on unix
// to keep the Windows workspace build green.
#![cfg(unix)]

use ah_process_output::ReliableOutput;
use anyhow::Context;
use std::collections::{HashMap, HashSet};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use std::time::{SystemTime, UNIX_EPOCH};
use tempfile::TempDir;
use tracing::warn;

#[cfg(unix)]
const REPO_INIT_AGENT_LAUNCH_TIMEOUT: Duration = Duration::from_secs(180);
#[cfg(unix)]
// The embedded workflow can take longer than 30 seconds to reach the first tmux
// artifact on a host doing concurrent compilation. Keep the no-progress window
// large enough for that work while retaining time for a clean retry.
const REPO_INIT_AGENT_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
#[cfg(unix)]
const REPO_INIT_AGENT_LAUNCH_ATTEMPTS: usize = 2;

fn write_ah_lib(template: &str) -> TempDir {
    let dir = TempDir::new().expect("temp ah-lib");
    let workflows = dir.path().join("workflows");
    std::fs::create_dir_all(&workflows).expect("create workflows");
    std::fs::write(workflows.join("repo-init.md"), template).expect("write repo-init workflow");
    dir
}

fn ah_cmd(home: &TempDir, test_name: &str) -> Command {
    let log_dir = home.path().join("logs");
    std::fs::create_dir_all(&log_dir).expect("create log dir");
    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("ah"));
    cmd.env("AH_HOME", home.path())
        .env("AH_DAEMON_DB_PATH", home.path().join("daemon.sqlite"))
        .env("AH_LOG_FILE", log_dir.join(format!("{test_name}.log")));
    cmd
}

fn run_ah(home: &TempDir, test_name: &str, args: &[String]) -> Output {
    let output = ah_cmd(home, test_name).args(args).reliable_output().expect("run ah command");
    let log_path = home.path().join("logs").join(format!("{test_name}.command.log"));
    let log_content = format!(
        "args: {:?}\nstatus: {}\n\nstdout:\n{}\n\nstderr:\n{}\n",
        args,
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    std::fs::write(&log_path, log_content).expect("write command log");

    if !output.status.success() {
        let size = std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0);
        warn!(
            test_name,
            log = %log_path.display(),
            size_bytes = size,
            "ah repo init integration command failed; log available"
        );
    }

    output
}

fn assert_success_stdout_contains_all(output: Output, expected: &[&str]) {
    assert!(
        output.status.success(),
        "command failed; see per-test command log"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    for needle in expected {
        assert!(
            stdout.contains(needle),
            "expected stdout to contain {needle:?}\nstdout:\n{stdout}"
        );
    }
}

#[cfg(unix)]
fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf()
}

#[cfg(unix)]
fn mock_agent_binary() -> PathBuf {
    if let Some(path) = std::env::var_os("AH_MOCK_AGENT_BINARY") {
        return PathBuf::from(path);
    }

    // Honor CARGO_TARGET_DIR (relative values resolve against the workspace
    // root); the devshell relocates the build directory out of the worktree, so
    // a hardcoded `target` finds nothing.
    let target_dir = match std::env::var_os("CARGO_TARGET_DIR") {
        Some(dir) => {
            let path = PathBuf::from(dir);
            if path.is_absolute() {
                path
            } else {
                workspace_root().join(path)
            }
        }
        None => workspace_root().join("target"),
    };
    let mut path = target_dir.join("debug").join("mock-agent");
    if cfg!(windows) {
        path.set_extension("exe");
    }
    path
}

#[cfg(unix)]
fn init_git_repo(path: &Path) {
    std::fs::write(
        path.join("Cargo.toml"),
        "[package]\nname = \"repo-init-e2e\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("write Cargo.toml");
    std::fs::create_dir_all(path.join("src")).expect("create src");
    std::fs::write(
        path.join("src").join("lib.rs"),
        "pub fn demo() -> &'static str { \"ok\" }\n",
    )
    .expect("write lib");

    run_git(path, &["init"]);
    run_git(
        path,
        &["config", "user.email", "repo-init-e2e@example.test"],
    );
    run_git(path, &["config", "user.name", "Repo Init E2E"]);
    run_git(path, &["add", "."]);
    run_git(path, &["commit", "-m", "initial"]);
}

#[cfg(unix)]
fn run_git(path: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(path)
        .args(args)
        .reliable_output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {:?} failed\nstdout:\n{}\nstderr:\n{}",
        args,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(unix)]
#[derive(Clone, Copy)]
enum RepoInitAgentConfig {
    Acp,
    CodexWithAcpCommand,
}

#[cfg(unix)]
impl RepoInitAgentConfig {
    fn software(self) -> &'static str {
        match self {
            Self::Acp => "Acp",
            Self::CodexWithAcpCommand => "Codex",
        }
    }

    fn includes_acp_command(self) -> bool {
        matches!(self, Self::Acp | Self::CodexWithAcpCommand)
    }
}

#[cfg(unix)]
fn write_config(
    path: &Path,
    agent_config: RepoInitAgentConfig,
    mock_agent: &Path,
    scenario: &Path,
    mock_log: &Path,
) {
    let content = format!(
        r#"
[[default-agents]]
model = "default"
count = 1
settings = {{}}

[default-agents.agent]
software = "{}"
version = "latest"
"#,
        agent_config.software()
    );

    let content = if agent_config.includes_acp_command() {
        format!(
            r#"{content}
[default-agents.acp_stdio_launch_command]
binary = "{}"
args = ["--scenario", "{}", "--grace-period-ms", "0", "--log-file", "{}"]
"#,
            toml_escape(&mock_agent.display().to_string()),
            toml_escape(&scenario.display().to_string()),
            toml_escape(&mock_log.display().to_string())
        )
    } else {
        content
    };

    std::fs::write(path, content).expect("write config");
}

#[cfg(unix)]
fn toml_escape(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

#[cfg(unix)]
fn write_fake_tmux(bin_dir: &Path) -> PathBuf {
    let tmux = bin_dir.join("tmux");
    std::fs::create_dir_all(bin_dir).expect("create fake tmux bin dir");
    ah_test_process_tree::write_executable(
        &tmux,
        r#"#!/usr/bin/env bash
set -euo pipefail

log="${AH_TEST_TMUX_LOG:?}"
state="${AH_TEST_TMUX_STATE_DIR:?}"
agent_log="${AH_TEST_TMUX_AGENT_LOG:?}"
mkdir -p "$state" "$(dirname "$log")" "$(dirname "$agent_log")"
printf '%q ' "$@" >> "$log"
printf '\n' >> "$log"

while [[ $# -gt 0 ]]; do
  case "$1" in
    -L|-S|-f) shift 2 ;;
    --) shift; break ;;
    -*) shift ;;
    *) break ;;
  esac
done

cmd="${1:-}"
if [[ $# -gt 0 ]]; then
  shift
fi

session_file() {
  local name="${1:-ah}"
  name="${name%%:*}"
  name="${name%%.*}"
  name="${name//[^A-Za-z0-9_.-]/_}"
  printf '%s/session-%s' "$state" "${name:-ah}"
}

target_session_arg() {
  local target=""
  while [[ $# -gt 0 ]]; do
    case "$1" in
      -t)
        target="$2"
        shift 2
        ;;
      --)
        shift
        break
        ;;
      -*)
        shift
        ;;
      *)
        if [[ -z "$target" ]]; then
          target="$1"
        fi
        shift
        ;;
    esac
  done
  printf '%s' "${target:-ah}"
}

log_launcher_script() {
  local pane_cmd="$1"
  case "$pane_cmd" in
    sh\ *ah-env-*)
      # The script's path is quoted: read the line as the pane's shell does.
      eval "set -- $pane_cmd"
      local script="$2"
      if [[ -f "$script" ]]; then
        printf 'launcher-script: %s\n' "$script" >> "$agent_log"
        sed -n 's/^exec /launcher-exec: exec /p' "$script" >> "$agent_log"
      fi
      ;;
  esac
}

case "$cmd" in
  -V)
    echo "tmux 3.4"
    ;;
  has-session)
    target="$(target_session_arg "$@")"
    test -f "$(session_file "$target")"
    ;;
  new-session)
    session_name="ah"
    while [[ $# -gt 0 ]]; do
      case "$1" in
        -s) session_name="$2"; shift 2 ;;
        --) shift; break ;;
        -*) shift ;;
        *) shift ;;
      esac
    done
    touch "$(session_file "$session_name")"
    ;;
  list-sessions)
    shopt -s nullglob
    for session in "$state"/session-*; do
      name="${session##*/session-}"
      echo "$name: 1 windows (created)"
    done
    ;;
  set-option|set-window-option|rename-window|select-window|select-pane|select-layout|display-message)
    ;;
  list-panes)
    echo "ah:1.0"
    ;;
  new-window)
    cwd=""
    target="ah"
    envs=()
    while [[ $# -gt 0 ]]; do
      case "$1" in
        -c) cwd="$2"; shift 2 ;;
        -e) envs+=("$2"); shift 2 ;;
        -t) target="$2"; shift 2 ;;
        -n) shift 2 ;;
        -a|-d|-P) shift ;;
        --) shift; break ;;
        -*) shift ;;
        *) break ;;
      esac
    done
    pane_cmd="$*"
    touch "$(session_file "$target")"
    log_launcher_script "$pane_cmd"
    if [[ "${AH_TEST_TMUX_CAPTURE_ONLY:-}" == "1" ]]; then
      printf 'capture-only: %s\n' "$pane_cmd" >> "$agent_log"
    else
      (
        # The test notes this process's start time while it waits here, so
        # its pid cannot name another process yet (`BackgroundAgentRecorder`).
        tries=0
        until [[ -e "$state/agent-recorded-$BASHPID" ]] || (( tries++ >= 500 )); do
          sleep 0.02
        done
        if [[ -n "$cwd" ]]; then
          cd "$cwd"
        fi
        for assignment in "${envs[@]}"; do
          export "$assignment"
        done
        bash -lc "$pane_cmd"
      ) >> "$agent_log" 2>&1 &
      echo "$!" > "$state/last-agent-pid"
    fi
    echo "ah:1.0"
    ;;
  *)
    ;;
esac
"#,
    )
    .expect("write fake tmux");
    tmux
}

#[cfg(unix)]
fn prepend_path(first: &Path) -> String {
    let existing = std::env::var_os("PATH").unwrap_or_default();
    let mut paths = vec![first.to_path_buf()];
    paths.extend(std::env::split_paths(&existing));
    std::env::join_paths(paths).expect("join PATH").to_string_lossy().into_owned()
}

#[cfg(unix)]
async fn wait_for_runner_exit(
    runner: &mut tui_testing::TuiTestRunner,
    timeout: Duration,
    progress_paths: &[&Path],
) -> anyhow::Result<RunnerWaitOutcome> {
    let deadline = Instant::now() + timeout;
    let mut idle_deadline = Instant::now() + REPO_INIT_AGENT_IDLE_TIMEOUT;
    let mut file_signature = progress_paths
        .iter()
        .map(|path| std::fs::metadata(path).ok().map(|metadata| metadata.len()))
        .collect::<Vec<_>>();
    while runner.child_is_alive() && Instant::now() < deadline && Instant::now() < idle_deadline {
        let drained = runner.drain_output_bounded(50, Duration::from_millis(250)).await?;
        let current_file_signature = progress_paths
            .iter()
            .map(|path| std::fs::metadata(path).ok().map(|metadata| metadata.len()))
            .collect::<Vec<_>>();
        if drained.bytes > 0 || current_file_signature != file_signature {
            file_signature = current_file_signature;
            idle_deadline = Instant::now() + REPO_INIT_AGENT_IDLE_TIMEOUT;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let _ = runner.drain_output_bounded(50, Duration::from_secs(1)).await?;
    let child_alive = runner.child_is_alive();
    Ok(RunnerWaitOutcome {
        terminal: runner.screen().contents(),
        child_alive,
        stalled: child_alive && Instant::now() >= idle_deadline,
    })
}

#[cfg(unix)]
struct RunnerWaitOutcome {
    terminal: String,
    child_alive: bool,
    stalled: bool,
}

#[cfg(unix)]
async fn wait_for_file(path: &Path, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if path.exists() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    path.exists()
}

#[cfg(unix)]
async fn wait_for_background_agent_exit(state_dir: &Path, timeout: Duration) -> anyhow::Result<()> {
    let pid_path = state_dir.join("last-agent-pid");
    if !wait_for_file(&pid_path, Duration::from_secs(5)).await {
        return Ok(());
    }

    let pid = std::fs::read_to_string(&pid_path)
        .with_context(|| format!("read background agent pid from {}", pid_path.display()))?
        .trim()
        .to_string();
    if !pid.chars().all(|ch| ch.is_ascii_digit()) {
        anyhow::bail!("invalid background agent pid {pid:?}");
    }
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let status = Command::new("sh")
            .args(["-c", &format!("kill -0 {pid} >/dev/null 2>&1")])
            .status()?;
        if !status.success() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    anyhow::bail!("background agent process {pid} did not exit before timeout")
}

#[cfg(unix)]
fn repo_init_tmux_socket_name(test_name: &str) -> String {
    let sanitized: String = test_name
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '-'
            }
        })
        .collect();
    format!("ah-repo-init-{sanitized}-{}", std::process::id())
}

/// Note `pid` and its start time, which together name one process, as the
/// background agent to stop at cleanup.
#[cfg(unix)]
fn record_background_agent(state_dir: &Path, pid: i32) {
    if let Some(start) = ah_proc_contain::walk::start_time(pid) {
        std::fs::write(state_dir.join("agent-identity"), format!("{pid} {start}"))
            .expect("record the background agent");
    }
}

/// Records every agent the stand-in tmux starts. The stand-in writes the
/// agent's pid and holds the agent until `agent-recorded-<pid>` exists.
#[cfg(unix)]
struct BackgroundAgentRecorder {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

#[cfg(unix)]
impl BackgroundAgentRecorder {
    fn start(state_dir: PathBuf) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let thread = std::thread::spawn(move || {
            let mut recorded = None;
            while !stopped.load(Ordering::Relaxed) {
                let pid = std::fs::read_to_string(state_dir.join("last-agent-pid"))
                    .ok()
                    .and_then(|pid| pid.trim().parse::<i32>().ok());
                if let Some(pid) = pid.filter(|pid| recorded != Some(*pid)) {
                    record_background_agent(&state_dir, pid);
                    std::fs::write(state_dir.join(format!("agent-recorded-{pid}")), "")
                        .expect("release the background agent");
                    recorded = Some(pid);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        Self {
            stop,
            thread: Some(thread),
        }
    }
}

#[cfg(unix)]
impl Drop for BackgroundAgentRecorder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(unix)]
struct RepoInitCleanupGuard {
    state_dir: PathBuf,
    tmux_socket: String,
    recorder: Option<BackgroundAgentRecorder>,
}

#[cfg(unix)]
impl RepoInitCleanupGuard {
    fn new(state_dir: PathBuf, tmux_socket: String) -> Self {
        let recorder = BackgroundAgentRecorder::start(state_dir.clone());
        Self {
            state_dir,
            tmux_socket,
            recorder: Some(recorder),
        }
    }
}

#[cfg(unix)]
impl Drop for RepoInitCleanupGuard {
    fn drop(&mut self) {
        drop(self.recorder.take());
        terminate_recorded_background_agent(&self.state_dir);
        reap_tmux_socket(&self.tmux_socket);
    }
}

#[cfg(unix)]
fn terminate_recorded_background_agent(state_dir: &Path) {
    let Ok(identity) = std::fs::read_to_string(state_dir.join("agent-identity")) else {
        return;
    };
    let Some((Ok(pid), Ok(start))) = identity
        .split_once(' ')
        .map(|(pid, start)| (pid.parse::<i32>(), start.parse::<u64>()))
    else {
        return;
    };
    if pid <= 1 || pid == std::process::id() as i32 {
        return;
    }
    // A process that started at another time is not the agent: the agent has
    // exited and its pid was given to another process.
    if ah_proc_contain::walk::start_time(pid) != Some(start) {
        return;
    }

    terminate_process_tree(pid);
}

#[cfg(unix)]
fn terminate_process_tree(root_pid: i32) {
    // Stop the owned root before walking the tree. Without this barrier, a
    // shell can fork another child after the `ps` snapshot and before it
    // receives TERM, leaving that child with the test's output descriptors.
    signal_process(root_pid, "STOP");
    let pids = freeze_process_tree(root_pid);

    for pid in &pids {
        signal_process(*pid, "TERM");
    }
    for pid in pids.iter().filter(|pid| **pid != root_pid) {
        signal_process(*pid, "CONT");
    }
    signal_process(root_pid, "CONT");

    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if pids.iter().all(|pid| !process_is_running(*pid)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    let mut remaining = pids;
    remaining.extend(process_tree_pids(root_pid));
    remaining.sort_unstable();
    remaining.dedup();
    for pid in remaining.iter().rev() {
        if process_is_running(*pid) {
            signal_process(*pid, "KILL");
            signal_process(*pid, "CONT");
        }
    }
}

#[cfg(unix)]
fn freeze_process_tree(root_pid: i32) -> Vec<i32> {
    let mut frozen = HashSet::new();
    let mut stable_scans = 0;

    while stable_scans < 2 {
        let pids = process_tree_pids(root_pid);
        let mut found_new = false;
        for pid in pids {
            if frozen.insert(pid) {
                signal_process(pid, "STOP");
                found_new = true;
            }
        }
        if found_new {
            stable_scans = 0;
        } else {
            stable_scans += 1;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    let mut pids = frozen.into_iter().collect::<Vec<_>>();
    pids.sort_unstable();
    pids
}

#[cfg(unix)]
fn process_tree_pids(root_pid: i32) -> Vec<i32> {
    let mut pids = collect_descendants(root_pid);
    pids.push(root_pid);
    pids.sort_unstable();
    pids.dedup();
    pids
}

#[cfg(unix)]
fn collect_descendants(root_pid: i32) -> Vec<i32> {
    let Ok(output) = Command::new("ps").args(["-eo", "pid=,ppid="]).reliable_output() else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }

    let mut children_by_parent: HashMap<i32, Vec<i32>> = HashMap::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let mut parts = line.split_whitespace();
        let (Some(pid), Some(ppid)) = (parts.next(), parts.next()) else {
            continue;
        };
        let (Ok(pid), Ok(ppid)) = (pid.parse::<i32>(), ppid.parse::<i32>()) else {
            continue;
        };
        children_by_parent.entry(ppid).or_default().push(pid);
    }

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut stack = children_by_parent.get(&root_pid).cloned().unwrap_or_default();
    while let Some(pid) = stack.pop() {
        if !seen.insert(pid) {
            continue;
        }
        out.push(pid);
        if let Some(children) = children_by_parent.get(&pid) {
            stack.extend(children.iter().copied());
        }
    }
    out
}

#[cfg(unix)]
fn process_is_running(pid: i32) -> bool {
    let Ok(output) = Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .reliable_output()
    else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    output
        .stdout
        .split(|byte| byte.is_ascii_whitespace())
        .find(|state| !state.is_empty())
        .is_some_and(|state| !state.starts_with(b"Z"))
}

#[cfg(unix)]
fn signal_process(pid: i32, signal: &str) {
    let _ = Command::new("kill")
        .args([format!("-{signal}"), pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

#[cfg(unix)]
fn reap_tmux_socket(socket: &str) {
    if socket.is_empty() {
        return;
    }
    let _ = Command::new("tmux")
        .args(["-L", socket, "kill-server"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

#[cfg(unix)]
#[derive(Default)]
struct RepoInitRunDiagnostics {
    child_pid: Option<i32>,
    child_alive_after_wait: Option<bool>,
    child_last_status: Option<String>,
    cli_log: Option<PathBuf>,
    env: Vec<(String, String)>,
}

#[cfg(unix)]
struct RepoInitLogArtifacts<'a> {
    prompt_log: &'a Path,
    tmux_log: &'a Path,
    tmux_agent_log: &'a Path,
    mock_log: &'a Path,
}

#[cfg(unix)]
fn write_e2e_log(
    log_path: &Path,
    args: &[String],
    terminal: &str,
    diagnostics: &RepoInitRunDiagnostics,
    artifacts: &RepoInitLogArtifacts<'_>,
) {
    let mut content = format!("args: {args:?}\n");
    content.push_str("\nchild:\n");
    match diagnostics.child_pid {
        Some(pid) => content.push_str(&format!("pid: {pid}\n")),
        None => content.push_str("pid: unavailable\n"),
    }
    match diagnostics.child_alive_after_wait {
        Some(alive) => content.push_str(&format!("alive_after_wait: {alive}\n")),
        None => content.push_str("alive_after_wait: unavailable\n"),
    }
    match &diagnostics.child_last_status {
        Some(status) => content.push_str(&format!("last_status: {status}\n")),
        None => content.push_str("last_status: unavailable\n"),
    }
    if let Some(path) = &diagnostics.cli_log {
        match std::fs::metadata(path) {
            Ok(metadata) => content.push_str(&format!(
                "cli_log: {} exists=true bytes={}\n",
                path.display(),
                metadata.len()
            )),
            Err(err) => content.push_str(&format!(
                "cli_log: {} exists=false error={err}\n",
                path.display()
            )),
        }
    } else {
        content.push_str("cli_log: unavailable\n");
    }

    if !diagnostics.env.is_empty() {
        content.push_str("\nchild_env:\n");
        for (key, value) in &diagnostics.env {
            content.push_str(&format!("{key}={value:?}\n"));
        }
    }

    content.push_str(&format!("\nterminal:\n{terminal}\n"));
    for path in [
        diagnostics.cli_log.as_deref(),
        Some(artifacts.prompt_log),
        Some(artifacts.tmux_log),
        Some(artifacts.tmux_agent_log),
        Some(artifacts.mock_log),
    ]
    .into_iter()
    .flatten()
    {
        content.push_str(&format!("\n===== {} =====\n", path.display()));
        match std::fs::read_to_string(path) {
            Ok(text) => content.push_str(&text),
            Err(err) => content.push_str(&format!("unavailable: {err}\n")),
        }
    }
    std::fs::write(log_path, content).expect("write e2e log");
}

#[cfg(unix)]
fn panic_with_log(test_name: &str, log_path: &Path, message: &str) -> ! {
    let size = std::fs::metadata(log_path).map(|metadata| metadata.len()).unwrap_or(0);
    panic!(
        "{test_name} failed: {message}; log={} ({size} bytes)",
        log_path.display()
    );
}

#[cfg(unix)]
fn persistent_log_dir(test_name: &str) -> PathBuf {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock before epoch")
        .as_nanos();
    let path = workspace_root()
        .join("target")
        .join("test-logs")
        .join(format!("{test_name}-{}-{timestamp}", std::process::id()));
    std::fs::create_dir_all(&path).expect("create persistent test log dir");
    path
}

/// Verifies `ah repo init --dry-run` loads the repo-init workflow from ah-lib
/// and renders the dynamic prompt fragments selected by CLI options.
///
/// @tag cli
/// @tag repo-init
#[test]
fn repo_init_dry_run_uses_ah_lib_prompt_fragments() {
    let home = TempDir::new().expect("temp AH_HOME");
    let repo = TempDir::new().expect("temp repo");
    std::fs::write(
        repo.path().join("Cargo.toml"),
        "[package]\nname = \"demo\"\n",
    )
    .expect("write Cargo.toml");
    let ah_lib = write_ah_lib(
        "\
desc={{PROJECT_DESCRIPTION}}
repo={{REPO_PATH}}
vcs={{VCS}}
devenv={{DEVENV}}
deps={{DEPS}}
runner={{TASK_RUNNER}}
devcontainer={{DEVCONTAINER}}
direnv={{DIRENV}}
build={{DETECTED_BUILD_COMMAND}}
",
    );

    let args = vec![
        "--ah-lib".to_string(),
        ah_lib.path().to_string_lossy().into_owned(),
        "repo".to_string(),
        "init".to_string(),
        "--path".to_string(),
        repo.path().to_string_lossy().into_owned(),
        "--vcs".to_string(),
        "git".to_string(),
        "--devenv".to_string(),
        "nix".to_string(),
        "--deps".to_string(),
        "cargo".to_string(),
        "--task-runner".to_string(),
        "just".to_string(),
        "--devcontainer".to_string(),
        "yes".to_string(),
        "--direnv".to_string(),
        "auto".to_string(),
        "--dry-run".to_string(),
        "Rust command line tool".to_string(),
    ];

    assert_success_stdout_contains_all(
        run_ah(&home, "repo_init_dry_run", &args),
        &[
            "desc=Rust command line tool",
            "vcs=git",
            "devenv=nix",
            "deps=cargo",
            "runner=just",
            "devcontainer=yes",
            "direnv=auto",
            "build=cargo build",
        ],
    );
}

/// Drives `ah repo init` through the real CLI and pseudo-terminal path across
/// ACP and native third-party launch modes.
///
/// @tag cli
/// @tag repo-init
/// @tag e2e
#[cfg(unix)]
#[tokio::test]
async fn repo_init_runs_agent_session_with_mock_provider() -> anyhow::Result<()> {
    let test_name = "repo_init_runs_agent_session_with_mock_provider";
    struct MatrixCell {
        name: &'static str,
        agent_config: RepoInitAgentConfig,
        agent_arg: Option<&'static str>,
        agent_ui_style: &'static str,
        capture_only: bool,
        expect_acp_client: bool,
        expect_prompt_log: bool,
    }

    let cells = [
        MatrixCell {
            name: "codex_ah_ui_uses_acp_client",
            agent_config: RepoInitAgentConfig::CodexWithAcpCommand,
            agent_arg: None,
            agent_ui_style: "ah",
            capture_only: false,
            expect_acp_client: true,
            expect_prompt_log: true,
        },
        MatrixCell {
            name: "codex_native_ui_uses_native_agent",
            agent_config: RepoInitAgentConfig::CodexWithAcpCommand,
            agent_arg: None,
            agent_ui_style: "native",
            capture_only: true,
            expect_acp_client: false,
            expect_prompt_log: false,
        },
        MatrixCell {
            name: "explicit_acp_agent_uses_acp_client",
            agent_config: RepoInitAgentConfig::Acp,
            agent_arg: None,
            agent_ui_style: "native",
            capture_only: false,
            expect_acp_client: true,
            expect_prompt_log: true,
        },
    ];

    let mock_agent = mock_agent_binary();
    for cell in cells {
        let cell_test_name = format!("{test_name}_{}", cell.name);
        let home = TempDir::new().expect("temp AH_HOME");
        let repo = TempDir::new().expect("temp repo");
        init_git_repo(repo.path());

        let log_dir = persistent_log_dir(&cell_test_name);
        let command_log = log_dir.join(format!("{cell_test_name}.command.log"));
        let cli_log = log_dir.join(format!("{cell_test_name}.log"));
        let prompt_log = log_dir.join("mock-agent.prompt.log");
        let mock_log = log_dir.join("mock-agent.log");
        let tmux_log = log_dir.join("fake-tmux.log");
        let tmux_agent_log = log_dir.join("fake-tmux-agent.log");
        let tmux_state = home.path().join("fake-tmux-state");
        let tmux_socket = repo_init_tmux_socket_name(&cell_test_name);
        let _cleanup_guard = RepoInitCleanupGuard::new(tmux_state.clone(), tmux_socket.clone());
        let fake_bin = home.path().join("bin");
        write_fake_tmux(&fake_bin);
        let log_artifacts = RepoInitLogArtifacts {
            prompt_log: &prompt_log,
            tmux_log: &tmux_log,
            tmux_agent_log: &tmux_agent_log,
            mock_log: &mock_log,
        };
        let child_env = vec![
            (
                "AH_HOME".to_string(),
                home.path().to_string_lossy().into_owned(),
            ),
            (
                "AH_DAEMON_DB_PATH".to_string(),
                home.path().join("daemon.sqlite").to_string_lossy().into_owned(),
            ),
            (
                "AH_LOG_FILE".to_string(),
                cli_log.to_string_lossy().into_owned(),
            ),
            (
                "AH_TEST_TMUX_LOG".to_string(),
                tmux_log.to_string_lossy().into_owned(),
            ),
            (
                "AH_TEST_TMUX_AGENT_LOG".to_string(),
                tmux_agent_log.to_string_lossy().into_owned(),
            ),
            (
                "AH_TEST_TMUX_STATE_DIR".to_string(),
                tmux_state.to_string_lossy().into_owned(),
            ),
            (
                "MOCK_AGENT_PROMPT_LOG".to_string(),
                prompt_log.to_string_lossy().into_owned(),
            ),
            (
                "MOCK_AGENT_EXPECT_PROMPT_CONTAINS".to_string(),
                format!("Rust library for repo init E2E {}", cell.name),
            ),
            ("PATH".to_string(), prepend_path(&fake_bin)),
            ("TMUX_TEST_SOCKET".to_string(), tmux_socket),
            (
                "AH_TEST_TMUX_CAPTURE_ONLY".to_string(),
                (if cell.capture_only { "1" } else { "0" }).to_string(),
            ),
        ];
        let setup_diagnostics = RepoInitRunDiagnostics {
            cli_log: Some(cli_log.clone()),
            env: child_env.clone(),
            ..Default::default()
        };

        if cell.expect_prompt_log && !mock_agent.exists() {
            write_e2e_log(&command_log, &[], "", &setup_diagnostics, &log_artifacts);
            panic_with_log(
                &cell_test_name,
                &command_log,
                &format!(
                    "mock-agent binary not found at {}; set AH_MOCK_AGENT_BINARY or build `mock-agent`",
                    mock_agent.display()
                ),
            );
        }

        let config_path = home.path().join("config.toml");
        let scenario = workspace_root().join("tests/scenarios/repo/repo_init_e2e.yaml");
        write_config(
            &config_path,
            cell.agent_config,
            &mock_agent,
            &scenario,
            &mock_log,
        );

        let mut args = vec![
            "--config".to_string(),
            config_path.to_string_lossy().into_owned(),
            "repo".to_string(),
            "init".to_string(),
            "--path".to_string(),
            repo.path().to_string_lossy().into_owned(),
            "--vcs".to_string(),
            "git".to_string(),
            "--devenv".to_string(),
            "nix".to_string(),
            "--deps".to_string(),
            "cargo".to_string(),
            "--task-runner".to_string(),
            "just".to_string(),
            "--agent-ui-style".to_string(),
            cell.agent_ui_style.to_string(),
        ];
        if let Some(agent) = cell.agent_arg {
            args.extend(["--agent".to_string(), agent.to_string()]);
        }
        args.push(format!("Rust library for repo init E2E {}", cell.name));

        let ah_bin = assert_cmd::cargo::cargo_bin!("ah");
        let mut completed_run = None;
        for attempt in 1..=REPO_INIT_AGENT_LAUNCH_ATTEMPTS {
            let program = tui_testing::TestedTerminalProgram::new(ah_bin.to_string_lossy())
                .args(args.clone())
                .width(120)
                .height(40)
                .envs(child_env.clone());
            let mut runner = program.spawn().await?;
            let child_pid = runner.child_pid();
            let outcome = wait_for_runner_exit(
                &mut runner,
                REPO_INIT_AGENT_LAUNCH_TIMEOUT,
                &[&cli_log, &tmux_log, &tmux_agent_log, &prompt_log, &mock_log],
            )
            .await?;
            let diagnostics = RepoInitRunDiagnostics {
                child_pid: Some(child_pid),
                child_alive_after_wait: Some(outcome.child_alive),
                child_last_status: runner.child_last_status().map(ToOwned::to_owned),
                cli_log: Some(cli_log.clone()),
                env: child_env.clone(),
            };

            if outcome.stalled && attempt < REPO_INIT_AGENT_LAUNCH_ATTEMPTS {
                terminate_process_tree(child_pid);
                continue;
            }
            if outcome.child_alive {
                terminate_process_tree(child_pid);
            }
            completed_run = Some((outcome.terminal, diagnostics));
            break;
        }
        let (terminal, run_diagnostics) =
            completed_run.context("repo-init launch attempts ended without a terminal outcome")?;
        let child_alive_after_wait = run_diagnostics.child_alive_after_wait.unwrap_or(false);
        if !child_alive_after_wait && cell.expect_prompt_log {
            let _ = wait_for_file(&prompt_log, Duration::from_secs(30)).await;
            if let Err(err) =
                wait_for_background_agent_exit(&tmux_state, Duration::from_secs(30)).await
            {
                write_e2e_log(
                    &command_log,
                    &args,
                    &terminal,
                    &run_diagnostics,
                    &log_artifacts,
                );
                panic_with_log(
                    &cell_test_name,
                    &command_log,
                    &format!("background agent did not finish: {err:#}"),
                );
            }
        }
        write_e2e_log(
            &command_log,
            &args,
            &terminal,
            &run_diagnostics,
            &log_artifacts,
        );

        if child_alive_after_wait {
            panic_with_log(
                &cell_test_name,
                &command_log,
                "command did not exit before timeout",
            );
        }

        let tmux_commands = std::fs::read_to_string(&tmux_log).unwrap_or_default();
        let pane_log = std::fs::read_to_string(&tmux_agent_log).unwrap_or_default();
        let launch_text = format!("{tmux_commands}\n{pane_log}");
        if !launch_text.contains("new-window") {
            panic_with_log(
                &cell_test_name,
                &command_log,
                "repo init did not launch an agent window",
            );
        }

        if cell.expect_acp_client {
            if !launch_text.contains("ah acp client ") {
                panic_with_log(
                    &cell_test_name,
                    &command_log,
                    "expected launch through ah acp client",
                );
            }
        } else {
            if !launch_text.contains("ah codex ") {
                panic_with_log(
                    &cell_test_name,
                    &command_log,
                    "expected launch through native ah codex command",
                );
            }
            if launch_text.contains("ah acp client ") || launch_text.contains("--acp-agent-cmd") {
                panic_with_log(
                    &cell_test_name,
                    &command_log,
                    "native launch unexpectedly used ACP client plumbing",
                );
            }
        }

        if cell.expect_prompt_log {
            let prompt = std::fs::read_to_string(&prompt_log).unwrap_or_else(|err| {
                panic_with_log(
                    &cell_test_name,
                    &command_log,
                    &format!("mock-agent prompt log missing: {err}"),
                )
            });
            for expected in [
                format!("Rust library for repo init E2E {}", cell.name),
                repo.path().to_string_lossy().into_owned(),
                "cargo build".to_string(),
                "just".to_string(),
            ] {
                if !prompt.contains(&expected) {
                    panic_with_log(
                        &cell_test_name,
                        &command_log,
                        &format!("prompt did not contain {expected:?}"),
                    );
                }
            }
        } else if prompt_log.exists() {
            panic_with_log(
                &cell_test_name,
                &command_log,
                "native capture-only cell unexpectedly reached mock-agent",
            );
        }

        if !cell.capture_only && (pane_log.contains("Error:") || pane_log.contains("panicked")) {
            panic_with_log(
                &cell_test_name,
                &command_log,
                "agent command reported an error",
            );
        }

        run_git(repo.path(), &["rev-parse", "--verify", "repo-init"]);
    }

    Ok(())
}

#[test]
fn repo_init_tmux_socket_name_is_test_scoped() {
    let socket = repo_init_tmux_socket_name("repo init/cell.name");
    assert!(
        socket.starts_with("ah-repo-init-repo-init-cell-name-"),
        "socket must be a sanitized repo-init test socket, got {socket:?}"
    );
    assert!(
        socket.ends_with(&std::process::id().to_string()),
        "socket must include the test process id, got {socket:?}"
    );
}

#[test]
fn repo_init_stalled_launch_retry_preserves_absolute_headroom() {
    let stalled_retry_budget = REPO_INIT_AGENT_IDLE_TIMEOUT
        .checked_mul(REPO_INIT_AGENT_LAUNCH_ATTEMPTS as u32)
        .expect("stalled retry budget overflow");
    assert!(
        stalled_retry_budget < REPO_INIT_AGENT_LAUNCH_TIMEOUT,
        "stalled launches must retry before consuming the absolute launch timeout"
    );
}

#[test]
fn repo_init_cleanup_leaves_a_process_with_another_start_time_running() {
    let state = TempDir::new().expect("temp fake tmux state");
    let mut child = Command::new("sleep").arg("60").spawn().expect("start a process");
    let pid = child.id() as i32;
    let start = ah_proc_contain::walk::start_time(pid).expect("the process's start time");

    // What is left of an agent whose pid now names another process, and of
    // one whose start time was not recorded.
    let mut stopped = Vec::new();
    for identity in [format!("{pid} {}", start + 1), pid.to_string()] {
        std::fs::write(state.path().join("agent-identity"), &identity).expect("write a record");
        terminate_recorded_background_agent(state.path());
        // A signalled process may take a moment to exit.
        std::thread::sleep(Duration::from_millis(200));
        if child.try_wait().expect("poll the process").is_some() {
            stopped.push(identity);
        }
    }

    let _ = child.kill();
    let _ = child.wait();
    assert!(
        stopped.is_empty(),
        "cleanup stopped process {pid}, started at {start}, for the records {stopped:?}"
    );
}

#[test]
fn repo_init_cleanup_reaps_recorded_background_agent() {
    let state = TempDir::new().expect("temp fake tmux state");
    let log_dir = persistent_log_dir("repo-init-cleanup-reaps-recorded-background-agent");
    let log_path = log_dir.join("cleanup.log");
    let descendant_pids_path = state.path().join("descendant-pids");
    let mut command = Command::new("sh");
    command
        .args([
            "-c",
            r#"
while :; do
    sleep 60 &
    printf '%s\n' "$!" >> "$AH_TEST_TMUX_STATE_DIR/descendant-pids"
    sleep 0.01
done
"#,
        ])
        .env("AH_TEST_TMUX_STATE_DIR", state.path())
        .process_group(0);
    let mut child = command.spawn().expect("spawn background agent fixture");
    let pid = child.id() as i32;
    record_background_agent(state.path(), pid);

    let spawn_deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < spawn_deadline {
        let spawned = std::fs::read_to_string(&descendant_pids_path)
            .unwrap_or_default()
            .lines()
            .count();
        if spawned >= 5 {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    terminate_recorded_background_agent(state.path());

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut exited = false;
    while Instant::now() < deadline {
        if child.try_wait().expect("poll background fixture").is_some() {
            exited = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    let descendant_pids = std::fs::read_to_string(&descendant_pids_path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.parse::<i32>().ok())
        .collect::<Vec<_>>();
    let survivors = descendant_pids
        .iter()
        .copied()
        .filter(|pid| process_is_running(*pid))
        .collect::<Vec<_>>();
    std::fs::write(
        &log_path,
        format!(
            "root_pid={pid}\nroot_exited={exited}\ndescendant_pids={descendant_pids:?}\nsurvivors={survivors:?}\n"
        ),
    )
    .expect("write cleanup regression log");

    // SAFETY: `process_group(0)` made the fixture root the leader of an
    // isolated group whose ID is `pid`; this fallback cannot target the test.
    unsafe {
        libc::kill(-pid, libc::SIGKILL);
    }
    let _ = child.wait();

    assert!(
        exited,
        "cleanup must terminate recorded fake-tmux background process {pid}; log={}",
        log_path.display()
    );
    assert!(
        descendant_pids.len() >= 5,
        "fixture must create enough descendants to exercise the spawn race; log={}",
        log_path.display()
    );
    assert!(
        survivors.is_empty(),
        "cleanup left recorded descendants running: {survivors:?}; log={}",
        log_path.display()
    );
}
