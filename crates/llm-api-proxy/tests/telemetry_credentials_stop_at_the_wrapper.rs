// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The telemetry vendors' credentials stop at `raw-tls-mitm-launch`, which
//! exports, and do not reach the agent it starts (OpenTelemetry export M8,
//! specs/OpenTelemetry-Observability-Export.md § "Exporter Lifecycle"): the
//! child's `/proc/<pid>/environ` holds neither the presets' defaults nor a
//! variable the inherited table names, while the wrapper's own still holds them.
//! The real binary and a real child (`sleep`); no mock. The command-trace shim is
//! an empty file, as in `shield_secrets_file_launch.rs`.

#![cfg(target_os = "linux")]

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const VALUE: &str = "telemetry-vendor-credential-value-5d2e";

/// The direct children of `pid`, read from `/proc/<pid>/stat`.
fn children_of(pid: u32) -> Vec<u32> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir("/proc").unwrap().flatten() {
        let Some(id) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        let parent = stat.rsplit_once(')').and_then(|(_, rest)| rest.split_whitespace().nth(1));
        if parent.and_then(|p| p.parse::<u32>().ok()) == Some(pid) {
            found.push(id);
        }
    }
    found
}

#[test]
fn telemetry_credentials_stop_at_the_wrapper() {
    let work = tempfile::tempdir().unwrap();
    let shim = work.path().join("no-shim.so");
    std::fs::write(&shim, b"").unwrap();
    // A disabled table, so the wrapper starts no exporter: what is under test is
    // what reaches the child, not the export.
    let table = r#"{"enabled":false,"preset":"custom","endpoint":"http://127.0.0.1:9","api_key_env":"OUR_TABLE_API_KEY","headers_env":{"x-our-team":"OUR_TABLE_HEADER"}}"#;
    let credentials = [
        "LANGFUSE_PUBLIC_KEY",
        "LANGFUSE_SECRET_KEY",
        "DD_API_KEY",
        "HONEYCOMB_API_KEY",
        "OUR_TABLE_API_KEY",
        "OUR_TABLE_HEADER",
    ];
    let mut command = Command::new(env!("CARGO_BIN_EXE_llm-api-proxy"));
    command
        .args(["raw-tls-mitm-launch", "--origin", "127.0.0.1:8443"])
        .args(["--route", "api.example.invalid=https://127.0.0.1:9"])
        .arg("--out-dir")
        .arg(work.path().join("out"))
        .arg("--shim")
        .arg(&shim)
        .args(["--", "sleep", "60"])
        .env_remove("AH_THIRD_PARTY_GRANT")
        .env("AH_TELEMETRY_OTEL", table)
        .env("AH_M8_KEPT_MARKER", "kept-marker")
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    for name in credentials {
        command.env(name, VALUE);
    }
    let mut proxy = command.spawn().expect("the proxy runs");
    let pid = proxy.id();

    let deadline = Instant::now() + Duration::from_secs(20);
    let mut child = None;
    while Instant::now() < deadline {
        child = children_of(pid).into_iter().next();
        if child.is_some() {
            break;
        }
        if let Some(status) = proxy.try_wait().unwrap() {
            let mut err = String::new();
            std::io::Read::read_to_string(proxy.stderr.as_mut().unwrap(), &mut err).unwrap();
            panic!("the proxy ended before its child ran: {status}: {err}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let Some(child) = child else {
        let _ = proxy.kill();
        let _ = proxy.wait();
        panic!("vacuity guard: the proxy started no child within 20 s");
    };
    let read = |process: u32| {
        std::fs::read(format!("/proc/{process}/environ"))
            .map(|bytes| String::from_utf8_lossy(&bytes).replace('\0', "\n"))
            .unwrap_or_default()
    };
    let (wrapper_environ, child_environ) = (read(pid), read(child));
    let _ = Command::new("kill").arg(child.to_string()).status();
    let _ = proxy.kill();
    let _ = proxy.wait();

    assert!(
        child_environ.contains("AH_M8_KEPT_MARKER=kept-marker"),
        "vacuity guard: the child's environment was read:\n{child_environ}"
    );
    for name in credentials {
        assert!(
            wrapper_environ.contains(&format!("{name}={VALUE}")),
            "vacuity guard: the wrapper, which exports, holds {name}"
        );
    }
    assert!(
        !child_environ.contains(VALUE),
        "the agent inherits a telemetry vendor credential:\n{child_environ}"
    );
}
