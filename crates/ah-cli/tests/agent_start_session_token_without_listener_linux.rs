// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A sandboxed `ah agent start` holding a session token but no daemon session
//! listener refuses to start its agent.
//!
//! Every server that launches sessions serves them a token-only session
//! listener and tells each session its address (`AH_DAEMON_SESSION_URL`)
//! beside its capability token (`AH_SESSION_TOKEN`)
//! (`ah_rest_server::data_auth::SessionCapabilities::environment`): the
//! session listener is the only daemon port a sandboxed session may reach
//! (SDS5), and the daemon or server that launched the session records it
//! (`specs/Auto-Daemonization.md`). A sandboxed launch with no browser
//! network reports that narrowing to the daemon through the listener before
//! its agent starts (`narrow_executor_session_browser_network`,
//! `specs/Browser-Automation/Browser-Command.md`), and it does not start the
//! agent when the report is not recorded. A token without a listener is
//! therefore a launch the daemon cannot have made: the launcher refuses it
//! with the refusal of `history_cmd::client::session_credentials_from`, and
//! the agent never runs. The server side, that a server binds its session
//! listener and names it to the sessions it launches, is tested in
//! `ah-rest-server` (`server_binds_its_session_listener`).
//!
//! Three cells, each a real `ah` binary launching a real Linux sandbox
//! (no network, so the browser gets none):
//! - token, no listener: the launch refuses and the stand-in agent never runs;
//! - token and a listener: the launch reports `{"network":"none"}` to
//!   `POST /api/v1/browser-network` with the session's token before the
//!   agent starts;
//! - token and a listener that refuses the report: the agent never starts
//!   (the narrowing fails closed).
//!
//! Mocked: the agent (a shell-script `claude`, as in
//! `agent_start_configured_limits_linux.rs`) and the session listener, a
//! loopback HTTP stub that records the one request it gets and answers with
//! a fixed status. The stub stands in for the daemon because this test
//! measures what the launcher sends and whether it starts the agent; the
//! route's own behaviour (recording the narrowing, refusing a widening) is
//! the daemon's and is tested in `ah-rest-server`.

#![cfg(target_os = "linux")]

mod owner_death_support;

use owner_death_support::*;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

const TOKEN: &str = "test-session-capability-token";

/// The words of the launcher's refusal when a token has no listener
/// (`history_cmd::client::session_credentials_from`).
const NO_LISTENER_REFUSAL: &str = "but no daemon session listener";

/// The stand-in agent: proves it ran.
const AGENT: &str = "#!/bin/sh\n\
     if [ \"$1\" = \"--version\" ]; then echo '1.2.3 (Claude Code)'; exit 0; fi\n\
     touch started\n";

/// One request the stub listener received: its request line, its
/// `Authorization` header and its body.
#[derive(Debug)]
struct Received {
    request_line: String,
    authorization: String,
    body: String,
}

/// A loopback HTTP stub for the session listener: it answers the first
/// request with `status` and sends what it received on the returned channel.
fn stub_listener(status: u16) -> (String, mpsc::Receiver<Received>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind the stub listener");
    let port = listener.local_addr().expect("stub address").port();
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let Ok((stream, _)) = listener.accept() else {
            return;
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
        let mut reader = BufReader::new(stream.try_clone().expect("clone the stub stream"));
        let mut request_line = String::new();
        let _ = reader.read_line(&mut request_line);
        let (mut authorization, mut length) = (String::new(), 0usize);
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                break;
            }
            let (name, value) = line.split_once(':').unwrap_or((line.as_str(), ""));
            match name.trim().to_ascii_lowercase().as_str() {
                "authorization" => authorization = value.trim().to_string(),
                "content-length" => length = value.trim().parse().unwrap_or(0),
                _ => {}
            }
        }
        let mut body = vec![0u8; length];
        let _ = reader.read_exact(&mut body);
        let answer = if status == 200 {
            "{\"network\":\"none\"}"
        } else {
            "{\"detail\":\"refused by the test\"}"
        };
        let mut stream = stream;
        let _ = write!(
            stream,
            "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{answer}",
            answer.len()
        );
        let _ = sender.send(Received {
            request_line: request_line.trim().to_string(),
            authorization,
            body: String::from_utf8_lossy(&body).to_string(),
        });
    });
    (format!("http://127.0.0.1:{port}/api/v1"), receiver)
}

