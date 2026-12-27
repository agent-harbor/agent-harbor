// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The macOS default sandbox's network carve-outs
//! (`specs/Sandboxing/Local-Sandboxing-on-macOS.md`, MACSB-AREQ2): with the
//! network denied, the workload may still connect to its model endpoint (and
//! to the capture wrapper's MITM listener, which `ah` binds outside the
//! profile and hands down), and to nothing else; it may bind nothing.
//!
//! Each cell is a real default sandboxed `ah claude` launch whose stand-in
//! agent probes the network from inside the profile with `/usr/bin/perl`
//! (always present on macOS, and it reports the `errno` of a refused call),
//! and records what it saw in its workspace:
//!
//! - an uncaptured launch pointed at a loopback model endpoint (`--llm-api`)
//!   connects to that endpoint, is refused another loopback port that has a
//!   live listener (which it would reach unsandboxed, so the refusal is the
//!   profile's), is refused a remote address, and is refused every bind, on
//!   loopback and on the wildcard address (Seatbelt cannot confine a bind to
//!   loopback, so a bind allowance would let the workload accept connections
//!   from the network);
//! - an uncaptured launch with the agent's default (remote) endpoint is given
//!   the host-side model egress relay as its HTTPS proxy, and the relay
//!   refuses a tunnel to any host that is not the model endpoint. No tunnel to
//!   the real provider is opened: no network request leaves this host.
//!
//! - a captured launch (the default shape) starts the capture wrapper on the
//!   loopback listener `ah` bound for it; the agent reaches it, and the
//!   wrapper reaches its route's upstream (a loopback stand-in for the
//!   provider): one request travels agent → wrapper → upstream and its
//!   answer comes back;
//! - a captured launch with a remote upstream gives the relay to the wrapper
//!   but not to the agent, whose proxy variables are cleared, so an agent
//!   that honours them cannot tunnel to its provider past the capture.
//!
//! The relay's positive tunnel is `agent::model_egress`'s unit test, against
//! a loopback stand-in for the model host.
//!
//! # Mocks
//!
//! Only the stand-in agent (pinned through the production `AH_CLAUDE_BINARY`
//! seam, so no LLM and no credentials are involved) and the loopback listener
//! standing in for the model endpoint (the provider, for the captured cell).
//! The launcher, the Seatbelt profile, the relay and the capture wrapper
//! (`llm-api-proxy`, with the command-trace shim) are the real ones.

#![cfg(target_os = "macos")]
#![allow(clippy::disallowed_methods)] // tests print diagnostics (repo convention)

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

const SUITE: &str = "macos-sandbox-network";

fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

