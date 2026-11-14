// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Node connect shim (`scripts/ah_node_connect_redirect.cjs`) loaded into a
//! real `node`: its redirect rules and its fail-closed mode
//! (`AH_CMDTRACE_CONNECT_REDIRECT_FAIL_CLOSED`, `specs/LLM-Request-Capture.md`
//! § Transparent interpose/MITM path, `specs/SSH-Remote-Sessions.md`
//! SRS-AREQ1), through each Node client API an agent uses.
//!
//! **Why a test double sits under the shim.** Each probe also preloads
//! `tests/support/node_connect_recorder.cjs` before the shim, so it replaces
//! `net.Socket.prototype.connect` and the shim wraps it as Node's connect. The
//! double forwards connects to `127.0.0.1`, `localhost` and Unix-domain paths
//! to Node's real connect (the redirect and loopback cases reach real
//! listeners of this test) and fails every other destination without opening a
//! socket. Without it a test of an off-host destination would have to send
//! packets off the host, and could not tell a refused connect from one that was
//! attempted and failed: with it, a refused connect is proven never to have
//! reached Node's connect, and an allowed one to have reached it unchanged.
//! Everything above that layer — the shim, `net`, `tls`, `https` and the
//! global `fetch` (undici) — is the real code. Every listener is on loopback;
//! off-host destinations are TEST-NET / documentation addresses and the
//! reserved `.invalid` name, and none of them is ever dialled.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::process::Command;
use tokio::time::timeout;

const PROBE_TIMEOUT: Duration = Duration::from_secs(20);
const ACCEPT_TIMEOUT: Duration = Duration::from_secs(10);
const FAIL_CLOSED_ENV: &str = "AH_CMDTRACE_CONNECT_REDIRECT_FAIL_CLOSED";
const REDIRECTS_ENV: &str = "AH_NODE_CONNECT_REDIRECTS";
const PAYLOAD: &[u8] = b"ah-node-connect-probe";
/// A TEST-NET-1 address (RFC 5737): never routed, never dialled here.
const OFF_HOST_IP: &str = "192.0.2.1";
/// A reserved name (RFC 2606) that no resolver answers; never resolved here.
const OFF_HOST_NAME: &str = "api.example.invalid";

/// Runs the probe under the recorder double and the shim, with `env` added to
/// a child environment that carries neither shim variable otherwise.
async fn run_probe(env: &[(&str, &str)], scenario: Value) -> Value {
    let mut command = Command::new("node");
    command
        .arg("--require")
        .arg(support_path("node_connect_recorder.cjs"))
        .arg("--require")
        .arg(node_connect_shim_path())
        .arg(support_path("node_connect_probe.cjs"))
        .arg(scenario.to_string())
        .env_remove(FAIL_CLOSED_ENV)
        .env_remove(REDIRECTS_ENV)
        .env_remove("NODE_OPTIONS")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    for (key, value) in env {
        command.env(key, value);
    }
    let output = timeout(PROBE_TIMEOUT, command.output())
        .await
        .unwrap_or_else(|_| panic!("node probe timed out: {scenario}"))
        .expect("run node probe");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "node probe failed for {scenario}: stdout={stdout} stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_str(stdout.trim())
        .unwrap_or_else(|err| panic!("probe output for {scenario} is not JSON ({err}): {stdout}"))
}

/// Asserts the shim refused the probe's connect: an ECONNREFUSED connect
/// error, reported after the connect call returned when the probe can tell,
/// and Node's connect never reached (no socket, no DNS lookup).
fn assert_refused(result: &Value, host: &str, port: u16) {
    assert_eq!(result["outcome"], "error", "{result}");
    assert_eq!(result["code"], "ECONNREFUSED", "{result}");
    assert_eq!(result["syscall"], "connect", "{result}");
    assert_eq!(result["address"], host, "{result}");
    assert_eq!(result["port"], port, "{result}");
    assert_ne!(
        result["afterReturn"], false,
        "refused synchronously: {result}"
    );
    assert_eq!(
        result["reached"],
        json!([]),
        "a refused connect reached Node: {result}"
    );
}

/// Asserts the shim let the connect through unchanged to the recorder, which
/// then failed it without opening a socket.
fn assert_passed_through(result: &Value, host: &str, port: u16) {
    assert_eq!(result["code"], "EAHTESTSTUB", "{result}");
    assert_eq!(
        result["reached"],
        json!([{ "host": host, "port": port }]),
        "{result}"
    );
}

