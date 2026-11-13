// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Real CLI launch, recorder and session stop without a sandbox. The Python
//! vendor fixture makes fork/setsid and TERM resistance deterministic; it
//! replaces only the vendor protocol, never AH supervision or OS processes.
#![cfg(target_os = "linux")]

use ah_process_output::ReliableOutput;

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
        .reliable_output()
        .expect("run process-tree integration fixture");
    let log = tempfile::Builder::new()
        .prefix("unsandboxed-stop-")
        .suffix(".log")
        .tempfile_in(&logs)
        .unwrap();
    let (mut log, path) = log.keep().unwrap();
    log.write_all(&output.stdout).unwrap();
    log.write_all(&output.stderr).unwrap();
    if !output.status.success() {
        // The fixture's own account of what went wrong goes in the message,
        // not just the path to it. `CARGO_TARGET_TMPDIR` is not among the
        // directories CI uploads (`test-logs`, `nextest`, `ah-report`), so on
        // a runner this assertion used to name a file nobody could open: a
        // failure that reported only its own existence. It is small -- 718
        // bytes on run 41772877444 -- and bounded here in case it is not.
        let captured = String::from_utf8_lossy(&output.stdout).into_owned()
            + &String::from_utf8_lossy(&output.stderr);
        let tail = if captured.len() > 8000 {
            format!(
                "... (first {} of {} bytes elided)\n{}",
                captured.len() - 8000,
                captured.len(),
                &captured[captured.len() - 8000..]
            )
        } else {
            captured
        };
        panic!(
            "the process-tree fixture failed in {mode} mode: {status}\nlog={path} ({len} bytes)\n\
             ---- fixture output ----\n{tail}",
            mode = mode,
            status = output.status,
            path = path.display(),
            len = log.metadata().unwrap().len(),
        );
    }
}

#[test]
fn unsandboxed_native_stop_reaps_agent_tree() {
    run("native");
}

#[test]
fn unsandboxed_acp_stop_reaps_agent_tree() {
    run("acp");
}