/// Remove every Agent Harbor and Anthropic variable of the test runner's own
/// session, and every proxy variable, so the launch is a plain top-level one.
fn insulate(command: &mut Command) {
    for (name, _) in std::env::vars_os() {
        let Some(name) = name.to_str() else {
            continue;
        };
        let ambient = ["AH_", "_AH_", "ANTHROPIC_", "CLAUDE"]
            .iter()
            .any(|prefix| name.starts_with(prefix))
            || name.to_ascii_lowercase().ends_with("_proxy");
        if ambient && name != "AH_SANDBOX_TOOLS_DIR" && name != "AH_DEV_MODE" {
            command.env_remove(name);
        }
    }
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git").args(args).current_dir(dir).output().expect("run git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The perl probes the stand-in runs: `connect HOST PORT` prints `ok` or
/// `err:<errno text>`; `bind ADDRESS` binds a listener on `ADDRESS` (any
/// port) and prints `ok` or `err:<errno text>`.
const PROBE_PL: &str = r#"
use strict; use IO::Socket::IP;
my $mode = shift;
if ($mode eq "connect") {
    my ($host, $port) = @ARGV;
    my $s = IO::Socket::IP->new(PeerAddr => $host, PeerPort => $port, Proto => "tcp", Timeout => 5);
    print $s ? "ok" : "err:$!";
} elsif ($mode eq "bind") {
    my ($address) = @ARGV;
    my $l = IO::Socket::IP->new(LocalHost => $address, LocalPort => 0, Listen => 1, Proto => "tcp");
    print $l ? "ok" : "err:$!";
}
"#;

struct Fixture {
    _base: tempfile::TempDir,
    repo: PathBuf,
    ah_home: PathBuf,
    agent: PathBuf,
    observed: PathBuf,
}

fn fixture(probes: &str) -> Fixture {
    let base = tempfile::tempdir().expect("tempdir");
    let root = base.path().canonicalize().expect("canonical tempdir");
    let repo = root.join("repo");
    let ah_home = root.join("ah-home");
    std::fs::create_dir_all(&repo).expect("repo");
    std::fs::create_dir_all(&ah_home).expect("ah home");
    std::fs::write(ah_home.join("config.toml"), "").expect("empty AH config");
    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.email", "test@example.invalid"]);
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "init"]);
    // The workspace is where the sandboxed agent may write (ANC-AREQ2).
    let records = repo.join(".fixture-records");
    std::fs::create_dir_all(&records).expect("records");
    let probe = root.join("probe.pl");
    std::fs::write(&probe, PROBE_PL).expect("write the probe");
    let observed = records.join("observed.txt");
    let agent = root.join("fake-claude");
    ah_test_process_tree::write_executable(
        &agent,
        format!(
            r#"#!/bin/sh
if [ "$1" = "--version" ]; then echo '1.2.3 (Claude Code)'; exit 0; fi
probe() {{ /usr/bin/perl {probe} "$@"; }}
{{
echo "https_proxy=${{HTTPS_PROXY-<unset>}}"
echo "no_proxy=${{NO_PROXY-<unset>}}"
{probes}
}} > "{observed}" 2>&1
exit 0
"#,
            probe = probe.display(),
            observed = observed.display(),
        ),
    )
    .expect("write the stand-in");
    Fixture {
        _base: base,
        repo,
        ah_home,
        agent,
        observed,
    }
}

fn launch(fixture: &Fixture) -> Command {
    let mut command = Command::new(ah_bin());
    insulate(&mut command);
    command
        .args([
            "claude",
            "--no-record",
            "--non-interactive",
            "--working-copy",
            "in-place",
        ])
        .arg("--cwd")
        .arg(&fixture.repo)
        .current_dir(&fixture.repo)
        .env("AH_HOME", &fixture.ah_home)
        .env("AH_CACHE_HOME", fixture.ah_home.join("cache"))
        // A captured launch removes closed sessions' directories under this
        // root, which must not be the developer's own.
        .env(
            "AH_REQUEST_CAPTURE_ROOT",
            fixture.ah_home.join("request-capture"),
        )
        .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
        .env("AH_CLAUDE_BINARY", &fixture.agent)
        // Uncaptured: the agent's own endpoint is what the profile admits.
        .env("AH_REQUEST_CAPTURE", "0")
        .env("AH_LOG_LEVEL", "info");
    command
}

