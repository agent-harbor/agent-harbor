// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test orchestrator for debugging enforcement tests.
//!
//! Checks, each fail-closed (there is no "skipped" outcome; a sandbox that
//! cannot start is a failure):
//! - ptrace works **within** a sandbox (debugging is enabled by default,
//!   `specs/Sandboxing/Local-Sandboxing-on-Linux.md` §6/§19);
//! - a host process is invisible, unsignalable and untraceable from the
//!   sandbox (§4, §14). Control: the same tester run on the host must reach
//!   the marker, so an "isolated" verdict cannot come from a blind probe.
//!
//! Not covered here: denying ptrace in "normal" (non-debug) mode. That relies
//! on the seccomp policy (§19), which the `ah agent sandbox` path does not
//! install yet; asserting it would test a mechanism the product does not use.
//!
//! Helper binaries are resolved as siblings of this orchestrator (they are
//! built into the same `<target>/debug`); `sleep` is resolved through `PATH`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use tracing::{error, info};

fn sibling(name: &str) -> anyhow::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let path = exe.parent().map(|d| d.join(name)).unwrap_or_else(|| PathBuf::from(name));
    anyhow::ensure!(
        path.is_file(),
        "required helper binary missing: {}",
        path.display()
    );
    Ok(path)
}

fn sbx(helper: &Path, argv: &[&str]) -> Command {
    let mut cmd = Command::new(helper);
    cmd.arg("--").args(argv).stdin(Stdio::null());
    cmd
}

/// ptrace inside one sandbox: a sandboxed tracer attaches to its sandboxed
/// sibling. Must succeed (exit 0).
fn ptrace_within_sandbox(helper: &Path, ptrace_tester: &Path) -> anyhow::Result<()> {
    // `exec` makes the tracer the parent of the tracee, which Yama
    // (`ptrace_scope=1`) requires; the sleeper dies with the PID namespace.
    let script = format!(
        "sleep 30 & exec {} --target-pid $!",
        ptrace_tester.display()
    );
    let status = sbx(helper, &["sh", "-c", &script]).status()?;
    anyhow::ensure!(status.success(), "in-sandbox ptrace failed: {status}");
    Ok(())
}

/// A host marker process is unreachable from a sandbox; the host control run
/// reaches it.
fn host_process_isolation(helper: &Path, tester: &Path) -> anyhow::Result<()> {
    let tag = format!("3600.{}", std::process::id());
    let mut marker = Command::new("sleep").arg(&tag).stdin(Stdio::null()).spawn()?;
    let marker_cmdline = format!("sleep {tag}");
    let pid = marker.id().to_string();
    let args = [
        "--host-pid",
        pid.as_str(),
        "--marker",
        marker_cmdline.as_str(),
    ];
    let tester_s = tester.to_string_lossy().to_string();
    let mut argv = vec![tester_s.as_str()];
    argv.extend(args);
    let sandboxed = sbx(helper, &argv).status();
    let control = Command::new(tester).args(args).status();
    let alive = marker.try_wait()?.is_none();
    let _ = marker.kill();
    let _ = marker.wait();
    let sandboxed = sandboxed?;
    let control = control?;
    anyhow::ensure!(
        control.code() == Some(1),
        "control: tester on the host did not reach the marker ({control}); the check would be vacuous"
    );
    anyhow::ensure!(
        sandboxed.success(),
        "host marker reachable from the sandbox: {sandboxed}"
    );
    anyhow::ensure!(alive, "host marker died while the sandbox ran");
    Ok(())
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();
    let helper = sibling("sbx-helper")?;
    let ptrace_tester = sibling("ptrace_tester")?;
    let visibility_tester = sibling("process_visibility_tester")?;
    info!(helper = %helper.display(), "starting debugging enforcement tests");

    let results = [
        (
            "ptrace_within_sandbox",
            ptrace_within_sandbox(&helper, &ptrace_tester),
        ),
        (
            "host_process_isolation",
            host_process_isolation(&helper, &visibility_tester),
        ),
    ];
    let mut failed = 0;
    for (name, result) in &results {
        match result {
            Ok(()) => info!(test = name, "PASS"),
            Err(e) => {
                error!(test = name, error = %e, "FAIL");
                failed += 1;
            }
        }
    }
    if failed > 0 {
        std::process::exit(1);
    }
    info!("all debugging enforcement tests passed");
    Ok(())
}
