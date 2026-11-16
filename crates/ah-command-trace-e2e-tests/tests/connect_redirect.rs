// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::Output;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;
use tokio::process::Command;

const ACCEPT_TIMEOUT: Duration = Duration::from_millis(800);
/// A hang guard for the whole probe process, not a measurement: it includes
/// the probe's start-up under the injected shim, which takes seconds on a
/// loaded host. Nothing here asserts on how long the process took; a test
/// that needs a duration reads the probe's own connect report
/// ([`probe_connect_report`]).
const CHILD_TIMEOUT: Duration = Duration::from_secs(60);

/// How long a connect the hook refuses may take, as the probe measures it
/// around the call alone. A refusal is decided in-process before any packet
/// is sent, so it takes microseconds; the bound is a third of the probe's
/// 3 s connect timeout, so a connect that reached the network and timed out
/// cannot pass it, while scheduler delay on a loaded host stays far below it.
const REFUSAL_BOUND: Duration = Duration::from_secs(1);

#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[tokio::test]
async fn shim_redirects_configured_tcp_connect_to_local_listener() {
    let dest_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind destination listener");
    let redirect_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind redirect listener");
    let dest_addr = dest_listener.local_addr().expect("destination local_addr");
    let redirect_addr = redirect_listener.local_addr().expect("redirect local_addr");
    let payload = format!("redirected-{}", std::process::id());

    let dest_capture = capture_one(dest_listener);
    let redirect_capture = capture_one(redirect_listener);

    let rule = format!("{dest_addr}={redirect_addr}");
    let output = run_probe(dest_addr, &payload, Some(&rule)).await;
    assert!(
        output.status.success(),
        "connect_probe failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let dest_seen = dest_capture.await;
    let redirect_seen = redirect_capture.await;

    assert_eq!(redirect_seen.as_deref(), Some(payload.as_bytes()));
    assert_eq!(dest_seen, None);
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn shim_redirects_configured_tcp_connectx_to_local_listener() {
    let dest_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind destination listener");
    let redirect_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind redirect listener");
    let dest_addr = dest_listener.local_addr().expect("destination local_addr");
    let redirect_addr = redirect_listener.local_addr().expect("redirect local_addr");
    let payload = format!("redirected-connectx-{}", std::process::id());

    let dest_capture = capture_one(dest_listener);
    let redirect_capture = capture_one(redirect_listener);

    let rule = format!("{dest_addr}={redirect_addr}");
    let output = run_probe_with_args(dest_addr, &payload, Some(&rule), &["--connectx"]).await;
    assert!(
        output.status.success(),
        "connect_probe --connectx failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let dest_seen = dest_capture.await;
    let redirect_seen = redirect_capture.await;

    assert_eq!(redirect_seen.as_deref(), Some(payload.as_bytes()));
    assert_eq!(dest_seen, None);
}

#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[tokio::test]
async fn shim_does_not_redirect_tcp_connect_without_config() {
    let dest_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind destination listener");
    let redirect_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind redirect listener");
    let dest_addr = dest_listener.local_addr().expect("destination local_addr");
    let payload = format!("direct-{}", std::process::id());

    let dest_capture = capture_one(dest_listener);
    let redirect_capture = capture_one(redirect_listener);

    let output = run_probe(dest_addr, &payload, None).await;
    assert!(
        output.status.success(),
        "connect_probe failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let dest_seen = dest_capture.await;
    let redirect_seen = redirect_capture.await;

    assert_eq!(dest_seen.as_deref(), Some(payload.as_bytes()));
    assert_eq!(redirect_seen, None);
}

// ── Fail-closed mode (`AH_CMDTRACE_CONNECT_REDIRECT_FAIL_CLOSED`) ──────────
//
// A hermetic run redirects its provider hosts to a local MITM and must not
// fall through to a real host it did not redirect
// (specs/SSH-Remote-Sessions.md SRS-AREQ1). These cells use 192.0.2.1, an
// address of TEST-NET-1 (RFC 5737, https://www.rfc-editor.org/rfc/rfc5737),
// which is reserved for documentation and routed nowhere, as the non-local
// destination: the refusal is decided inside the hook, so nothing is sent.

/// A non-local destination that is never reachable (TEST-NET-1).
const UNROUTED_DESTINATION: &str = "192.0.2.1:443";

#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[tokio::test]
async fn fail_closed_shim_refuses_an_unmatched_non_local_connect() {
    assert_fail_closed_refusal(&[]).await;
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn fail_closed_shim_refuses_an_unmatched_non_local_connectx() {
    assert_fail_closed_refusal(&["--connectx"]).await;
}

async fn assert_fail_closed_refusal(extra_args: &[&str]) {
    let log_dir = tempfile::tempdir().expect("log dir");
    let log = log_dir.path().join("connect.log");
    let log_value = log.to_str().expect("UTF-8 log path");
    let output = run_probe_with_env(
        UNROUTED_DESTINATION.parse().unwrap(),
        "must-not-leave",
        None,
        extra_args,
        &[
            ("AH_CMDTRACE_CONNECT_REDIRECT_FAIL_CLOSED", "1"),
            ("AH_CMDTRACE_CONNECT_REDIRECT_LOG", log_value),
        ],
    )
    .await;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "an unmatched non-local connect must fail when fail-closed: stderr={stderr}"
    );
    assert!(
        stderr.contains("ConnectionRefused") || stderr.contains("Connection refused"),
        "the refusal is ECONNREFUSED: stderr={stderr}"
    );
    // Refused in the hook, not timed out on the network: the probe times the
    // connect call alone, so process start-up does not count, and reports
    // the error kind the call returned (`TimedOut` for a network timeout).
    let report = probe_connect_report(&stderr)
        .unwrap_or_else(|| panic!("connect_probe reports its connect: stderr={stderr}"));
    assert_eq!(
        report.outcome, "ConnectionRefused",
        "the connect call itself is refused: stderr={stderr}"
    );
    assert!(
        report.elapsed < REFUSAL_BOUND,
        "refused immediately, the connect took {:?}: stderr={stderr}",
        report.elapsed
    );
    let log = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(
        log.contains(&format!("\"requested\":\"{UNROUTED_DESTINATION}\""))
            && log.contains("\"result\":\"refused\""),
        "the shim logs the refusal: {log}"
    );
}

#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[tokio::test]
async fn fail_closed_shim_still_redirects_a_matched_non_local_connect() {
    let redirect_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind redirect listener");
    let redirect_addr = redirect_listener.local_addr().expect("redirect local_addr");
    let payload = format!("fail-closed-redirected-{}", std::process::id());
    let redirect_capture = capture_one(redirect_listener);

    let rule = format!("{UNROUTED_DESTINATION}={redirect_addr}");
    let output = run_probe_with_env(
        UNROUTED_DESTINATION.parse().unwrap(),
        &payload,
        Some(&rule),
        &[],
        &[("AH_CMDTRACE_CONNECT_REDIRECT_FAIL_CLOSED", "1")],
    )
    .await;
    assert!(
        output.status.success(),
        "connect_probe failed: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(redirect_capture.await.as_deref(), Some(payload.as_bytes()));
}

#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[tokio::test]
async fn fail_closed_shim_lets_an_unmatched_loopback_connect_through() {
    let dest_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind destination listener");
    let dest_addr = dest_listener.local_addr().expect("destination local_addr");
    let payload = format!("fail-closed-loopback-{}", std::process::id());
    let dest_capture = capture_one(dest_listener);

    // A rule for some other destination, so the unmatched path is the one
    // taken with rules present.
    let rule = format!("{UNROUTED_DESTINATION}=127.0.0.1:9");
    let output = run_probe_with_env(
        dest_addr,
        &payload,
        Some(&rule),
        &[],
        &[("AH_CMDTRACE_CONNECT_REDIRECT_FAIL_CLOSED", "1")],
    )
    .await;
    assert!(
        output.status.success(),
        "connect_probe failed: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(dest_capture.await.as_deref(), Some(payload.as_bytes()));
}

/// What `connect_probe` reports about its connect call (see the probe's
/// module docs for the line format).
#[derive(Debug, PartialEq, Eq)]
struct ConnectReport {
    /// How long the connect call took, start-up excluded.
    elapsed: Duration,
    /// `ok`, or the `std::io::ErrorKind` the call failed with.
    outcome: String,
}

/// Finds and parses the probe's connect report in its stderr.
fn probe_connect_report(stderr: &str) -> Option<ConnectReport> {
    let rest = stderr
        .lines()
        .find_map(|line| line.strip_prefix("connect_probe: connect_elapsed_us="))?;
    let (micros, outcome) = rest.split_once(" outcome=")?;
    Some(ConnectReport {
        elapsed: Duration::from_micros(micros.parse().ok()?),
        outcome: outcome.trim().to_string(),
    })
}

#[test]
fn probe_connect_report_parses_the_probe_line() {
    let stderr = "noise\nconnect_probe: connect_elapsed_us=1234 outcome=ConnectionRefused\nError: Os { code: 61 }\n";
    assert_eq!(
        probe_connect_report(stderr),
        Some(ConnectReport {
            elapsed: Duration::from_micros(1234),
            outcome: "ConnectionRefused".to_string(),
        })
    );
    assert_eq!(probe_connect_report("Error: no report"), None);
    assert_eq!(
        probe_connect_report("connect_probe: connect_elapsed_us=x outcome=ok"),
        None
    );
}

/// What one connection to `listener` sent, or `None` when nothing connected.
///
/// Await it only after the probe has exited: the future is lazy, so the
/// listener just queues the probe's connection (and its payload, closed by the
/// probe's exit) in the kernel backlog until then, and `ACCEPT_TIMEOUT` bounds
/// only the wait for a connection that already happened. Spawning it before
/// the probe would start the timeout before the probe connects; a probe slowed
/// by a loaded host then finds the listener already closed and gets
/// `ECONNREFUSED`.
async fn capture_one(listener: TcpListener) -> Option<Vec<u8>> {
    let accept = async move {
        let (mut stream, _) = listener.accept().await.ok()?;
        let mut data = Vec::new();
        stream.read_to_end(&mut data).await.ok()?;
        Some(data)
    };

    tokio::time::timeout(ACCEPT_TIMEOUT, accept).await.ok().flatten()
}

async fn run_probe(dest_addr: SocketAddr, payload: &str, rule: Option<&str>) -> Output {
    run_probe_with_args(dest_addr, payload, rule, &[]).await
}

async fn run_probe_with_args(
    dest_addr: SocketAddr,
    payload: &str,
    rule: Option<&str>,
    extra_args: &[&str],
) -> Output {
    run_probe_with_env(dest_addr, payload, rule, extra_args, &[]).await
}

async fn run_probe_with_env(
    dest_addr: SocketAddr,
    payload: &str,
    rule: Option<&str>,
    extra_args: &[&str],
    extra_env: &[(&str, &str)],
) -> Output {
    let helper = connect_probe_path();
    // `shim` is only consumed on linux/macos where the shim is injected
    // via LD_PRELOAD / DYLD_INSERT_LIBRARIES; on Windows the shim ships
    // in a separate DLL install and no env var carries its path.
    #[cfg_attr(
        not(any(target_os = "linux", target_os = "macos")),
        allow(unused_variables)
    )]
    let shim = ah_command_trace_e2e_tests::find_shim_path();
    let mut command = Command::new(helper);
    command
        .args(extra_args)
        .arg(dest_addr.to_string())
        .arg(payload)
        .env_remove("AH_CMDTRACE_SOCKET")
        .env_remove("AH_CMDTRACE_LOG")
        .env_remove("AH_CMDTRACE_CONNECT_REDIRECTS")
        .env_remove("AH_CMDTRACE_CONNECT_REDIRECT_FAIL_CLOSED")
        .env_remove("AH_CMDTRACE_CONNECT_REDIRECT_LOG")
        .envs(extra_env.iter().copied());

    #[cfg(target_os = "linux")]
    command.env("LD_PRELOAD", shim);

    #[cfg(target_os = "macos")]
    command.env("DYLD_INSERT_LIBRARIES", shim);

    if let Some(rule) = rule {
        command.env("AH_CMDTRACE_CONNECT_REDIRECTS", rule);
    }

    tokio::time::timeout(CHILD_TIMEOUT, command.output())
        .await
        .expect("connect_probe timed out")
        .expect("run connect_probe")
}

fn connect_probe_path() -> PathBuf {
    let exe = std::env::current_exe().expect("current test executable");
    let deps_dir = exe.parent().expect("test executable parent");
    let profile_dir = deps_dir.parent().expect("profile directory");
    let name = if cfg!(windows) {
        "connect_probe.exe"
    } else {
        "connect_probe"
    };
    profile_dir.join(name)
}
