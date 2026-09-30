// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Binary for testing ptrace functionality in sandbox debugging mode.
//!
//! This program attempts to use ptrace to attach to a target process.
//! In debug mode, this should succeed. In normal mode, it should fail with EPERM.

// `clap::Parser`, `std::process`, and `error!` are only used by the unix
// implementation below; the non-unix `main` just logs an `info!` skip
// line.
#[cfg(unix)]
use clap::Parser;
#[cfg(unix)]
use nix::sys::ptrace;
#[cfg(unix)]
use nix::unistd::Pid;
#[cfg(unix)]
use std::process;
#[cfg(unix)]
use tracing::error;
use tracing::info;

#[cfg(unix)]
#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
struct Args {
    /// Target PID to attach to
    #[arg(short, long)]
    target_pid: i32,
}

#[cfg(unix)]
fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();

    let args = Args::parse();
    let target_pid = Pid::from_raw(args.target_pid);

    info!("Attempting to ptrace attach to PID {}", target_pid);
    info!("Current process PID: {}", std::process::id());

    match ptrace::attach(target_pid) {
        Ok(()) => {
            // PTRACE_ATTACH only queues a SIGSTOP; the attach is complete once
            // the tracee reports the stop. Waiting for it proves we really are
            // its tracer (a bare attach result is not enough evidence).
            match nix::sys::wait::waitpid(target_pid, None) {
                Ok(nix::sys::wait::WaitStatus::Stopped(_, _)) => {
                    info!("Attached to process {} and observed its stop", target_pid);
                }
                other => {
                    error!(
                        "Attached to {} but did not observe a stop: {:?}",
                        target_pid, other
                    );
                    process::exit(1);
                }
            }
            if let Err(e) = ptrace::detach(target_pid, None) {
                error!("Failed to detach from process: {}", e);
                process::exit(1);
            }
            info!("Successfully detached from process {}", target_pid);
            Ok(())
        }
        Err(nix::errno::Errno::EPERM) => {
            error!("ptrace attach to {} denied (EPERM)", target_pid);
            process::exit(2);
        }
        Err(e) => {
            error!("ptrace attach to {} failed: {}", target_pid, e);
            process::exit(1);
        }
    }
}

#[cfg(not(unix))]
fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();
    info!("ptrace_tester is only supported on Unix platforms; skipping on this platform");
    Ok(())
}
