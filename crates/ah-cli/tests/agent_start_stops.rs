// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A stop sent to `ah agent start` reaches the agent through the
//! request-capture wrapper, and neither outlives a launcher killed outright
//! (`specs/LLM-Request-Capture.md` § "When capture runs: the default and the
//! opt-outs": a captured launch must look to its caller like an uncaptured
//! one, in which the agent replaces the launcher). The launch is three
//! processes, `ah` waiting for `llm-api-proxy raw-tls-mitm-launch`, which
//! waits for the agent; each runs its child as a stand-in
//! (`ah_proc_contain::forward_signals`).
//!
//! The agent is a stand-in `claude` (`AH_CLAUDE_BINARY`), a shell script
//! that answers `--version`, notes its parent and traps `SIGTERM`; mocking
//! the agent is what lets the test see the signal arrive. Everything else is
//! real: the `ah` binary, the workspace's `llm-api-proxy` and command-trace
//! shim (from the helper pre-build of `just test-rust-package ah-cli`), with
//! capture forced on and its routes and origins on loopback, which the agent
//! never dials. The launch is interactive: a non-interactive one runs the
//! agent under a stdin wrapper that swallows `SIGTERM` (issue
//! `2026-10-12-a-non-interactive-agent-launch-swallows-sigterm-in-its-stdin-wrapper`).

#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

const DEADLINE: Duration = Duration::from_secs(120);

/// The workspace's `llm-api-proxy` next to `ah`, and the command-trace shim
/// beside it. A missing one is a broken build, not a reason to skip.
fn llm_api_proxy_and_shim() -> (PathBuf, PathBuf) {
    let ah = PathBuf::from(env!("CARGO_BIN_EXE_ah"));
    let proxy = ah.with_file_name("llm-api-proxy");
    assert!(
        proxy.is_file(),
        "no llm-api-proxy next to {}: run the test through `just test-rust-package ah-cli`, \
         whose helper pre-build provides it",
        ah.display()
    );
    let dir = proxy.parent().expect("the proxy's directory");
    let shim = [dir.to_path_buf(), dir.join("deps")]
        .iter()
        .find_map(|candidate| ah_command_trace_proto::shim_artifact::find_in_dir(candidate))
        .unwrap_or_else(|| {
            panic!(
                "no command-trace shim in {}: run the test through `just test-rust-package \
                 ah-cli`, whose helper pre-build provides it",
                dir.display()
            )
        });
    (proxy, shim)
}

/// The stand-in `claude` in `dir`: it notes its parent's command and pid,
/// writes its own pid once its trap is set, and on `SIGTERM` (when
/// `on_term` traps it) notes that and exits 7.
fn stand_in_claude(dir: &Path, on_term: &str) -> PathBuf {
    let program = dir.join("claude");
    std::fs::write(
        &program,
        format!(
            "#!/bin/sh\n\
             case \"$1\" in --version) echo '2.1.272 (Claude Code)'; exit 0 ;; esac\n\
             ps -o comm= -p $PPID > {dir}/parent.comm\n\
             echo $PPID > {dir}/parent.pid\n\
             trap '{on_term}' TERM\n\
             trap '' INT HUP\n\
             echo $$ > {dir}/agent.pid.tmp; mv {dir}/agent.pid.tmp {dir}/agent.pid\n\
             while :; do sleep 0.05; done\n",
            dir = shell_words::quote(&dir.to_string_lossy()),
        ),
    )
    .expect("write the stand-in");
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    program
}

/// `ah agent start` of the stand-in in `dir`, captured.
fn agent_start(dir: &Path, claude: &Path) -> Child {
    let (proxy, shim) = llm_api_proxy_and_shim();
    let ws = dir.join("ws");
    std::fs::create_dir_all(&ws).expect("workspace");
    let status = Command::new("git").args(["init", "-q"]).current_dir(&ws).status().expect("git");
    assert!(status.success());
    let home = dir.join("home");
    std::fs::create_dir_all(&home).expect("home");
    let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
    // Nothing of the caller's Agent Harbor, provider or proxy setup applies.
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
        .current_dir(&ws)
        .args([
            "agent",
            "start",
            "--no-sandbox",
            "--agent",
            "claude",
            "--no-record",
            "--working-copy",
            "in-place",
            "--prompt",
            "hi",
            "--cwd",
        ])
        .arg(&ws)
        .env("HOME", &home)
        .env("_AH_TEST_HOME", &home)
        .env("AH_HOME", home.join("ah"))
        .env("AH_CLAUDE_BINARY", claude)
        .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
        .env("AH_LEAK_GC_ENABLED", "0")
        .env("AH_REQUEST_CAPTURE", "1")
        .env(
            "AH_REQUEST_CAPTURE_ROUTES",
            "api.anthropic.com=http://127.0.0.1:9",
        )
        .env("AH_REQUEST_CAPTURE_ORIGINS", "127.0.0.1:443")
        .env("AH_REQUEST_CAPTURE_OUT_DIR", dir.join("capture"))
        .env("AH_LLM_API_PROXY_BIN", &proxy)
        .env("AH_CMDTRACE_SHIM_PATH", &shim)
        .env("AH_LOG_FILE", dir.join("ah.log"))
        .env("RUST_LOG", "warn")
        .stdin(Stdio::null())
        // Files, not pipes: a process left behind would hold a pipe open.
        .stdout(std::fs::File::create(dir.join("ah.stdout")).expect("stdout file"))
        .stderr(std::fs::File::create(dir.join("ah.stderr")).expect("stderr file"))
        .spawn()
        .expect("start ah agent start")
}

