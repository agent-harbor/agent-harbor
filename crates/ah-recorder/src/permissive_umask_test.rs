// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Run a test body under the most permissive umask (`0o000`) without
//! touching the umask of the test process.
//!
//! `umask(2)` is process-wide. Under a plain `cargo test` every test in the
//! crate shares one process, so a test that changed it would change the modes
//! of everything the other tests create meanwhile. The body therefore runs in
//! a child copy of the test binary that runs only that test.

use ah_process_output::ReliableOutput;
use std::path::PathBuf;
use std::process::Command;

const CHILD_ENV: &str = "AH_RECORDER_PERMISSIVE_UMASK_TEST";
const DONE_ENV: &str = "AH_RECORDER_PERMISSIVE_UMASK_TEST_DONE";

/// Run `body` with the umask `0o000` in a child process running only the test
/// `test_path` (its full path within the crate, as `--exact` takes it). The
/// test calls this from its own body; in the child the call runs `body`, in
/// the parent it spawns the child and requires that `body` ran to completion.
pub(crate) fn run_under_permissive_umask(test_path: &str, body: impl FnOnce()) {
    if std::env::var(CHILD_ENV).as_deref() == Ok(test_path) {
        // SAFETY: `umask` only swaps a per-process value; this process runs
        // this one test only.
        unsafe { libc::umask(0o000) };
        body();
        let done = std::env::var_os(DONE_ENV).expect("the parent names the done marker");
        std::fs::write(PathBuf::from(done), b"done").expect("write the done marker");
        return;
    }
    let marker_dir = tempfile::tempdir().expect("marker dir");
    let done = marker_dir.path().join("done");
    let output = Command::new(std::env::current_exe().expect("current_exe"))
        .args(["--exact", test_path, "--nocapture", "--test-threads=1"])
        .env(CHILD_ENV, test_path)
        .env(DONE_ENV, &done)
        .reliable_output()
        .expect("spawn the permissive-umask child");
    assert!(
        output.status.success() && done.exists(),
        "the permissive-umask child for {test_path} failed (status {:?}, ran to completion: {}):\nstdout:\n{}\nstderr:\n{}",
        output.status,
        done.exists(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}
