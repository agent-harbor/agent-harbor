// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configured sandbox limits reach an `ah agent start` sandbox
//! (issue `2026-10-13-configured-sandbox-limits-never-reach-an-agent-start-sandbox.org`).
//!
//! IGNORED, AND RED WHEN RUN: today they do not. `ah agent start` sizes its
//! sandbox from host-relative defaults alone (`sandbox::host_default_resources`,
//! "`ah agent start` does not read `[sandbox]` limits from configuration yet"),
//! and a REST task's `sandbox.limits` is not passed to it either. The fix is
//! Sandbox Profiles milestone SBP-M3 (`milestones/2026-09-29-Sandbox-Profiles.milestones.org`,
//! "`ah-core` passes `--resolved-sandbox-spec` to the agent process"), which
//! owns this test: it removes the `#[ignore]`. Run it with
//! `just test-rust-package-focused ah-cli agent_start_takes_its_configured_limits -- --run-ignored only`.
//!
//! What it measures: a user configuration sets `[sandbox.limits]` `pids-max`
//! and `memory-max`; a stand-in `claude` (`AH_CLAUDE_BINARY`, a shell script)
//! reads the `pids.max` and `memory.max` of the cgroup it runs in, from inside
//! the sandbox, and writes them to the workspace. Positive control: `ah
//! config` run with the same environment reports the configured values, so a
//! red result is the launch ignoring them, not a configuration file that was
//! never read. Vacuity guard: the stand-in really ran and read a value.
//! Nothing is mocked but the agent; the `ah` binary, its delegated cgroup and
//! the sandbox are real.

#![cfg(target_os = "linux")]

mod owner_death_support;

use ah_process_output::ReliableOutput as _;
use owner_death_support::*;
use std::process::{Command, Stdio};

const PIDS_MAX: u64 = 77;
const MEMORY_MAX: &str = "333M";
const MEMORY_MAX_BYTES: u64 = 333 * 1024 * 1024;

/// The stand-in agent: the limits of the cgroup it runs in, into the workspace.
const AGENT: &str = "#!/bin/sh\n\
     if [ \"$1\" = \"--version\" ]; then echo '1.2.3 (Claude Code)'; exit 0; fi\n\
     group=$(sed -n 's/^0:://p' /proc/self/cgroup)\n\
     for f in pids.max memory.max; do\n\
       cat \"/sys/fs/cgroup$group/$f\" > \"$f.seen\" 2>\"$f.err\" || cat \"/sys/fs/cgroup/$f\" > \"$f.seen\" 2>>\"$f.err\"\n\
     done\n\
     echo \"$group\" > cgroup.seen\n\
     touch started\n";

#[test]
#[ignore = "owned by SBP-M3: ah agent start sizes its sandbox from host defaults \
            and never reads configured [sandbox] limits; the measured values are in issue \
            2026-10-13-configured-sandbox-limits-never-reach-an-agent-start-sandbox.org"]
fn agent_start_takes_its_configured_limits() {
    let mut h = Harness::new("agent_start_takes_its_configured_limits");
    let bin = h.scratch.path().join("bin");
    std::fs::create_dir_all(&bin).expect("bin dir");
    let agent = bin.join("claude");
    std::fs::write(&agent, AGENT).expect("stand-in agent");
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    let ws = h.ws();
    for args in [
        vec!["init", "-q"],
        vec![
            "-c",
            "user.name=T",
            "-c",
            "user.email=test-user",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "x",
        ],
    ] {
        let status = Command::new("git").args(&args).current_dir(&ws).status().expect("git");
        assert!(status.success(), "git {args:?}");
    }
    let home = h.scratch.path().join("home");
    let ah_home = home.join("ah");
    std::fs::create_dir_all(&ah_home).expect("AH_HOME");
    std::fs::write(
        ah_home.join("config.toml"),
        format!("[sandbox.limits]\npids-max = {PIDS_MAX}\nmemory-max = \"{MEMORY_MAX}\"\n"),
    )
    .expect("user configuration");
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let ah = |args: &[&str]| {
        let mut command = Command::new(AH);
        command
            .current_dir(&ws)
            .args(args)
            .env("HOME", &home)
            .env("AH_HOME", &ah_home)
            .env("PATH", &path)
            .env("RUST_LOG", "warn")
            .env("AH_LEAK_GC_ENABLED", "0")
            .env_remove("AH_TASK_MANAGER_SOCKET")
            .env_remove("AH_RECORDER_IPC_SOCKET")
            .env_remove("AH_NOTIFICATION_SOCKET")
            .env_remove("AH_BRANCH_ID")
            .env_remove("AH_BRANCH_PATH")
            .env_remove("IN_AGENT_SHELL")
            .stdin(Stdio::null());
        command
    };

    // The positive control: the configuration is the one `ah` reads.
    for (key, expected) in [
        ("sandbox.limits.pids-max", PIDS_MAX.to_string()),
        ("sandbox.limits.memory-max", MEMORY_MAX.to_string()),
    ] {
        let shown = ah(&["config", key]).reliable_output().expect("ah config");
        let text = String::from_utf8_lossy(&shown.stdout).trim().to_string();
        h.note(format!(
            "ah config {key}: {text:?} (stderr {:?})",
            String::from_utf8_lossy(&shown.stderr)
        ));
        if !text.contains(&expected) {
            h.fail(format!("control: ah config {key} shows {text:?}, not {expected}; the configuration was not read"));
        }
    }

    let log = h.log.try_clone().expect("log handle");
    let log_err = h.log.try_clone().expect("log handle");
    let status = ah(&[
        "agent",
        "start",
        "--agent",
        "claude",
        "--sandbox",
        "--non-interactive",
        "--no-record",
        "--working-copy",
        "in-place",
        "--prompt",
        "hi",
        "--cwd",
    ])
    .arg(&ws)
    .env("AH_CLAUDE_BINARY", &agent)
    .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
    .stdout(Stdio::from(log))
    .stderr(Stdio::from(log_err))
    .status()
    .expect("ah agent start");
    h.note(format!("ah agent start ended: {status}"));
    if !ws.join("started").exists() {
        h.fail("vacuity: the stand-in agent never ran in the sandbox");
    }
    let seen =
        |name: &str| std::fs::read_to_string(ws.join(name)).unwrap_or_default().trim().to_string();
    let (pids, memory, group) = (
        seen("pids.max.seen"),
        seen("memory.max.seen"),
        seen("cgroup.seen"),
    );
    h.note(format!(
        "inside the sandbox, cgroup {group}: pids.max {pids:?}, memory.max {memory:?}"
    ));
    if pids.is_empty() || memory.is_empty() {
        h.fail(format!(
            "vacuity: the stand-in read no limit (pids {pids:?}, memory {memory:?}; {})",
            seen("pids.max.err")
        ));
    }
    if pids != PIDS_MAX.to_string() || memory != MEMORY_MAX_BYTES.to_string() {
        h.fail(format!(
            "the sandbox did not take its configured limits: pids.max {pids} (configured {PIDS_MAX}), \
             memory.max {memory} (configured {MEMORY_MAX_BYTES})"
        ));
    }
}
