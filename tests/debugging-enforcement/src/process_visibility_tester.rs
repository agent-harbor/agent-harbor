// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Binary for testing process visibility from within sandbox.
//!
//! This program attempts to ptrace host processes, which should fail
//! due to namespace isolation even in debug mode.

// `Parser`, `fs`, `std::process`, and `error!` are only used by the unix
// implementation; the non-unix `main` just logs an `info!` skip line.
#[cfg(unix)]
use clap::Parser;
#[cfg(unix)]
use nix::sys::ptrace;
#[cfg(unix)]
use nix::unistd::Pid;
#[cfg(unix)]
use std::fs;
#[cfg(unix)]
use std::process;
#[cfg(unix)]
use tracing::error;
use tracing::info;

#[cfg(unix)]
#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
struct Args {
    /// Host PID of the marker process.
    #[arg(long)]
    host_pid: i32,
    /// Exact command line (space-joined argv) of the host marker process.
    #[arg(long)]
    marker: String,
}

/// Exit codes: 0 = the host marker is isolated (invisible, not signalable,
/// not traceable); 1 = it is reachable from here (isolation broken, or this
/// tester is running on the host, as the orchestrator's control does).
#[cfg(unix)]
fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();
    let args = Args::parse();
    let host_pid = Pid::from_raw(args.host_pid);

    let cmdline_of = |pid: &str| -> Option<String> {
        fs::read(format!("/proc/{pid}/cmdline"))
            .ok()
            .map(|c| String::from_utf8_lossy(&c).replace('\0', " ").trim().to_string())
    };
    let visible = fs::read_dir("/proc")?
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.chars().all(|c| c.is_ascii_digit()))
        .any(|pid| cmdline_of(&pid).as_deref() == Some(args.marker.as_str()));
    // Inside a PID namespace the host PID number may belong to an unrelated
    // sandbox process; only reaching the *marker* counts as a breach.
    let same_process = cmdline_of(&host_pid.to_string()).as_deref() == Some(args.marker.as_str());
    let signalable = same_process && nix::sys::signal::kill(host_pid, None).is_ok();
    let traceable = same_process && ptrace::attach(host_pid).is_ok();
    if traceable {
        let _ = nix::sys::wait::waitpid(host_pid, None);
        let _ = ptrace::detach(host_pid, None);
    }
    info!(visible, signalable, traceable, "host marker reachability");
    if visible || signalable || traceable {
        error!("host marker process {} is reachable", host_pid);
        process::exit(1);
    }
    Ok(())
}

#[cfg(not(unix))]
fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();
    info!(
        "process_visibility_tester is only supported on Unix platforms; skipping on this platform"
    );
    Ok(())
}