/// Accepts one loopback connection, reads what the client sends, and answers
/// an HTTP request with a 200 so `fetch` callers complete.
async fn serve_one(listener: TcpListener) -> Vec<u8> {
    let accept = async move {
        let (mut stream, _) = listener.accept().await.expect("accept");
        let mut received = Vec::new();
        let mut buffer = [0_u8; 4096];
        loop {
            let read = stream.read(&mut buffer).await.expect("read");
            if read == 0 {
                break;
            }
            received.extend_from_slice(&buffer[..read]);
            if received.starts_with(PAYLOAD) && received.len() >= PAYLOAD.len() {
                break;
            }
            if received.windows(4).any(|window| window == b"\r\n\r\n") {
                stream
                    .write_all(
                        b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok",
                    )
                    .await
                    .expect("write response");
                break;
            }
        }
        received
    };
    timeout(ACCEPT_TIMEOUT, accept)
        .await
        .expect("loopback listener saw no connection")
}

async fn loopback_listener() -> (TcpListener, u16) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind loopback listener");
    let port = listener.local_addr().expect("listener addr").port();
    (listener, port)
}

#[tokio::test]
async fn fail_closed_refuses_unmatched_off_host_addresses_with_no_rules() {
    let env = [(FAIL_CLOSED_ENV, "1")];
    // IPv4, IPv6, an IPv4-mapped off-host address, private and link-local
    // ranges: all leave the host.
    for host in [
        OFF_HOST_IP,
        "10.0.0.1",
        "169.254.1.1",
        "2001:db8::1",
        "::ffff:192.0.2.1",
        "fe80::1",
    ] {
        for api in [
            "net.connect(port, host)",
            "net.createConnection(options)",
            "socket.connect(port, host)",
            "socket.connect(options)",
            "tls.connect(options)",
        ] {
            let result = run_probe(&env, json!({ "api": api, "host": host, "port": 443 })).await;
            assert_refused(&result, host, 443);
        }
    }
    let result = run_probe(
        &env,
        json!({ "api": "fetch", "url": format!("https://{OFF_HOST_IP}/") }),
    )
    .await;
    assert_refused(&result, OFF_HOST_IP, 443);
}

#[tokio::test]
async fn fail_closed_refuses_unmatched_hostnames_without_resolving_them() {
    let env = [(FAIL_CLOSED_ENV, "true")];
    for api in ["net.connect(port, host)", "tls.connect(options)"] {
        let result = run_probe(
            &env,
            json!({ "api": api, "host": OFF_HOST_NAME, "port": 443 }),
        )
        .await;
        assert_refused(&result, OFF_HOST_NAME, 443);
    }
    // Spellings that only look local: Node hands each to a DNS lookup as
    // written, so the shim must not trim or strip them into a local name.
    for host in ["localhost.", "127.0.0.1.", " 127.0.0.1"] {
        let result = run_probe(
            &env,
            json!({ "api": "net.connect(port, host)", "host": host, "port": 443 }),
        )
        .await;
        assert_refused(&result, host, 443);
    }
    for api in ["fetch", "https.get"] {
        let result = run_probe(
            &env,
            json!({ "api": api, "url": format!("https://{OFF_HOST_NAME}/v1/messages") }),
        )
        .await;
        assert_refused(&result, OFF_HOST_NAME, 443);
    }
}

#[tokio::test]
async fn fail_closed_lets_loopback_and_unspecified_destinations_through() {
    let env = [(FAIL_CLOSED_ENV, "1")];
    // Local, but not forwarded by the recorder: they reach Node's connect
    // unchanged and are stopped there.
    for host in [
        "127.8.9.10",
        "0.0.0.0",
        "::1",
        "::",
        "::ffff:127.0.0.1",
        "::ffff:0.0.0.0",
    ] {
        let result = run_probe(
            &env,
            json!({ "api": "net.connect(port, host)", "host": host, "port": 443 }),
        )
        .await;
        assert_passed_through(&result, host, 443);
    }
    // Forwarded by the recorder: they connect to the listener.
    for host in ["127.0.0.1", "localhost"] {
        let (listener, port) = loopback_listener().await;
        let served = tokio::spawn(serve_one(listener));
        let result = run_probe(
            &env,
            json!({ "api": "net.connect(port, host)", "host": host, "port": port }),
        )
        .await;
        assert_eq!(result["outcome"], "connect", "{result}");
        assert_eq!(served.await.expect("listener task"), PAYLOAD);
    }
}

