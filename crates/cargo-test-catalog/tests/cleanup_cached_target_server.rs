// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Regression coverage for crash cleanup of modern daemons built in the
//! configured Cargo artifact cache.

#![cfg(unix)]

use ah_process_output::{ReliableOutput, ReliableWaitWithOutput};
use anyhow::{Context, Result};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .expect("cargo-test-catalog is nested below the workspace root")
}

fn worktree_hash(root: &Path) -> Result<String> {
    let mut child = Command::new("md5sum")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .context("spawn md5sum")?;
    child
        .stdin
        .take()
        .context("md5sum stdin was unavailable")?
        .write_all(root.as_os_str().as_encoded_bytes())
        .context("write workspace path to md5sum")?;
    let output = child.reliable_wait_with_output().context("wait for md5sum")?;
    anyhow::ensure!(output.status.success(), "md5sum failed: {output:?}");
    Ok(String::from_utf8(output.stdout)
        .context("md5sum output is UTF-8")?
        .chars()
        .take(8)
        .collect())
}

fn unique_log_path(root: &Path) -> PathBuf {
    let directory = root.join("target/test-logs/cargo-test-catalog");
    fs::create_dir_all(&directory).expect("create test log directory");
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock is after the Unix epoch")
        .as_nanos();
    directory.join(format!(
        "cleanup-cached-target-server-{}-{nonce}.log",
        std::process::id()
    ))
}

fn failure_hint(path: &Path) -> String {
    let size = fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0);
    format!("log={} size={size} bytes", path.display())
}

fn run_regression(root: &Path, log_path: &Path) -> Result<()> {
    let temp = tempfile::tempdir().context("create cleanup fixture root")?;
    let hash = worktree_hash(root)?;
    // Exercise the same relative CARGO_TARGET_DIR spelling accepted by the
    // test wrapper. The cleanup script must resolve it against the worktree,
    // including when the cache path contains whitespace.
    let target_root_input = PathBuf::from("target/test-runtime/shared cargo target");
    let target_root = root.join(&target_root_input);
    let cached_ah = target_root.join("debug/ah");
    let fixture = temp.path().join("processes.txt");
    let owned_log = format!("/home/test/.aht-{hash}/run-123/.tmp-loop/ah-home/daemon.log");
    let sibling_run_log = format!("/home/test/.aht-{hash}/run-1234/.tmp-loop/ah-home/daemon.log");
    let other_hash_log = "/home/test/.aht-deadbeef/run-123/.tmp-loop/ah-home/daemon.log";
    fs::write(
        &fixture,
        format!(
            "111 1 {} --log-file {owned_log} server start --acp-uds /tmp/private.sock --no-access-point-loop\n\
             112 1 {} --log-file {sibling_run_log} server start --no-access-point-loop\n\
             222 1 {} --log-file {other_hash_log} server start --no-access-point-loop\n\
             333 1 /home/test/other-cache/debug/ah --log-file {owned_log} server start --no-access-point-loop\n\
             444 1 {} server start --no-access-point-loop\n\
             555 1 /home/test/.aht-{hash}/run-123/.tmp-loop/bin/scripted-agent --execute apply-edits\n\
             556 1 /home/test/.aht-{hash}/run-123/.tmp-loop/bin/amp --execute apply-edits\n\
             557 1 /home/test/.aht-{hash}/run-123/.tmp-loop/rest-server-bin/ah-rest-server --bind 127.0.0.1:45123\n\
             666 1 /home/test/.aht-deadbeef/run-123/.tmp-loop/bin/scripted-agent --execute unrelated\n\
             667 1 /home/test/.aht-{hash}/run-1234/.tmp-loop/bin/amp --execute unrelated\n\
             777 1 {} agent record --repo /home/test/.aht-{hash}/run-123/.tmp-loop/workspace --out-file /home/test/.aht-{hash}/run-123/.tmp-loop/run.ahr -- scripted-agent\n",
            cached_ah.display(),
            cached_ah.display(),
            cached_ah.display(),
            cached_ah.display(),
            cached_ah.display(),
        ),
    )
    .context("write process fixture")?;

    let output = Command::new(root.join("scripts/cleanup-test-processes.sh"))
        .arg("cached-modern-server-regression")
        .env("AH_TEST_WORKTREE_ROOT", root)
        .env("AH_TEST_CLEANUP_PS_FIXTURE", &fixture)
        .env("AH_TEST_CLEANUP_DRY_RUN", "1")
        .env("AH_TEST_TMPDIR", format!("/home/test/.aht-{hash}/run-123"))
        .env("CARGO_TARGET_DIR", &target_root_input)
        .current_dir(root)
        .reliable_output()
        .context("run cleanup-test-processes dry run")?;
    fs::write(
        log_path,
        format!(
            "fixture={}\ntarget_root_input={}\ntarget_root_resolved={}\nsibling_run_log={}\nstatus={}\n\n--- fixture ---\n{}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            fixture.display(),
            target_root_input.display(),
            target_root.display(),
            sibling_run_log,
            output.status,
            fs::read_to_string(&fixture).unwrap_or_default(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        ),
    )
    .context("write full cleanup regression log")?;

    let stderr = String::from_utf8_lossy(&output.stderr);
    anyhow::ensure!(output.status.success(), "cleanup command failed");
    let prefix =
        "Cleaning stale Agent Harbor test processes during cached-modern-server-regression: ";
    let selected = stderr
        .lines()
        .find_map(|line| line.strip_prefix(prefix))
        .context("cleanup output did not report selected process identities")?
        .split_whitespace()
        .collect::<Vec<_>>();
    anyhow::ensure!(
        selected == ["111", "555", "556", "557", "777"],
        "cleanup selected {selected:?}, expected only the exact-run cached daemon, provider shims, private REST server, and recorder"
    );
    Ok(())
}

#[test]
fn cleanup_claims_private_modern_server_from_configured_cargo_target() {
    let root = workspace_root();
    let log_path = unique_log_path(&root);
    fs::write(
        &log_path,
        "test=cleanup_claims_private_modern_server_from_configured_cargo_target\n",
    )
    .expect("create unique cleanup regression log");
    if let Err(error) = run_regression(&root, &log_path) {
        let _ = fs::OpenOptions::new()
            .append(true)
            .open(&log_path)
            .and_then(|mut log| writeln!(log, "failure={error:#}"));
        panic!("{}", failure_hint(&log_path));
    }
}
