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
const CHILD_TIMEOUT: Duration = Duration::from_secs(10);

#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[tokio::test]
async fn shim_redirects_configured_tcp_connect_to_local_listener() {
    let dest_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind destination listener");
    let redirect_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind redirect listener");
    let dest_addr = dest_listener.local_addr().expect("destination local_addr");
    let redirect_addr = redirect_listener.local_addr().expect("redirect local_addr");
    let payload = format!("redirected-{}", std::process::id());

    let dest_capture = tokio::spawn(capture_one(dest_listener));
    let redirect_capture = tokio::spawn(capture_one(redirect_listener));

    let rule = format!("{dest_addr}={redirect_addr}");
    let output = run_probe(dest_addr, &payload, Some(&rule)).await;
    assert!(
        output.status.success(),
        "connect_probe failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let dest_seen = dest_capture.await.expect("destination capture task");
    let redirect_seen = redirect_capture.await.expect("redirect capture task");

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

    let dest_capture = tokio::spawn(capture_one(dest_listener));
    let redirect_capture = tokio::spawn(capture_one(redirect_listener));

    let rule = format!("{dest_addr}={redirect_addr}");
    let output = run_probe_with_args(dest_addr, &payload, Some(&rule), &["--connectx"]).await;
    assert!(
        output.status.success(),
        "connect_probe --connectx failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let dest_seen = dest_capture.await.expect("destination capture task");
    let redirect_seen = redirect_capture.await.expect("redirect capture task");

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

    let dest_capture = tokio::spawn(capture_one(dest_listener));
    let redirect_capture = tokio::spawn(capture_one(redirect_listener));

    let output = run_probe(dest_addr, &payload, None).await;
    assert!(
        output.status.success(),
        "connect_probe failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let dest_seen = dest_capture.await.expect("destination capture task");
    let redirect_seen = redirect_capture.await.expect("redirect capture task");

    assert_eq!(dest_seen.as_deref(), Some(payload.as_bytes()));
    assert_eq!(redirect_seen, None);
}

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
        .env_remove("AH_CMDTRACE_CONNECT_REDIRECTS");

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
