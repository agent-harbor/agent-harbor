// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A stop sent to the capture wrapper (`llm-api-proxy raw-tls-mitm-launch
//! --inherit-child-stdio`, the local launch) reaches the agent, and the agent
//! does not outlive the wrapper (`specs/LLM-Request-Capture.md` § "When
//! capture runs: the default and the opt-outs": a captured launch must look to
//! its caller like an uncaptured one, in which the agent replaces the
//! launcher). The device relay's case is in `device_relay.rs`.
//!
//! Nothing is mocked: the real wrapper binary starts a real agent, a shell
//! that traps the stop and notes it in a file. The wrapper's provider origin
//! is a TEST-NET address and its route a loopback discard port; neither is
//! dialled, as the agent sends no request.

#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus};
use std::time::{Duration, Instant};

const DEADLINE: Duration = Duration::from_secs(60);

/// An empty Node preload in `dir`: what `--node-connect-shim` names.
fn node_preload(dir: &Path) -> PathBuf {
    let path = dir.join("connect-redirect.js");
    std::fs::write(&path, "// unused: the agent is a shell\n").expect("write the preload");
    path
}

/// The wrapper running `script` as its agent, logging into `dir`.
fn wrapper(dir: &Path, script: &str) -> Child {
    Command::new(env!("CARGO_BIN_EXE_llm-api-proxy"))
        .env("HOME", dir)
        .env(ah_logging::AH_LOG_FILE_ENV, dir.join("wrapper.log"))
        .arg("raw-tls-mitm-launch")
        .args(["--origin", "192.0.2.1:443"])
        // The wrapper requires a route; the agent sends no request, so the
        // upstream (a discard port on loopback) is never dialled.
        .args(["--route", "api.anthropic.com=http://127.0.0.1:9"])
        // Redirect through a Node preload rather than the native
        // command-trace shim, which a focused build of this package does not
        // produce; the shell agent never loads either.
        .arg("--node-connect-shim")
        .arg(node_preload(dir))
        .arg("--out-dir")
        .arg(dir.join("capture"))
        .arg("--inherit-child-stdio")
        .args(["--", "sh", "-c", script])
        // Files, not pipes: an agent left behind would hold a pipe open.
        .stdout(std::fs::File::create(dir.join("wrapper.stdout")).expect("stdout file"))
        .stderr(std::fs::File::create(dir.join("wrapper.stderr")).expect("stderr file"))
        .spawn()
        .expect("start the wrapper")
}

/// A shell script that runs `on_term` on `SIGTERM`, ignores `SIGINT` and
/// `SIGHUP`, and writes its pid to `ready` once its traps are set.
fn agent_script(ready: &Path, on_term: &str) -> String {
    format!(
        "trap '{on_term}' TERM; trap '' INT HUP; echo $$ > {ready}.tmp; mv {ready}.tmp {ready}; \
         while :; do sleep 0.05; done",
        ready = ready.display(),
    )
}

/// The agent's pid, once it has written it; kills `wrapper` and fails if it
/// never does.
fn agent_pid(ready: &Path, wrapper: &mut Child, dir: &Path) -> libc::pid_t {
    let deadline = Instant::now() + DEADLINE;
    loop {
        if let Some(pid) = std::fs::read_to_string(ready).ok().and_then(|t| t.trim().parse().ok()) {
            return pid;
        }
        if Instant::now() > deadline {
            let _ = wrapper.kill();
            let _ = wrapper.wait();
            panic!(
                "the agent never started; wrapper output in {}",
                dir.display()
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The wrapper's exit status, or `None` (wrapper and agent killed) at the
/// deadline.
fn wait_with_deadline(wrapper: &mut Child, agent: libc::pid_t) -> Option<ExitStatus> {
    let deadline = Instant::now() + DEADLINE;
    loop {
        if let Some(status) = wrapper.try_wait().expect("poll the wrapper") {
            return Some(status);
        }
        if Instant::now() > deadline {
            // SAFETY: the agent this test started, by the pid it reported.
            unsafe { libc::kill(agent, libc::SIGKILL) };
            let _ = wrapper.kill();
            let _ = wrapper.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Whether `pid` is still running a few seconds after its parent went: it is
/// re-parented and reaped by then (a zombie does not count). Kills it if so,
/// so the test leaves nothing behind.
fn outlived(pid: libc::pid_t) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        // SAFETY: `kill(pid, 0)` only probes.
        let exists = unsafe { libc::kill(pid, 0) } == 0;
        let running = exists
            && (cfg!(not(target_os = "linux"))
                || std::fs::read_to_string(format!("/proc/{pid}/stat"))
                    .is_ok_and(|stat| !stat.contains(") Z ")));
        if !running {
            return false;
        }
        if Instant::now() > deadline {
            // SAFETY: as above.
            unsafe { libc::kill(pid, libc::SIGKILL) };
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn output(dir: &Path) -> String {
    ["wrapper.stdout", "wrapper.stderr", "wrapper.log"]
        .iter()
        .map(|name| {
            let path: PathBuf = dir.join(name);
            format!(
                "{name}:\n{}",
                std::fs::read_to_string(&path).unwrap_or_default()
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A `SIGTERM` sent to the wrapper's pid alone reaches the agent; the wrapper
/// waits for it and exits with its code.
#[test]
fn a_stop_sent_to_the_wrapper_reaches_the_agent_and_its_code_is_reported() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ready = dir.path().join("agent.pid");
    let stopped = dir.path().join("agent-got-sigterm");
    let script = agent_script(&ready, &format!("touch {}; exit 3", stopped.display()));
    let mut wrapper = wrapper(dir.path(), &script);
    let agent = agent_pid(&ready, &mut wrapper, dir.path());

    // SAFETY: a plain signal to the wrapper this test started.
    unsafe { libc::kill(wrapper.id() as libc::pid_t, libc::SIGTERM) };
    let status = wait_with_deadline(&mut wrapper, agent);
    let agent_left = outlived(agent);

    let out = output(dir.path());
    assert!(
        status.is_some(),
        "the wrapper did not exit after SIGTERM\n{out}"
    );
    assert!(
        stopped.exists(),
        "the agent did not receive the SIGTERM\n{out}"
    );
    assert_eq!(
        status.and_then(|status| status.code()),
        Some(3),
        "the wrapper exits with the agent's code\n{out}"
    );
    assert!(!agent_left, "the agent outlived the wrapper\n{out}");
}

/// A wrapper killed outright (`SIGKILL`, which it cannot pass on) takes the
/// agent with it.
#[test]
fn the_agent_does_not_outlive_a_wrapper_killed_outright() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ready = dir.path().join("agent.pid");
    // The agent ignores every stop: only a kill ends it.
    let mut wrapper = wrapper(dir.path(), &agent_script(&ready, ""));
    let agent = agent_pid(&ready, &mut wrapper, dir.path());

    wrapper.kill().expect("SIGKILL the wrapper");
    wrapper.wait().expect("reap the wrapper");

    assert!(
        !outlived(agent),
        "the agent outlived the wrapper\n{}",
        output(dir.path())
    );
}