fn observations(path: &Path) -> HashMap<String, String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// Under the default (network-denied) profile the agent reaches its loopback
/// model endpoint, reaches nothing else, and binds nothing, on loopback or on
/// the wildcard address.
///
/// @tag ah-cli
/// @tag integration
/// @tag sandbox
#[test]
fn a_sandboxed_agent_reaches_its_model_endpoint_and_nothing_else_and_binds_nothing() {
    let mut log = FailureLog::new(SUITE, "loopback-model-endpoint");
    let model = TcpListener::bind("127.0.0.1:0").expect("bind the model stand-in");
    let other = TcpListener::bind("127.0.0.1:0").expect("bind another listener");
    let model_port = model.local_addr().unwrap().port();
    let other_port = other.local_addr().unwrap().port();
    let fixture = fixture(&format!(
        r#"echo "model=$(probe connect 127.0.0.1 {model_port})"
echo "other=$(probe connect 127.0.0.1 {other_port})"
echo "remote=$(probe connect 192.0.2.1 443)"
echo "bind_loopback=$(probe bind 127.0.0.1)"
echo "bind_any=$(probe bind 0.0.0.0)"
echo "bind_any6=$(probe bind ::)""#
    ));
    let mut command = launch(&fixture);
    command
        .arg("--llm-api")
        .arg(format!("http://127.0.0.1:{model_port}"))
        .arg("probe the network");
    let out = command.output().expect("run the launch");
    log.output("ah claude", &out);
    let seen = observations(&fixture.observed);
    log.note(&format!("observed: {seen:?}"));
    assert!(
        out.status.success() && !seen.is_empty(),
        "the launch failed or the agent never ran ({seen:?}):\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        seen.get("model").map(String::as_str),
        Some("ok"),
        "the model endpoint is reachable"
    );
    assert_eq!(
        seen.get("other").map(String::as_str),
        Some("err:Operation not permitted"),
        "another loopback port is refused by the profile"
    );
    assert!(
        TcpStream::connect(("127.0.0.1", other_port)).is_ok(),
        "control: unsandboxed, that port is reachable"
    );
    assert_eq!(
        seen.get("remote").map(String::as_str),
        Some("err:Operation not permitted"),
        "a remote address is refused by the profile"
    );
    for probe in ["bind_loopback", "bind_any", "bind_any6"] {
        assert_eq!(
            seen.get(probe).map(String::as_str),
            Some("err:Operation not permitted"),
            "{probe}: the profile admits no bind, so nothing the workload \
             listens on is reachable from the network"
        );
    }
    assert_eq!(
        seen.get("https_proxy").map(String::as_str),
        Some("<unset>"),
        "a launch whose model endpoint is on loopback needs no relay"
    );
    drop((model, other));
}

/// With a remote model endpoint the agent is given the host-side relay as
/// its HTTPS proxy, and the relay refuses every destination that is not the
/// model endpoint, while the profile refuses the destination directly.
///
/// @tag ah-cli
/// @tag integration
/// @tag sandbox
#[test]
fn a_sandboxed_agent_reaches_a_remote_model_only_through_the_relay() {
    let mut log = FailureLog::new(SUITE, "remote-model-relay");
    let fixture = fixture(
        r#"echo "relay=$(/usr/bin/curl -sS -o /dev/null -w '%{http_code}' --max-time 10 https://not-the-model.invalid/ 2>&1; echo " exit:$?")"
echo "direct=$(probe connect 192.0.2.1 443)""#,
    );
    let mut command = launch(&fixture);
    command.arg("probe the relay");
    let out = command.output().expect("run the launch");
    log.output("ah claude", &out);
    let seen = observations(&fixture.observed);
    log.note(&format!("observed: {seen:?}"));
    assert!(
        out.status.success() && !seen.is_empty(),
        "the launch failed or the agent never ran ({seen:?}):\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let proxy = seen.get("https_proxy").cloned().unwrap_or_default();
    assert!(
        proxy.starts_with("http://127.0.0.1:"),
        "the agent's HTTPS goes through the loopback relay: {proxy:?}"
    );
    let no_proxy = seen.get("no_proxy").cloned().unwrap_or_default();
    assert!(
        no_proxy.split(',').any(|entry| entry == "127.0.0.1"),
        "loopback stays direct: {no_proxy:?}"
    );
    let relay = seen.get("relay").cloned().unwrap_or_default();
    assert!(
        relay.contains("403"),
        "the relay refuses a tunnel to a host that is not the model endpoint: {relay:?}"
    );
    assert_eq!(
        seen.get("direct").map(String::as_str),
        Some("err:Operation not permitted"),
        "and the profile refuses the destination directly"
    );
    // The relay is gone with the launch.
    let port: u16 = proxy.rsplit(':').next().and_then(|port| port.parse().ok()).expect("port");
    let mut buffer = [0_u8; 1];
    let reachable = TcpStream::connect(("127.0.0.1", port))
        .map(|mut stream| {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let _ = stream.write_all(b"CONNECT x:1 HTTP/1.1\r\n\r\n");
            matches!(stream.read(&mut buffer), Ok(n) if n > 0)
        })
        .unwrap_or(false);
    assert!(!reachable, "the relay stops with the launch");
}

/// A provider stand-in on loopback: answers each HTTP request with one small
/// JSON message and records each request line.
fn fake_provider() -> (u16, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind the provider stand-in");
    let port = listener.local_addr().unwrap().port();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let record = std::sync::Arc::clone(&seen);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let record = std::sync::Arc::clone(&record);
            std::thread::spawn(move || {
                let mut buffer = Vec::new();
                let mut chunk = [0_u8; 8192];
                let head_end = loop {
                    let Ok(read) = stream.read(&mut chunk) else {
                        return;
                    };
                    if read == 0 {
                        return;
                    }
                    buffer.extend_from_slice(&chunk[..read]);
                    if let Some(at) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                        break at + 4;
                    }
                };
                let head = String::from_utf8_lossy(&buffer[..head_end]).into_owned();
                let length: usize = head
                    .lines()
                    .filter_map(|line| line.split_once(':'))
                    .find(|(name, _)| name.trim().eq_ignore_ascii_case("content-length"))
                    .and_then(|(_, value)| value.trim().parse().ok())
                    .unwrap_or(0);
                while buffer.len() < head_end + length {
                    let Ok(read) = stream.read(&mut chunk) else {
                        return;
                    };
                    if read == 0 {
                        break;
                    }
                    buffer.extend_from_slice(&chunk[..read]);
                }
                record.lock().unwrap().push(head.lines().next().unwrap_or_default().to_string());
                let body = r#"{"id":"msg_stand_in","type":"message","role":"assistant","model":"stand-in","content":[{"type":"text","text":"OK"}],"stop_reason":"end_turn","stop_sequence":null,"usage":{"input_tokens":1,"output_tokens":1}}"#;
                let _ = stream.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                );
            });
        }
    });
    (port, seen)
}

