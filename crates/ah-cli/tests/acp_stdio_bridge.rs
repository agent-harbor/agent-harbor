// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah agent start --acp-stdio` hands the ACP agent's stdio to its caller
//! (`specs/Manager-Agent.md` § "The long-lived ACP agent host", "Start"):
//! what the caller writes reaches the agent's stdin, what the agent writes
//! is all the caller reads on stdout, and the launch ends with the agent.
//! The two hops are checked separately: `ah tui acp-client --stdio-bridge`,
//! and `ah agent start --acp-stdio` with request capture on, as the
//! Manager's long-lived host launches it.
//!
//! The agent is a stand-in, a shell script that answers `--version` and
//! otherwise echoes its stdin (`cat`). A real ACP agent would need a
//! provider; an echo is what shows that the bytes pass through unchanged
//! and that nothing else (a banner, a log line) is written to the stream.
//! Everything else is real: the `ah` binary, and for the captured launch
//! the workspace's `llm-api-proxy` and command-trace shim, which the helper
//! pre-build of `just test-rust-package ah-cli` provides.

#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use ah_process_output::ReliableOutput;

/// The line the caller sends, as an ACP client would.
const INITIALIZE: &str =
    r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}}"#;

/// The stand-in ACP agent in `dir`.
fn echo_agent(dir: &Path) -> PathBuf {
    let program = dir.join("acp-echo");
    std::fs::write(
        &program,
        "#!/bin/sh\ncase \"$1\" in --version) echo 'acp-echo 1.0.0'; exit 0;; esac\nexec cat\n",
    )
    .expect("write the stand-in");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))
            .expect("make it executable");
    }
    program
}

/// `ah` with nothing of the caller's Agent Harbor, provider or proxy setup.
fn isolated_ah(dir: &Path) -> Command {
    let home = dir.join("home");
    std::fs::create_dir_all(&home).expect("home");
    let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
    for (name, _) in std::env::vars_os() {
        let Some(name) = name.to_str() else {
            continue;
        };
        if ["AH_", "_AH_", "ANTHROPIC_", "CLAUDE"]
            .iter()
            .any(|prefix| name.starts_with(prefix))
            || name.to_ascii_lowercase().ends_with("_proxy")
            || name == "LLM_API_PROXY"
            || name == "IN_AGENT_SHELL"
            || name == "TMUX"
        {
            command.env_remove(name);
        }
    }
    command
        .env("HOME", &home)
        .env("_AH_TEST_HOME", &home)
        .env("AH_HOME", home.join("ah"))
        .env("AH_LEAK_GC_ENABLED", "0")
        .env("AH_LOG_FILE", dir.join("ah.log"))
        .env("RUST_LOG", "warn")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(std::fs::File::create(dir.join("ah.stderr")).expect("stderr file"));
    command
}

/// Send one line, read the first line back, then close stdin and wait for
/// the launch to end; fails with `ah`'s stderr when anything goes wrong.
fn round_trip(dir: &Path, mut child: Child) -> (String, std::process::ExitStatus) {
    let mut stdin = child.stdin.take().expect("stdin");
    let stdout = child.stdout.take().expect("stdout");
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let read = BufReader::new(stdout).read_line(&mut line).map(|_| line);
        let _ = tx.send(read);
    });
    writeln!(stdin, "{INITIALIZE}").expect("write to the launch");
    stdin.flush().expect("flush");
    let echoed = match rx.recv_timeout(Duration::from_secs(120)) {
        Ok(read) => read.expect("read the launch's stdout"),
        Err(_) => {
            let _ = child.kill();
            panic!("no line came back: {}", stderr_of(dir));
        }
    };
    drop(stdin);
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait") {
            break status;
        }
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            panic!("the launch outlived its agent's stdin: {}", stderr_of(dir));
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    (echoed.trim_end().to_string(), status)
}

fn stderr_of(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("ah.stderr")).unwrap_or_default()
}

/// The bridge hop: the agent's stdio is the client's, and the client ends
/// when the agent does.
#[test]
fn the_acp_client_bridge_hands_the_agent_its_stdio() {
    let dir = tempfile::tempdir().expect("tempdir");
    let agent = echo_agent(dir.path());
    let child = isolated_ah(dir.path())
        .args(["tui", "acp-client", "--stdio-bridge", "--acp-agent-cmd"])
        .arg(&agent)
        .spawn()
        .expect("start ah tui acp-client");
    let (echoed, status) = round_trip(dir.path(), child);
    assert_eq!(echoed, INITIALIZE, "{}", stderr_of(dir.path()));
    assert!(status.success(), "{status}: {}", stderr_of(dir.path()));
}

