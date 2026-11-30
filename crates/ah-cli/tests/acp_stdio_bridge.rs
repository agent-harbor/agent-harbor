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

/// `--acp-stdio` is refused for a launch it cannot serve, before anything
/// starts.
#[test]
fn agent_start_refuses_acp_stdio_with_a_prompt_or_another_agent() {
    let dir = tempfile::tempdir().expect("tempdir");
    for args in [
        &["--agent", "acp", "--acp-agent-cmd", "cat", "--prompt", "hi"][..],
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
