// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Run a test body under a chosen umask without touching the umask of the
//! test process.
//!
//! A test of a mode this crate sets must run under a umask that would expose
//! a missing one: under the usual `0o022` a directory created with the default
//! mode comes out `0755`, and under a developer's `0o077` it comes out `0700`,
//! which hides the defect entirely. So the body runs under the most permissive
//! umask, where anything this crate leaves to the default is visibly
//! world-accessible, or under a restrictive one, where an owner bit it
//! forgets to restore is visibly missing.
//!
//! `umask(2)` is process-wide. Under a plain `cargo test` every test of the
//! crate shares one process, so a test that changed it would change the modes
//! of everything the other tests create meanwhile. The body therefore runs in
//! a child copy of the test binary that runs only that test (the same scheme
//! as `ah-recorder`'s `permissive_umask_test`).

use ah_process_output::ReliableOutput as _;
use std::path::PathBuf;
use std::process::Command;

use crate::test_utils::TestLog;

/// Names the test the child runs; set only in the child.
const CHILD_ENV: &str = "AH_CREDENTIALS_UMASK_TEST";
/// The umask the child sets, in octal.
const UMASK_ENV: &str = "AH_CREDENTIALS_UMASK_TEST_UMASK";
/// A file the child writes once `body` returned.
const DONE_ENV: &str = "AH_CREDENTIALS_UMASK_TEST_DONE";

/// The most permissive umask: whatever is created with the default mode is
/// readable and writable by everyone.
pub(crate) const PERMISSIVE: u32 = 0o000;

/// A restrictive umask that also takes the owner's write and execute bits
/// away: whatever is created with an explicit mode loses them unless the mode
/// is set again afterwards.
pub(crate) const OWNER_NARROWING: u32 = 0o377;

/// Run `body` with the umask `umask` in a child process that runs only the
/// test `test_path` (its full path within the crate, as `--exact` takes it).
/// The test calls this from its own body: in the child the call runs `body`,
/// in the parent it spawns the child, keeps its output in `log`, and requires
/// that `body` ran to completion.
pub(crate) fn run_under_umask(log: &TestLog, test_path: &str, umask: u32, body: impl FnOnce()) {
    if std::env::var(CHILD_ENV).as_deref() == Ok(test_path) {
        let requested = std::env::var(UMASK_ENV).expect("the parent names the umask");
        let requested = u32::from_str_radix(&requested, 8).expect("an octal umask");
        // SAFETY: `umask` only swaps a per-process value; this process runs
        // this one test only.
        unsafe { libc::umask(requested as libc::mode_t) };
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
        .env(UMASK_ENV, format!("{umask:o}"))
        .env(DONE_ENV, &done)
        .reliable_output()
        .expect("spawn the umask child");
    log.append(format!(
        "umask {umask:03o} child of {test_path}: {:?}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    ));
    assert!(
        output.status.success() && done.exists(),
        "the umask {umask:03o} child for {test_path} failed (status {:?}, ran to completion: {}); \
         its output is in {}",
        output.status,
        done.exists(),
        log.path().display(),
    );
}

/// The permission bits of `path` itself (`lstat(2)`), with the file-type bits
/// masked off.
pub(crate) fn mode_of(path: &std::path::Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::symlink_metadata(path)
        .unwrap_or_else(|error| panic!("stat {}: {error}", path.display()))
        .permissions()
        .mode()
        & 0o7777
}
