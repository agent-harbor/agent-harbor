// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! For a test that measures or changes its whole process (its descriptor
//! count, its descriptor limit): run it in a process of its own.

use ah_process_output::ReliableOutput;
/// Set in the child [`isolated`] starts.
const ALONE_ENV: &str = "_AH_TEST_IN_A_PROCESS_OF_ITS_OWN";

/// Whether the calling test, `name` in the module `module` (its
/// `module_path!()`), already runs in a process of its own: under nextest,
/// which runs every test in one, or in the child this starts. Otherwise this
/// runs the test alone in a child process of the same test binary, asserts
/// that it passed, and returns `false`, so the caller returns at once. The
/// test is never skipped.
pub(crate) fn isolated(module: &str, name: &str) -> bool {
    if std::env::var_os(ALONE_ENV).is_some()
        || std::env::var("NEXTEST_EXECUTION_MODE").is_ok_and(|mode| mode == "process-per-test")
    {
        return true;
    }
    // The test's path in the binary, without the crate's name.
    let module = module.split_once("::").map_or("", |(_, rest)| rest);
    let path = format!("{module}::{name}");
    let output = std::process::Command::new(std::env::current_exe().expect("the test binary"))
        .args([path.as_str(), "--exact", "--test-threads=1"])
        .env(ALONE_ENV, "1")
        .reliable_output()
        .expect("run the test alone");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{path}, run alone, failed: {}\n{stdout}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    // A path that names no test runs none and succeeds: that must not pass.
    assert!(
        stdout.contains("test result: ok. 1 passed"),
        "{path} did not run alone:\n{stdout}"
    );
    false
}