/// The capture wrapper next to the `ah` under test and the command-trace
/// shim it injects.
fn capture_wrapper_and_shim() -> (PathBuf, PathBuf) {
    let ah = ah_bin();
    let proxy = ah.with_file_name("llm-api-proxy");
    assert!(
        proxy.is_file(),
        "no llm-api-proxy next to {}: build it (`cargo build -p llm-api-proxy`)",
        ah.display()
    );
    let bin_dir = proxy.parent().expect("the proxy's directory").to_path_buf();
    let shim = [bin_dir.clone(), bin_dir.join("deps")]
        .iter()
        .find_map(|candidate| ah_command_trace_proto::shim_artifact::find_in_dir(candidate))
        .unwrap_or_else(|| panic!("no command-trace shim in {}", bin_dir.display()));
    (proxy, shim)
}

/// The default, captured shape: the capture wrapper serves on the loopback
/// listener `ah` bound for it outside the profile, the agent reaches it, and
/// the wrapper reaches its route's (loopback) upstream.
///
/// @tag ah-cli
/// @tag integration
/// @tag sandbox
#[test]
fn a_captured_sandboxed_agent_reaches_its_provider_through_the_capture_wrapper() {
    let mut log = FailureLog::new(SUITE, "captured-launch");
    let (provider_port, provider_seen) = fake_provider();
    let (proxy, shim) = capture_wrapper_and_shim();
    // The stand-in drops the preload (it cannot load into the arm64e system
    // tools) and sends one request to the base URL it was given, as Claude
    // Code does; `-k` because what is under test is the route, not the
    // per-session CA, which other suites cover.
    let fixture = fixture(
        r#"unset DYLD_INSERT_LIBRARIES
echo "base=${ANTHROPIC_BASE_URL-<unset>}"
echo "status=$(/usr/bin/curl -sk -o /dev/null -w '%{http_code}' --max-time 20 -X POST -H 'content-type: application/json' -H 'anthropic-version: 2023-06-01' -H "x-api-key: $ANTHROPIC_API_KEY" --data '{"model":"stand-in","max_tokens":1,"messages":[{"role":"user","content":"hi"}]}' "${ANTHROPIC_BASE_URL%/}/v1/messages" 2>&1)""#,
    );
    let mut command = launch(&fixture);
    command
        .env("AH_REQUEST_CAPTURE", "1")
        .env(
            "AH_REQUEST_CAPTURE_ROUTES",
            format!("api.anthropic.com=http://127.0.0.1:{provider_port}"),
        )
        // The connect-redirect origins, named so that nothing resolves the
        // real provider's address.
        .env("AH_REQUEST_CAPTURE_ORIGINS", "127.0.0.1:443")
        .env(
            "AH_REQUEST_CAPTURE_OUT_DIR",
            fixture.repo.join(".fixture-records").join("capture"),
        )
        .env("AH_LLM_API_PROXY_BIN", &proxy)
        .env("AH_CMDTRACE_SHIM_PATH", &shim)
        .arg("send one request");
    let out = command.output().expect("run the launch");
    log.output("ah claude (captured)", &out);
    let seen = observations(&fixture.observed);
    log.note(&format!("observed: {seen:?}"));
    let provider_seen = provider_seen.lock().unwrap().clone();
    log.note(&format!("the provider saw: {provider_seen:?}"));
    assert!(
        out.status.success() && !seen.is_empty(),
        "the launch failed or the agent never ran ({seen:?}):\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let base = seen.get("base").cloned().unwrap_or_default();
    assert!(
        base.contains("127.0.0.1:"),
        "the agent is pointed at the wrapper's loopback listener: {base:?}"
    );
    assert_eq!(
        seen.get("status").map(String::as_str),
        Some("200"),
        "the request travelled agent -> wrapper -> provider and back ({provider_seen:?})"
    );
    assert!(
        provider_seen.iter().any(|line| line.contains("/v1/messages")),
        "the provider stand-in received the agent's request: {provider_seen:?}"
    );
    assert_eq!(
        seen.get("https_proxy").map(String::as_str),
        Some("<unset>"),
        "a capture whose upstream is on loopback needs no relay"
    );
}

/// A captured launch whose upstream is remote: `ah` starts the relay for the
/// capture wrapper, and the wrapper clears the proxy variables for the agent,
/// so an agent that honours them (Claude Code does) cannot tunnel to its
/// provider through the relay past the capture. The stand-in sends nothing:
/// no request leaves this host.
///
/// @tag ah-cli
/// @tag integration
/// @tag sandbox
#[test]
fn a_captured_sandboxed_agent_is_not_given_the_relay_its_wrapper_uses() {
    let mut log = FailureLog::new(SUITE, "captured-remote-upstream");
    let (proxy, shim) = capture_wrapper_and_shim();
    let fixture = fixture(
        r#"echo "all_proxy=${ALL_PROXY-<unset>}"
echo "base=${ANTHROPIC_BASE_URL-<unset>}""#,
    );
    let mut command = launch(&fixture);
    command
        .env("AH_REQUEST_CAPTURE", "1")
        .env(
            "AH_REQUEST_CAPTURE_ROUTES",
            "api.anthropic.com=https://api.anthropic.com",
        )
        .env("AH_REQUEST_CAPTURE_ORIGINS", "127.0.0.1:443")
        .env(
            "AH_REQUEST_CAPTURE_OUT_DIR",
            fixture.repo.join(".fixture-records").join("capture"),
        )
        .env("AH_LLM_API_PROXY_BIN", &proxy)
        .env("AH_CMDTRACE_SHIM_PATH", &shim)
        .arg("report the environment");
    let out = command.output().expect("run the launch");
    log.output("ah claude (captured, remote upstream)", &out);
    let seen = observations(&fixture.observed);
    log.note(&format!("observed: {seen:?}"));
    assert!(
        out.status.success() && !seen.is_empty(),
        "the launch failed or the agent never ran ({seen:?}):\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        seen.get("base").is_some_and(|base| base.contains("127.0.0.1:")),
        "the agent is pointed at the wrapper: {seen:?}"
    );
    // Set and empty, not unset: the wrapper was handed the relay and
    // cleared it for its child (an unset value would mean no relay was
    // started at all, and this cell would test nothing).
    for name in ["https_proxy", "all_proxy"] {
        assert_eq!(
            seen.get(name).map(String::as_str),
            Some(""),
            "{name}: the relay is the wrapper's, not the agent's"
        );
    }
}
