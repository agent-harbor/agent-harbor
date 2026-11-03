// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A sandboxed `ah agent start` leaves **no process behind** when it is killed
//! with `SIGKILL` mid-run or when its agent fails: the agent's sandbox dies
//! with the launcher (`Sandbox::dying_with_launcher`), including a child the
//! agent left in a session of its own.
//!
//! Spec: `specs/Task-Resource-Management.md` § "Owner death and the leak GC";
//! `specs/Sandboxing/Local-Sandboxing-on-Linux.md` (which launchers request
//! which lifecycle).
//!
//! The agent is a stand-in `claude` (`AH_CLAUDE_BINARY`), a shell script: it
//! marks `started`, leaves a `setsid` escapee that marks `escaped`, and then
//! waits — both loop only while the `keep-running` marker exists in the
//! workspace, which this test removes at the end, so whatever survives a
//! broken guarantee still ends. Everything else is real: the `ah` binary, its
//! delegated cgroup scope, the sandbox's namespaces. Shared machinery (the
//! subreaper, the survivor check, the logs) is in `owner_death_support`.

#![cfg(target_os = "linux")]

mod owner_death_support;

use owner_death_support::*;
use std::collections::HashSet;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// The stand-in agent. `$1` of the generated script decides how it ends.
fn agent_script(ending: &str) -> String {
    format!(
        "#!/bin/sh\n\
         if [ \"$1\" = \"--version\" ]; then echo '1.2.3 (Claude Code)'; exit 0; fi\n\
         touch started\n\
         (setsid sh -c 'touch escaped; while [ -e keep-running ]; do sleep 1; done' &)\n\
         {ending}\n"
    )
}

/// Keeps the agent running until the test ends it.
const WAIT: &str = "while [ -e keep-running ]; do sleep 1; done";
/// Fails once the escapee is running.
const FAIL: &str = "while [ ! -e escaped ]; do sleep 0.1; done; exit 3";

/// Removes the `keep-running` marker when the test ends, however it ends.
struct StopMarker(PathBuf);

impl Drop for StopMarker {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn spawn_agent_start(h: &mut Harness, ending: &str) -> (Child, StopMarker) {
    let bin = h.scratch.path().join("bin");
    std::fs::create_dir_all(&bin).expect("bin dir");
    let agent = bin.join("claude");
    std::fs::write(&agent, agent_script(ending)).expect("stand-in agent");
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
    let keep = ws.join("keep-running");
    std::fs::write(&keep, b"").expect("keep-running marker");
    let home = h.scratch.path().join("home");
    let log = h.log.try_clone().expect("log handle");
    let log_err = h.log.try_clone().expect("log handle");
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let child = Command::new(AH)
        .current_dir(&ws)
        .args([
            "agent",
            "start",
            "--agent",
            "claude",
            "--sandbox",
            "--non-interactive",
        ])
        .args([
            "--no-record",
            "--working-copy",
            "in-place",
            "--prompt",
            "hi",
            "--cwd",
        ])
        .arg(&ws)
        .env("HOME", &home)
        .env("AH_HOME", home.join("ah"))
        .env("PATH", path)
        .env("AH_CLAUDE_BINARY", &agent)
        .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
        .env("RUST_LOG", "warn")
        // Keep the sandbox-start orphan sweep (which ends *other* orphans of
        // this user) out of this test.
        .env("AH_LEAK_GC_ENABLED", "0")
        .env_remove("AH_TASK_MANAGER_SOCKET")
        .env_remove("AH_RECORDER_IPC_SOCKET")
        .env_remove("AH_NOTIFICATION_SOCKET")
        .env_remove("AH_BRANCH_ID")
        .env_remove("AH_BRANCH_PATH")
        .env_remove("IN_AGENT_SHELL")
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_err))
        .spawn()
        .expect("spawn ah agent start");
    (child, StopMarker(keep))
}

#[test]
fn a_sigkilled_sandboxed_agent_start_leaves_no_process_behind() {
    let mut h = Harness::new("a_sigkilled_sandboxed_agent_start_leaves_no_process_behind");
    let (mut child, stop) = spawn_agent_start(&mut h, WAIT);
    h.await_markers(&mut child, &["started", "escaped"]);
    let tree = descendants();
    h.note(format!(
        "running tree: {:?}",
        tree.iter()
            .map(|(pid, _)| format!("{pid}: {}", cmdline(*pid)))
            .collect::<Vec<_>>()
    ));
    let described: String =
        tree.iter().map(|(pid, _)| cmdline(*pid)).collect::<Vec<_>>().join("\n");
    if !described.contains("agent-harbor-sandbox-setup") || !described.contains("touch escaped") {
        h.fail(format!(
            "the agent's sandbox is not running as expected: {described}"
        ));
    }
    child.kill().expect("SIGKILL ah agent start");
    let status = child.wait().expect("reap ah");
    h.note(format!(
        "ah ended: {status}; markers: {}",
        workspace_markers(&h.ws())
    ));
    // The marker stays while the guarantee is checked: only it may end them.
    require_tree_gone(&mut h, &tree, "after SIGKILL of a sandboxed ah agent start");
    drop(stop);
}

#[test]
fn a_failing_sandboxed_agent_leaves_no_process_behind() {
    let mut h = Harness::new("a_failing_sandboxed_agent_leaves_no_process_behind");
    let (mut child, stop) = spawn_agent_start(&mut h, FAIL);
    let deadline = Instant::now() + START_BOUND;
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait ah") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            h.fail("ah agent start did not end after its agent failed");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    h.note(format!(
        "ah ended: {status}; markers: {}",
        workspace_markers(&h.ws())
    ));
    if !h.ws().join("escaped").exists() {
        h.fail("the agent's escaped child never ran; the test proves nothing");
    }
    require_tree_gone(&mut h, &HashSet::new(), "after the sandboxed agent failed");
    drop(stop);
}