/// The bridge reports an agent that fails.
#[test]
fn the_acp_client_bridge_fails_with_its_agent() {
    let dir = tempfile::tempdir().expect("tempdir");
    let status = isolated_ah(dir.path())
        .args([
            "tui",
            "acp-client",
            "--stdio-bridge",
            "--acp-agent-cmd",
            "false",
        ])
        .stdin(Stdio::null())
        .status()
        .expect("run ah tui acp-client");
    assert!(!status.success(), "{}", stderr_of(dir.path()));
}

/// The whole launch, captured, as the Manager's long-lived host makes it:
/// the caller's line reaches the agent and the agent's line is the first
/// the caller reads, so nothing else is written to the stream.
#[test]
fn agent_start_acp_stdio_hands_the_caller_the_agents_stdio() {
    let ah = PathBuf::from(env!("CARGO_BIN_EXE_ah"));
    let proxy = ah.with_file_name("llm-api-proxy");
    assert!(
        proxy.is_file(),
        "no llm-api-proxy next to {}: run the test through `just test-rust-package ah-cli`",
        ah.display()
    );
    let bin_dir = proxy.parent().expect("the proxy's directory").to_path_buf();
    let shim = [bin_dir.clone(), bin_dir.join("deps")]
        .iter()
        .find_map(|candidate| ah_command_trace_proto::shim_artifact::find_in_dir(candidate))
        .expect("the command-trace shim beside ah");

    let dir = tempfile::tempdir().expect("tempdir");
    let agent = echo_agent(dir.path());
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).expect("workspace");
    let status = Command::new("git").args(["init", "-q"]).current_dir(&ws).status().expect("git");
    assert!(status.success());
    let child = isolated_ah(dir.path())
        .current_dir(&ws)
        .args([
            "agent",
            "start",
            "--no-sandbox",
            "--agent",
            "acp",
            "--acp-stdio",
            "--non-interactive",
            "--working-copy",
            "in-place",
            "--acp-agent-cmd",
        ])
        .arg(&agent)
        .arg("--cwd")
        .arg(&ws)
        .env("AH_REQUEST_CAPTURE", "1")
        .env(
            "AH_REQUEST_CAPTURE_ROUTES",
            "api.anthropic.com=http://127.0.0.1:9",
        )
        .env("AH_REQUEST_CAPTURE_ORIGINS", "127.0.0.1:443")
        .env("AH_REQUEST_CAPTURE_OUT_DIR", dir.path().join("capture"))
        .env("AH_LLM_API_PROXY_BIN", &proxy)
        .env("AH_CMDTRACE_SHIM_PATH", &shim)
        .spawn()
        .expect("start ah agent start");
    let (echoed, status) = round_trip(dir.path(), child);
    assert_eq!(echoed, INITIALIZE, "{}", stderr_of(dir.path()));
    assert!(status.success(), "{status}: {}", stderr_of(dir.path()));
}

