// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Judging a re-run of this unit-test binary.
//!
//! Some tests re-run *themselves* (one test, by its full name, with `--exact`)
//! in another environment — the namespace tests run their inner half inside
//! a fresh user + PID + mount namespace. libtest exits successfully when
//! `--exact` selects **nothing** ("running 0 tests … 0 passed"), so a test
//! renamed without updating the name it re-runs would pass vacuously: the
//! inner half would never execute. [`exactly_one_passed`] (in `test_log`, so
//! every re-running test can use it) closes that gap by reading libtest's own
//! console output: the named test must have run, and the run must report
//! exactly one passed test and nothing else. These are its tests.
//!
//! Not under `namespace::` on purpose: these tests need no namespaces, so
//! they run in every job (the namespace tests run only where unprivileged
//! user namespaces are verified).

use ah_process_output::ReliableWaitWithOutput;
use std::time::Duration;

use crate::test_log::{ensure, exactly_one_passed, logged};

/// This module's path inside the crate (`process::tests::inner_run`), as
/// libtest names the tests in it.
fn module() -> &'static str {
    let module = module_path!();
    module.split_once("::").map_or(module, |(_, rest)| rest)
}

/// Run this test binary on `test` exactly as `namespace.rs` re-runs a test
/// (`--exact --nocapture --test-threads=1`), without a namespace; return
/// whether it exited successfully and its combined output.
fn rerun(test: &str) -> Result<(bool, String), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let child = std::process::Command::new(exe)
        .args([test, "--exact", "--nocapture", "--test-threads=1"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let pid = child.id();
    // Collect the output on another thread (draining both pipes while the
    // child runs), and give up after a generous allowance for a loaded
    // machine; the run takes milliseconds.
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(child.reliable_wait_with_output());
    });
    let output = match receiver.recv_timeout(Duration::from_secs(120)) {
        Ok(output) => output.map_err(|e| e.to_string())?,
        Err(_) => return Err(format!("the re-run of {test} (pid {pid}) did not finish")),
    };
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok((output.status.success(), text))
}

/// The test the acceptance case re-runs. It only has to pass.
#[test]
fn a_re_run_target_that_passes() {
    logged("a_re_run_target_that_passes", |_| Ok(()));
}

/// The vacuous pass is real, and the judge rejects it: a re-run naming a test
/// that does not exist (a stale name after a rename) selects nothing, and
/// libtest still exits successfully — the exit status alone would call it a
/// pass.
#[test]
fn a_re_run_that_selects_no_test_is_rejected() {
    logged("a_re_run_that_selects_no_test_is_rejected", |log| {
        let test = format!("{}::a_test_renamed_away", module());
        let (succeeded, output) = rerun(&test)?;
        log.line(format!("re-run of {test}: success {succeeded}\n{output}"));
        let judged = exactly_one_passed(&output, &test);
        log.line(format!("judged: {judged:?}"));
        ensure!(
            log,
            succeeded,
            "libtest no longer exits successfully for an empty selection; the judge still \
             applies, but this test's premise changed"
        );
        ensure!(
            log,
            output.lines().any(|line| line == "running 0 tests"),
            "the stale name selected a test"
        );
        ensure!(log, judged.is_err(), "an empty selection was accepted");
        Ok(())
    });
}

/// The judge accepts a real re-run of exactly the named test, and rejects
/// the same output judged against another name.
#[test]
fn a_re_run_of_exactly_the_named_test_is_accepted() {
    logged("a_re_run_of_exactly_the_named_test_is_accepted", |log| {
        let test = format!("{}::a_re_run_target_that_passes", module());
        let (succeeded, output) = rerun(&test)?;
        log.line(format!("re-run of {test}: success {succeeded}\n{output}"));
        let judged = exactly_one_passed(&output, &test);
        log.line(format!("judged: {judged:?}"));
        ensure!(log, succeeded, "the re-run failed");
        ensure!(log, judged.is_ok(), "a real one-test run was rejected");
        let other = format!("{}::another_test", module());
        ensure!(
            log,
            exactly_one_passed(&output, &other).is_err(),
            "the run was accepted for a test that did not run"
        );
        Ok(())
    });
}

/// The judge's rules on synthetic libtest output: zero, two, failed, ignored
/// or missing summaries are rejected.
#[test]
fn the_judge_requires_one_passed_test_and_nothing_else() {
    logged(
        "the_judge_requires_one_passed_test_and_nothing_else",
        |log| {
            let name = "process::tests::namespace::x";
            let run = |running: &str, line: &str, summary: &str| {
                format!("\n{running}\n{line}\n\n{summary}\n\n")
            };
            let ok_line = format!("test {name} ... ok");
            let cases: Vec<(&str, String, bool)> = vec![
                (
                    "one passed",
                    run(
                        "running 1 test",
                        &ok_line,
                        "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 9 filtered out; \
                     finished in 0.01s",
                    ),
                    true,
                ),
                (
                    "zero selected",
                    run(
                        "running 0 tests",
                        "",
                        "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 10 filtered \
                     out; finished in 0.00s",
                    ),
                    false,
                ),
                (
                    "two passed",
                    run(
                        "running 2 tests",
                        &ok_line,
                        "test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 8 filtered out; \
                     finished in 0.01s",
                    ),
                    false,
                ),
                (
                    "ignored",
                    run(
                        "running 1 test",
                        &format!("test {name} ... ignored"),
                        "test result: ok. 0 passed; 0 failed; 1 ignored; 0 measured; 9 filtered out; \
                     finished in 0.00s",
                    ),
                    false,
                ),
                (
                    "failed",
                    run(
                        "running 1 test",
                        &format!("test {name} ... FAILED"),
                        "test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 9 filtered \
                     out; finished in 0.01s",
                    ),
                    false,
                ),
                (
                    "another test ran",
                    run(
                        "running 1 test",
                        "test process::tests::namespace::y ... ok",
                        "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 9 filtered out; \
                     finished in 0.01s",
                    ),
                    false,
                ),
                ("no summary", run("running 1 test", &ok_line, ""), false),
                (
                    "two summaries",
                    format!(
                        "{}{}",
                        run(
                            "running 1 test",
                            &ok_line,
                            "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 9 \
                         filtered out; finished in 0.01s"
                        ),
                        "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; \
                     finished in 0.00s\n"
                    ),
                    false,
                ),
                (
                    "no running line",
                    run(
                        "",
                        &ok_line,
                        "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 9 filtered out; \
                     finished in 0.01s",
                    ),
                    false,
                ),
                (
                    "one running, none passed",
                    run(
                        "running 1 test",
                        &ok_line,
                        "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 9 filtered out; \
                     finished in 0.01s",
                    ),
                    false,
                ),
                (
                    "an ok summary that counts a failure",
                    run(
                        "running 1 test",
                        &ok_line,
                        "test result: ok. 1 passed; 1 failed; 0 ignored; 0 measured; 9 filtered out; \
                     finished in 0.01s",
                    ),
                    false,
                ),
            ];
            for (case, output, accept) in cases {
                let judged = exactly_one_passed(&output, name);
                ensure!(
                    log,
                    judged.is_ok() == accept,
                    "case `{case}`: expected accept={accept}, judged {judged:?}"
                );
            }
            Ok(())
        },
    );
}
