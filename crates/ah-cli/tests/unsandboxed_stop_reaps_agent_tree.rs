// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Real CLI launch, recorder and session stop without a sandbox. The Python
//! vendor fixture makes fork/setsid and TERM resistance deterministic; it
//! replaces only the vendor protocol, never AH supervision or OS processes.
#![cfg(target_os = "linux")]

fn run(mode: &str) {
    use std::io::Write;
    let logs = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("unsandboxed-stop");
    std::fs::create_dir_all(&logs).unwrap();
    let output = std::process::Command::new("python3")
        .args([
            "-c",
            include_str!("fixtures/unsandboxed_process_tree.py"),
            env!("CARGO_BIN_EXE_ah"),
            mode,
        ])
        .env("TREE_ARTIFACTS", &logs)
        .output()
        .expect("run process-tree integration fixture");
    let log = tempfile::Builder::new()
        .prefix("unsandboxed-stop-")
        .suffix(".log")
        .tempfile_in(&logs)
        .unwrap();
    let (mut log, path) = log.keep().unwrap();
    log.write_all(&output.stdout).unwrap();
    log.write_all(&output.stderr).unwrap();
    assert!(
        output.status.success(),
        "log={} ({} bytes)",
        path.display(),
        log.metadata().unwrap().len()
    );
}

#[test]
fn unsandboxed_native_stop_reaps_agent_tree() {
    run("native");
}

#[test]
fn unsandboxed_acp_stop_reaps_agent_tree() {
    run("acp");
}