/// What a launch left behind: whether the agent ran, and its output.
struct Launch {
    started: bool,
    output: String,
}

/// Run a sandboxed `ah agent start` of the stand-in agent with the session's
/// token and, when given, a session listener URL.
fn launch(h: &mut Harness, session_url: Option<&str>) -> Launch {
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
    let ah_home: PathBuf = home.join("ah");
    std::fs::create_dir_all(&ah_home).expect("AH_HOME");
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let output_path = h.scratch.path().join("launch.out");
    let out = std::fs::File::create(&output_path).expect("launch output");
    let err = out.try_clone().expect("launch output");
    let mut command = Command::new(AH);
    command
        .current_dir(&ws)
        .args([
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
        .env("HOME", &home)
        .env("AH_HOME", &ah_home)
        .env("PATH", &path)
        .env("RUST_LOG", "warn")
        .env("AH_LEAK_GC_ENABLED", "0")
        .env("AH_CLAUDE_BINARY", &agent)
        .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
        .env("AH_SESSION_TOKEN", TOKEN)
        .env_remove("AH_DAEMON_SESSION_URL")
        .env_remove("AH_TASK_MANAGER_SOCKET")
        .env_remove("AH_RECORDER_IPC_SOCKET")
        .env_remove("AH_NOTIFICATION_SOCKET")
        .env_remove("AH_BRANCH_ID")
        .env_remove("AH_BRANCH_PATH")
        .env_remove("IN_AGENT_SHELL")
        .stdin(Stdio::null())
        .stdout(Stdio::from(out))
        .stderr(Stdio::from(err));
    if let Some(url) = session_url {
        command.env("AH_DAEMON_SESSION_URL", url);
    }
    let status = command.status().expect("ah agent start");
    let output = std::fs::read_to_string(&output_path).unwrap_or_default();
    h.note(format!("ah agent start ended: {status}\n{output}"));
    Launch {
        started: ws.join("started").exists(),
        output,
    }
}

#[test]
fn a_session_token_without_a_listener_keeps_the_agent_from_starting() {
    let mut h = Harness::new("a_session_token_without_a_listener_keeps_the_agent_from_starting");
    let launched = launch(&mut h, None);
    // Vacuity: the refusal names the missing listener, so the agent did not
    // stay away for some other reason (a sandbox that failed to start).
    if !launched.output.contains(NO_LISTENER_REFUSAL) {
        h.fail(
            "the launch did not refuse a session token without a session listener; it must not \
             start an agent whose narrowed browser network it cannot report",
        );
    }
    if launched.started {
        h.fail("the stand-in agent ran although its launch had no session listener to report to");
    }
}

#[test]
fn a_session_with_a_listener_reports_its_narrowed_browser_network() {
    let mut h = Harness::new("a_session_with_a_listener_reports_its_narrowed_browser_network");
    let (url, received) = stub_listener(200);
    let launched = launch(&mut h, Some(&url));
    let Ok(request) = received.recv_timeout(Duration::from_secs(5)) else {
        h.fail("the launch never called the session listener to narrow its browser network");
    };
    h.note(format!("the listener received {request:?}"));
    if !request.request_line.starts_with("POST /api/v1/browser-network ") {
        h.fail(format!(
            "the launch called {:?}, not POST /api/v1/browser-network",
            request.request_line
        ));
    }
    if request.authorization != format!("AhSessionToken {TOKEN}") {
        h.fail(format!(
            "the narrowing report did not carry the session token: {:?}",
            request.authorization
        ));
    }
    let body: serde_json::Value = serde_json::from_str(&request.body).unwrap_or_default();
    if body != serde_json::json!({ "network": "none" }) {
        h.fail(format!(
            "the narrowing report was {:?}, not {{\"network\":\"none\"}}",
            request.body
        ));
    }
    if !launched.started {
        h.fail("the stand-in agent never ran after the narrowing was recorded");
    }
}

#[test]
fn a_refused_narrowing_report_keeps_the_agent_from_starting() {
    let mut h = Harness::new("a_refused_narrowing_report_keeps_the_agent_from_starting");
    let (url, received) = stub_listener(500);
    let launched = launch(&mut h, Some(&url));
    if received.recv_timeout(Duration::from_secs(5)).is_err() {
        h.fail("vacuity: the launch never called the session listener");
    }
    if launched.started {
        h.fail("the agent started although the daemon did not record its narrowed browser network");
    }
}