#[tokio::test]
async fn matched_rules_redirect_to_the_loopback_listener_under_fail_closed() {
    for api in [
        "net.connect(port, host)",
        "net.createConnection(options)",
        "socket.connect(port, host)",
        "socket.connect(options)",
    ] {
        for host in [OFF_HOST_IP, OFF_HOST_NAME] {
            let (listener, port) = loopback_listener().await;
            let rule = format!("{host}:443=127.0.0.1:{port}");
            let served = tokio::spawn(serve_one(listener));
            let result = run_probe(
                &[(FAIL_CLOSED_ENV, "1"), (REDIRECTS_ENV, &rule)],
                json!({ "api": api, "host": host, "port": 443 }),
            )
            .await;
            assert_eq!(result["outcome"], "connect", "{api} {host}: {result}");
            assert_eq!(
                result["reached"],
                json!([{ "host": "127.0.0.1", "port": port }]),
                "{api} {host}: {result}"
            );
            assert_eq!(served.await.expect("listener task"), PAYLOAD);
        }
    }

    // `fetch` (undici) reaches the redirect through `net.connect`.
    let (listener, port) = loopback_listener().await;
    let rule = format!("{OFF_HOST_NAME}:80=127.0.0.1:{port}");
    let served = tokio::spawn(serve_one(listener));
    let result = run_probe(
        &[(FAIL_CLOSED_ENV, "1"), (REDIRECTS_ENV, &rule)],
        json!({ "api": "fetch", "url": format!("http://{OFF_HOST_NAME}/v1/messages") }),
    )
    .await;
    assert_eq!(result["outcome"], "response", "{result}");
    assert_eq!(result["status"], 200, "{result}");
    let request = served.await.expect("listener task");
    assert!(
        request.starts_with(b"GET /v1/messages HTTP/1.1\r\n"),
        "{}",
        String::from_utf8_lossy(&request)
    );

    // A rule covers only its own port: the same host on another port is
    // refused.
    let rule = format!("{OFF_HOST_IP}:443=127.0.0.1:9");
    let result = run_probe(
        &[(FAIL_CLOSED_ENV, "1"), (REDIRECTS_ENV, &rule)],
        json!({ "api": "net.connect(port, host)", "host": OFF_HOST_IP, "port": 8443 }),
    )
    .await;
    assert_refused(&result, OFF_HOST_IP, 8443);
}

#[cfg(unix)]
#[tokio::test]
async fn fail_closed_lets_unix_domain_connects_through() {
    let temp = tempfile::tempdir().expect("tempdir");
    let socket_path = temp.path().join("ipc.sock");
    let listener = tokio::net::UnixListener::bind(&socket_path).expect("bind unix listener");
    let served = tokio::spawn(async move {
        let (mut stream, _) = timeout(ACCEPT_TIMEOUT, listener.accept())
            .await
            .expect("unix listener saw no connection")
            .expect("accept");
        let mut received = Vec::new();
        stream.read_to_end(&mut received).await.expect("read");
        received
    });
    let result = run_probe(
        &[(FAIL_CLOSED_ENV, "1")],
        json!({ "api": "net.connect(path)", "path": socket_path }),
    )
    .await;
    assert_eq!(result["outcome"], "connect", "{result}");
    assert_eq!(served.await.expect("listener task"), PAYLOAD);
}

#[tokio::test]
async fn without_fail_closed_unmatched_connects_proceed_unchanged() {
    // Unset, and set to a value that is not one of the truthy spellings.
    for env in [&[][..], &[(FAIL_CLOSED_ENV, "0")][..]] {
        for host in [OFF_HOST_IP, OFF_HOST_NAME, "2001:db8::1"] {
            let result = run_probe(
                env,
                json!({ "api": "net.connect(port, host)", "host": host, "port": 443 }),
            )
            .await;
            assert_passed_through(&result, host, 443);
        }
        let result = run_probe(
            env,
            json!({ "api": "fetch", "url": format!("https://{OFF_HOST_NAME}/") }),
        )
        .await;
        assert_passed_through(&result, OFF_HOST_NAME, 443);
    }

    // Redirects work without fail-closed too.
    let (listener, port) = loopback_listener().await;
    let rule = format!("{OFF_HOST_IP}:443=127.0.0.1:{port}");
    let served = tokio::spawn(serve_one(listener));
    let result = run_probe(
        &[(REDIRECTS_ENV, &rule)],
        json!({ "api": "net.connect(port, host)", "host": OFF_HOST_IP, "port": 443 }),
    )
    .await;
    assert_eq!(result["outcome"], "connect", "{result}");
    assert_eq!(served.await.expect("listener task"), PAYLOAD);
}

fn support_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support").join(name)
}

fn node_connect_shim_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("repo root")
        .join("scripts/ah_node_connect_redirect.cjs")
}
