// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Idle recorded sessions cost the same each however many run side by side.
//!
//! On 2026-11-06 39 idle `ah` wrappers on one macOS host used 1129% CPU, most
//! of it in the kernel: every wrapper scanned the whole process table on a
//! timer, and the table holds every other wrapper's processes, so the cost of
//! each grew with the number of sessions (quadratic in total). One idle
//! session cannot show that. This test runs N = 1, 10 and 30 headless
//! recorders (`ah agent record --headless`, the recorder the direct launchers
//! run) around a sleeping stand-in agent, measures each recorder's CPU over a
//! quiet window, and requires both a small per-session cost and that the
//! per-session cost at N = 30 stays near the cost at N = 1.
//!
//! Nothing is mocked: the real `ah` binary, real PTYs and stand-in processes;
//! CPU time is the kernel's account (`/proc/<pid>/stat` on Linux, `ps -o
//! time=` on macOS).
//!
//! @tag recorder
//! @tag integration

#![cfg(unix)]

use std::fs::File;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ah_test_process_tree::ProcessTree;

/// The session counts measured.
const COUNTS: [usize; 3] = [1, 10, 30];
/// The longest the recorders are given to finish starting up. Starting costs
/// about a second of CPU each, so a crowd of them takes a while on a busy host.
const SETTLE_LIMIT: Duration = Duration::from_secs(90);
/// A recorder that used less CPU than this over a second has finished starting.
const SETTLED_CPU_PER_SECOND: Duration = Duration::from_millis(60);
/// The quiet window the CPU time is measured over.
const WINDOW: Duration = Duration::from_secs(8);
/// The most CPU any one idle recorder may use, as a fraction of one core.
const PER_SESSION_BUDGET: f64 = 0.10;
/// How much the mean per-session CPU may grow from N = 1 to N = 30, in
/// fractions of a core. A scan of the process table costs tens of percent per
/// session at that scale; scheduling noise stays well below this.
const GROWTH_BUDGET: f64 = 0.03;

/// The CPU time (user and system) `pid` has used so far.
fn cpu_time(pid: u32) -> Duration {
    #[cfg(target_os = "linux")]
    {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).expect("read the stat");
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

/// Runs `count` idle recorders and returns each one's CPU over the window, as
/// a fraction of one core.
fn measure(count: usize) -> Vec<f64> {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let mut tree = ProcessTree::new(&format!("idle_sessions_cpu_scaling_{count}"));
    let mut pids: Vec<u32> = Vec::new();
    for index in 0..count {
        let home = dir.path().join(format!("home-{index}"));
        let work = dir.path().join(format!("work-{index}"));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
        command
            .args(["agent", "record", "--headless", "--session-id"])
            .arg(format!("ses_idle_scale_{count}_{index}"))
            .arg("--out-file")
            .arg(dir.path().join(format!("recording-{index}.ahr")))
            .args(["--", "sh", "-c", "sleep 120"])
            .current_dir(&work)
            .env("AH_HOME", &home)
            .env(
                "AH_LOG_FILE",
                dir.path().join(format!("recorder-{index}.log")),
            )
            .env_remove("AH_DAEMON_DB_PATH")
            .env_remove("AH_SESSION_ID")
            .env_remove("AH_TASK_MANAGER_SOCKET")
            .env_remove("AH_CMDTRACE_SOCKET")
            .env_remove("AH_RECORDINGS_DIR")
            .stdin(Stdio::null())
            .stdout(File::create(dir.path().join(format!("recorder-{index}.out"))).unwrap())
            .stderr(File::create(dir.path().join(format!("recorder-{index}.err"))).unwrap());
        pids.push(tree.spawn(&mut command).expect("spawn ah agent record").id());
    }

    let settle_start = Instant::now();
    loop {
        let before: Vec<Duration> = pids.iter().map(|pid| cpu_time(*pid)).collect();
        std::thread::sleep(Duration::from_secs(1));
        let busy = pids
            .iter()
            .zip(&before)
            .filter(|(pid, b)| cpu_time(**pid).saturating_sub(**b) > SETTLED_CPU_PER_SECOND)
            .count();
        if busy == 0 || settle_start.elapsed() > SETTLE_LIMIT {
            break;
        }
    }
    for (index, pid) in pids.iter().enumerate() {
        // SAFETY: signal 0 only probes for the process.
        let alive = unsafe { libc::kill(*pid as libc::pid_t, 0) } == 0;
        assert!(
            alive,
            "recorder {index} of {count} exited during settling; see {}",
            dir.path().join(format!("recorder-{index}.err")).display()
        );
    }
    let start = Instant::now();
    let before: Vec<Duration> = pids.iter().map(|pid| cpu_time(*pid)).collect();
    std::thread::sleep(WINDOW);
    let after: Vec<Duration> = pids.iter().map(|pid| cpu_time(*pid)).collect();
    let elapsed = start.elapsed().as_secs_f64();
    let fractions = before
        .iter()
        .zip(&after)
        .map(|(b, a)| a.saturating_sub(*b).as_secs_f64() / elapsed)
        .collect();
    // Dropping `tree` kills every recorder and stand-in agent.
    drop(tree);
    fractions
}

#[test]
fn test_idle_sessions_cost_the_same_however_many_run_together() {
    let log_path = std::env::temp_dir().join(format!(
        "idle-sessions-cpu-scaling-{}.log",
        std::process::id()
    ));
    let mut log = String::new();
    let mut means = Vec::new();
    for count in COUNTS {
        let fractions = measure(count);
        let mean = fractions.iter().sum::<f64>() / fractions.len() as f64;
        let worst = fractions.iter().cloned().fold(0.0, f64::max);
        log.push_str(&format!(
            "N={count}: mean {:.1}% worst {:.1}% of one core per recorder\n",
            mean * 100.0,
            worst * 100.0
        ));
        let _ = std::fs::write(&log_path, &log);
        assert!(
            worst < PER_SESSION_BUDGET,
            "with {count} idle sessions one recorder used {:.1}% of a core (budget {:.0}%)\n{log}",
            worst * 100.0,
            PER_SESSION_BUDGET * 100.0
        );
        means.push(mean);
    }
    let growth = means[means.len() - 1] - means[0];
    assert!(
        growth < GROWTH_BUDGET,
        "per-session CPU grew from {:.1}% (N=1) to {:.1}% (N=30): each idle session now pays for the others\n{log}",
        means[0] * 100.0,
        means[means.len() - 1] * 100.0
    );
}