fn output(dir: &Path) -> String {
    ["ah.stdout", "ah.stderr", "parent.comm"]
        .iter()
        .map(|name| {
            format!(
                "{name}:\n{}",
                std::fs::read_to_string(dir.join(name)).unwrap_or_default()
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A pid the stand-in wrote to `name` in `dir`; kills `ah` and fails if it
/// never does.
fn written_pid(dir: &Path, name: &str, ah: &mut Child) -> libc::pid_t {
    let deadline = Instant::now() + DEADLINE;
    loop {
        if let Some(pid) = std::fs::read_to_string(dir.join(name))
            .ok()
            .and_then(|text| text.trim().parse().ok())
        {
            return pid;
        }
        if Instant::now() > deadline {
            let _ = ah.kill();
            let _ = ah.wait();
            panic!("the agent never started\n{}", output(dir));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// `ah`'s exit status, or `None` (everything killed) at the deadline.
fn wait_with_deadline(ah: &mut Child, others: &[libc::pid_t]) -> Option<ExitStatus> {
    let deadline = Instant::now() + DEADLINE;
    loop {
        if let Some(status) = ah.try_wait().expect("poll ah") {
            return Some(status);
        }
        if Instant::now() > deadline {
            for pid in others {
                // SAFETY: a process this test started, by the pid it reported.
                unsafe { libc::kill(*pid, libc::SIGKILL) };
            }
            let _ = ah.kill();
            let _ = ah.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Whether `pid` still runs a few seconds on (a zombie does not count);
/// kills it if so, so the test leaves nothing behind.
fn outlived(pid: libc::pid_t) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        // SAFETY: `kill(pid, 0)` only probes.
        let running = unsafe { libc::kill(pid, 0) } == 0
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

/// The agent ran behind the capture wrapper: otherwise the test would prove
/// nothing about the wrapper's hop.
fn assert_behind_the_wrapper(dir: &Path) {
    let parent = std::fs::read_to_string(dir.join("parent.comm")).unwrap_or_default();
    assert!(
        parent.trim().ends_with("llm-api-proxy"),
        "the agent's parent is the capture wrapper\n{}",
        output(dir)
    );
}

/// A `SIGTERM` sent to `ah agent start`'s pid alone reaches the agent behind
/// the wrapper, once; `ah` waits for it and exits with its code.
///
/// @tag ah-cli
/// @tag integration
/// @spec specs/LLM-Request-Capture.md#when-capture-runs-the-default-and-the-opt-outs
#[test]
fn a_stop_sent_to_ah_agent_start_reaches_the_captured_agent() {
    let dir = tempfile::tempdir().expect("tempdir");
    let claude = stand_in_claude(
        dir.path(),
        &format!("echo term >> {}/terms; exit 7", dir.path().display()),
    );
    let mut ah = agent_start(dir.path(), &claude);
    let agent = written_pid(dir.path(), "agent.pid", &mut ah);
    let wrapper = written_pid(dir.path(), "parent.pid", &mut ah);
    assert_behind_the_wrapper(dir.path());

    // SAFETY: a plain signal to the launch this test started.
    unsafe { libc::kill(ah.id() as libc::pid_t, libc::SIGTERM) };
    let status = wait_with_deadline(&mut ah, &[agent, wrapper]);
    let left = [outlived(agent), outlived(wrapper)];

    let out = output(dir.path());
    let terms = std::fs::read_to_string(dir.path().join("terms")).unwrap_or_default();
    assert!(status.is_some(), "ah did not exit after SIGTERM\n{out}");
    assert_eq!(
        terms.lines().count(),
        1,
        "the agent received the SIGTERM once\n{out}"
    );
    assert_eq!(
        status.and_then(|status| status.code()),
        Some(7),
        "ah exits with the agent's code\n{out}"
    );
    assert_eq!(
        left,
        [false, false],
        "neither the agent nor the wrapper is left\n{out}"
    );
}

/// `ah agent start` killed outright (`SIGKILL`, which it cannot pass on)
/// takes the wrapper, and so the agent, with it.
///
/// @tag ah-cli
/// @tag integration
/// @spec specs/LLM-Request-Capture.md#when-capture-runs-the-default-and-the-opt-outs
#[test]
fn neither_the_wrapper_nor_the_agent_outlives_a_killed_ah_agent_start() {
    let dir = tempfile::tempdir().expect("tempdir");
    // The agent ignores every stop: only a kill ends it.
    let claude = stand_in_claude(dir.path(), "");
    let mut ah = agent_start(dir.path(), &claude);
    let agent = written_pid(dir.path(), "agent.pid", &mut ah);
    let wrapper = written_pid(dir.path(), "parent.pid", &mut ah);
    assert_behind_the_wrapper(dir.path());

    ah.kill().expect("SIGKILL ah");
    ah.wait().expect("reap ah");

    let out = output(dir.path());
    assert_eq!(
        [outlived(wrapper), outlived(agent)],
        [false, false],
        "neither the wrapper nor the agent outlived ah\n{out}"
    );
}