/// Whether `ah sandbox` can run here (it needs user namespaces and a
/// delegated cgroup), probed with the real tool in a scratch directory.
fn local_sandbox_available(dir: &Path) -> Result<(), String> {
    let scratch = dir.join("probe");
    std::fs::create_dir_all(&scratch).map_err(|error| format!("scratch: {error}"))?;
    let output = isolated_ah(dir)
        .args(["sandbox", "--", "true"])
        .current_dir(&scratch)
        .env("AH_CACHE_HOME", scratch.join("cache"))
        .env("XDG_CACHE_HOME", scratch.join("cache"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .reliable_output()
        .map_err(|error| format!("`ah sandbox` cannot be run: {error}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&output.stderr)
            .lines()
            .last()
            .unwrap_or_default()
            .to_string())
    }
}

/// `--acp-stdio` in the local sandbox (`--sandbox`, type `local`): the
/// launch re-runs itself inside the sandbox, and the caller's pipes must
/// still be the agent's stdio there (`specs/CLI/server.md`, "ACP stdio",
/// which refuses only a devcontainer or VM sandbox). Review finding on
/// Inbox-Prioritization M15: this was unverified.
#[test]
fn agent_start_acp_stdio_keeps_the_callers_stdio_in_the_local_sandbox() -> anyhow::Result<()> {
    let dir = tempfile::tempdir().expect("tempdir");
    if let Err(reason) = local_sandbox_available(dir.path()) {
        let reason = format!(
            "the local sandbox cannot start on this host ({reason}). Runs on a Linux host with \
             unprivileged user namespaces and a delegated cgroup."
        );
        ci_skip_tracker::skip!(reason.as_str());
    }
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).expect("workspace");
    let status = Command::new("git").args(["init", "-q"]).current_dir(&ws).status().expect("git");
    assert!(status.success());
    // The echo agent, recording its parent's PID in the workspace (the one
    // directory a sandboxed agent writes). Its parent is the bridge, which
    // the local sandbox runs as the init (PID 1) of its own PID namespace:
    // what shows the round trip below crossed the sandbox, and the case the
    // bridge must start no group watchdog in (`specs/ACP.md` § Adapter
    // Process Lifetime, "The ACP stdio bridge").
    let parent_pid = ws.join("agent-parent-pid");
    let agent = dir.path().join("acp-echo-ns");
    std::fs::write(
        &agent,
        format!(
            "#!/bin/sh\ncase \"$1\" in --version) echo 'acp-echo 1.0.0'; exit 0;; esac\n\
             echo \"$PPID\" > '{}'\nexec cat\n",
            parent_pid.display()
        ),
    )
    .expect("write the stand-in");
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755))
            .expect("make it executable");
    }
    // From a cleared environment, as a launch outside any agent session is:
    // the bridge is then the sandbox's PID 1 (with an agent session's
    // variables something else is, and the case is not reached).
    let mut command = isolated_ah(dir.path());
    command.env_clear();
    for name in ["PATH", "USER", "LOGNAME", "XDG_RUNTIME_DIR"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    let home = dir.path().join("home");
    let child = command
        .env("HOME", &home)
        .env("_AH_TEST_HOME", &home)
        .env("AH_HOME", home.join("ah"))
        .env("AH_LEAK_GC_ENABLED", "0")
        .env("AH_LOG_FILE", dir.path().join("ah.log"))
        .current_dir(&ws)
        .args([
            "agent",
            "start",
            "--agent",
            "acp",
            "--acp-stdio",
            "--sandbox",
            "--non-interactive",
            "--working-copy",
            "in-place",
            "--acp-agent-cmd",
        ])
        .arg(&agent)
        .arg("--cwd")
        .arg(&ws)
        .env("AH_REQUEST_CAPTURE", "0")
        .spawn()
        .expect("start ah agent start");
    let (echoed, status) = round_trip(dir.path(), child);
    assert_eq!(echoed, INITIALIZE, "{}", stderr_of(dir.path()));
    assert!(status.success(), "{status}: {}", stderr_of(dir.path()));
    // Linux only: elsewhere the local sandbox has no PID namespace, and the
    // round trip is what is checked.
    if cfg!(target_os = "linux") {
        let parent = std::fs::read_to_string(&parent_pid).expect("the agent recorded its parent");
        assert_eq!(
            parent.trim(),
            "1",
            "the bridge is the sandbox's PID 1: {}",
            stderr_of(dir.path())
        );
    }
    Ok(())
}

/// `--acp-stdio` is refused for a launch it cannot serve, before anything
/// starts: with a prompt or a model (the caller sends its own prompts and
/// chooses its own models), or for an agent that is not an ACP one.
#[test]
fn agent_start_refuses_acp_stdio_with_a_prompt_or_another_agent() {
    let dir = tempfile::tempdir().expect("tempdir");
    for args in [
        &["--agent", "acp", "--acp-agent-cmd", "cat", "--prompt", "hi"][..],
        &[
            "--agent",
            "acp",
            "--acp-agent-cmd",
            "cat",
            "--model",
            "opus",
        ][..],
        &["--agent", "codex"][..],
    ] {
        let output = isolated_ah(dir.path())
            .args([
                "agent",
                "start",
                "--no-sandbox",
                "--acp-stdio",
                "--non-interactive",
            ])
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::piped())
            .reliable_output()
            .expect("run ah agent start");
        assert!(!output.status.success(), "{args:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("--acp-stdio"), "{args:?}: {stderr}");
    }
}

