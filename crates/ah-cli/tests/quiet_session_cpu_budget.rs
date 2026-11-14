// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A quiet recorded session costs its recorder almost no CPU.
//!
//! The direct launchers (`ah claude …`) run the foreground recorder in the
//! wrapper process; `ah agent record --headless` is that recorder without a
//! terminal. On 2026-11-04 three such wrappers on a macOS fleet host each
//! held about 182% CPU while their agent used 5%: a `sample` showed the
//! recorder rescanning the whole process table in a loop and its main
//! `tokio::select!` loop spinning. A passthrough supervisor must stay near
//! idle while the agent prints nothing.
//!
//! The test records a stand-in agent that only sleeps, lets the recorder
//! settle, and measures the CPU time the recorder process itself uses over a
//! quiet window. It bounds a quiet recorder's whole cost, so it catches a
//! busy loop of any kind. It does not reproduce the two defects by itself:
//! the per-turn full process-table scan was macOS-only (on Linux the same loop
//! walked only the child's `/proc` entries, at 1% of a core here), and the
//! spinning `select!` arm needed the agent's session-file watcher to end,
//! which a stand-in agent has none of. Those are pinned where they live: the
//! process-group refresh rate in `ah-recorder` and the closed-channel arm in
//! `ah-tui`'s `recv_until_closed_tests`. Nothing is mocked: it is the real `ah` binary, the real PTY
//! and the real stand-in process; the CPU time is the kernel's account
//! (`/proc/<pid>/stat` on Linux, `ps -o time=` on macOS).
//!
//! @tag recorder
//! @tag integration

#![cfg(unix)]

use std::fs::File;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ah_test_process_tree::ProcessTree;

/// How long the recorder is left to start and settle before measuring.
const SETTLE: Duration = Duration::from_secs(3);
/// The quiet window the CPU time is measured over.
const WINDOW: Duration = Duration::from_secs(5);
/// The most CPU the recorder may use over the window, as a fraction of one
/// core. A near-idle supervisor uses a few percent at most; the defects this
/// guards against used one to two whole cores.
const BUDGET: f64 = 0.10;

struct TestLog {
    path: std::path::PathBuf,
    text: String,
}

impl TestLog {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-cli-test-logs");
        std::fs::create_dir_all(&dir).expect("create the test log directory");
        let path = dir.join(format!("{test}-{}.log", std::process::id()));
        Self {
            path,
            text: String::new(),
        }
    }

    fn line(&mut self, line: impl AsRef<str>) {
        self.text.push_str(line.as_ref());
        self.text.push('\n');
        let _ = std::fs::write(&self.path, &self.text);
    }
}

impl std::fmt::Display for TestLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        write!(f, "test log: {} ({size} bytes)", self.path.display())
    }
}

/// The CPU time (user and system) `pid` has used so far.
fn cpu_time(pid: u32) -> Duration {
    #[cfg(target_os = "linux")]
    {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).expect("read the stat");
        // The fields after the parenthesised command name; utime and stime
        // are fields 14 and 15 of the whole line (11 and 12 after it).
        let after = &stat[stat.rfind(')').expect("the command name ends") + 2..];
        let fields: Vec<&str> = after.split_whitespace().collect();
        let ticks: u64 = fields[11].parse::<u64>().unwrap() + fields[12].parse::<u64>().unwrap();
        // SAFETY: sysconf has no preconditions.
        let per_second = unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
        Duration::from_secs_f64(ticks as f64 / per_second)
    }
    #[cfg(not(target_os = "linux"))]
    {
        use ah_process_output::ReliableOutput;
        // `[[dd-]hh:]mm:ss.ss`, with hundredths on macOS.
        let output = Command::new("ps")
            .args(["-o", "time=", "-p", &pid.to_string()])
            .reliable_output()
            .expect("run ps");
        let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let mut seconds = 0.0;
        for part in text.split(['-', ':']) {
            seconds = seconds * 60.0 + part.parse::<f64>().expect("a ps time field");
        }
        Duration::from_secs_f64(seconds)
    }
}

fn tail(path: &Path) -> String {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(40)..].join("\n")
}

#[test]
fn test_a_quiet_sessions_recorder_stays_under_a_small_cpu_budget() {
    let test = "quiet_session_cpu_budget";
    let mut log = TestLog::new(test);
    let dir = tempfile::tempdir().expect("a temporary directory");
    let ah_home = dir.path().join("ah-home");
    let work = dir.path().join("work");
    std::fs::create_dir_all(&ah_home).unwrap();
    std::fs::create_dir_all(&work).unwrap();
    let recording = dir.path().join("recording.ahr");
    let stdout = dir.path().join("recorder.stdout");
    let stderr = dir.path().join("recorder.stderr");
    let recorder_log = dir.path().join("recorder.log");

    let mut tree = ProcessTree::new(test);
    let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
    command
        .args([
            "agent",
            "record",
            "--headless",
            "--session-id",
            "ses_quiet_cpu",
        ])
        .arg("--out-file")
        .arg(&recording)
        .args(["--", "sh", "-c", "sleep 60"])
        .current_dir(&work)
        .env("AH_HOME", &ah_home)
        .env("AH_LOG_FILE", &recorder_log)
        .env_remove("AH_DAEMON_DB_PATH")
        .env_remove("AH_SESSION_ID")
        .env_remove("AH_TASK_MANAGER_SOCKET")
        .env_remove("AH_CMDTRACE_SOCKET")
        .env_remove("AH_RECORDINGS_DIR")
        .stdin(Stdio::null())
        .stdout(File::create(&stdout).expect("recorder stdout"))
        .stderr(File::create(&stderr).expect("recorder stderr"));
    let recorder = tree.spawn(&mut command).expect("spawn ah agent record");
    let pid = recorder.id();

    std::thread::sleep(SETTLE);
    assert!(
        recorder.try_wait().ok().flatten().is_none(),
        "the recorder is still running after {SETTLE:?}: {log}\n--- stderr ---\n{}\n--- log ---\n{}",
        tail(&stderr),
        tail(&recorder_log)
    );
    let start = Instant::now();
    let before = cpu_time(pid);
    std::thread::sleep(WINDOW);
    let used = cpu_time(pid).saturating_sub(before);
    let elapsed = start.elapsed();
    let fraction = used.as_secs_f64() / elapsed.as_secs_f64();
    log.line(format!(
        "recorder pid {pid}: {used:?} of CPU over {elapsed:?} ({:.1}% of one core; budget {:.0}%)",
        fraction * 100.0,
        BUDGET * 100.0
    ));
    assert!(
        recorder.try_wait().ok().flatten().is_none(),
        "the recorder ran through the window: {log}"
    );
    assert!(
        fraction < BUDGET,
        "a quiet session's recorder used {:.1}% of a core, over the {:.0}% budget: {log}\n--- stderr ---\n{}\n--- log ---\n{}",
        fraction * 100.0,
        BUDGET * 100.0,
        tail(&stderr),
        tail(&recorder_log)
    );
}