/// A stand-in agent that ignores the end of its input and leaves a helper in
/// its process group, as a distribution wrapper's payload does. It writes
/// "<its pid> <the helper's pid>" to `pids` once both run.
fn stubborn_agent(dir: &Path, pids: &Path) -> PathBuf {
    let program = dir.join("acp-stubborn");
    std::fs::write(
        &program,
        format!(
            "#!/bin/sh\ncase \"$1\" in --version) echo 'acp-stubborn 1.0.0'; exit 0;; esac\n\
             sleep 600 &\necho \"$$ $!\" > '{tmp}' && mv '{tmp}' '{pids}'\nexec sleep 600\n",
            tmp = pids.with_extension("tmp").display(),
            pids = pids.display(),
        ),
    )
    .expect("write the stand-in");
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))
            .expect("make it executable");
    }
    program
}

/// Whether `pid` is a live process: it exists and, on Linux, is not a zombie
/// waiting for a parent to reap it.
fn alive(pid: libc::pid_t) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    if unsafe { libc::kill(pid, 0) } != 0 {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        let state = stat.rsplit_once(')').and_then(|(_, rest)| rest.split_whitespace().next());
        if state == Some("Z") {
            return false;
        }
    }
    true
}

/// Whether a group watchdog runs in process group `group`. Linux reads
/// `/proc`; elsewhere there is no portable listing, so the caller waits.
#[cfg(target_os = "linux")]
fn group_has_watchdog(group: libc::pid_t) -> bool {
    let argument = ah_agents::agent_process_group::watchdog::ARGUMENT.as_bytes();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return false;
    };
    entries.flatten().any(|entry| {
        let path = entry.path();
        let cmdline = std::fs::read(path.join("cmdline")).unwrap_or_default();
        if !cmdline.split(|byte| *byte == 0).any(|word| word == argument) {
            return false;
        }
        let stat = std::fs::read_to_string(path.join("stat")).unwrap_or_default();
        // Fields after the command's closing parenthesis: state, ppid, pgrp.
        let pgrp = stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().nth(2))
            .and_then(|field| field.parse::<libc::pid_t>().ok());
        pgrp == Some(group)
    })
}

/// The bridge's caller may stop it with `SIGKILL` (`specs/ACP.md` § "Adapter
/// Process Lifetime", "The ACP stdio bridge"), which runs no code in it. The
/// agent's group watchdog then ends the agent, which ignores the end of its
/// input, and the helper it left in its group, within the specified 4 s
/// (20 s are allowed here for a loaded host).
#[test]
fn a_killed_bridge_leaves_no_agent_or_helper_behind() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pids = dir.path().join("pids");
    let agent = stubborn_agent(dir.path(), &pids);
    let mut child = isolated_ah(dir.path())
        .args(["tui", "acp-client", "--stdio-bridge", "--acp-agent-cmd"])
        .arg(&agent)
        .spawn()
        .expect("start ah tui acp-client");

    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    let (agent_pid, helper_pid) = loop {
        if let Ok(text) = std::fs::read_to_string(&pids) {
            let mut fields = text.split_whitespace().map(|field| field.parse::<libc::pid_t>());
            if let (Some(Ok(agent)), Some(Ok(helper))) = (fields.next(), fields.next()) {
                break (agent, helper);
            }
        }
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            panic!("the stand-in never started: {}", stderr_of(dir.path()));
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    // The processes this test started, killed if the bridge leaks them so a
    // failed run leaves nothing behind either.
    let reap = |pids: &[libc::pid_t]| {
        for pid in pids {
            // SAFETY: a signal to a process this test started.
            unsafe { libc::kill(*pid, libc::SIGKILL) };
        }
    };
    // Anti-vacuity: both run before the kill.
    assert!(
        alive(agent_pid) && alive(helper_pid),
        "the stand-in and its helper run"
    );

    // Wait for the watchdog to join the agent's group: a kill before that
    // falls in the start-up window the spec allows, not what is tested here.
    #[cfg(target_os = "linux")]
    {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while !group_has_watchdog(agent_pid) {
            if std::time::Instant::now() > deadline {
                let _ = child.kill();
                reap(&[agent_pid, helper_pid]);
                panic!(
                    "no group watchdog joined the agent's group {agent_pid}: {}",
                    stderr_of(dir.path())
                );
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    #[cfg(not(target_os = "linux"))]
    std::thread::sleep(Duration::from_secs(2));

    child.kill().expect("SIGKILL the bridge");
    let _ = child.wait();

    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while alive(agent_pid) || alive(helper_pid) {
        if std::time::Instant::now() > deadline {
            let left = [agent_pid, helper_pid]
                .into_iter()
                .filter(|pid| alive(*pid))
                .collect::<Vec<_>>();
            reap(&left);
            panic!(
                "still running 20 s after the bridge was killed: {left:?}: {}",
                stderr_of(dir.path())
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}
