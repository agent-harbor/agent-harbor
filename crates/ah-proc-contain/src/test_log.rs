// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unique per-test logs for this crate's unit tests (AGENTS.md "Test writing
//! guidelines"): the full output goes to
//! `target/test-logs/ah-proc-contain/<test>-<pid>-<nanos>.log`; a passing test
//! prints nothing; a failing one panics with only the log path and size.
//!
//! Bodies return `Result<(), String>` instead of panicking, so the failure
//! detail lands in the log rather than on the console.

use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// One test's log.
pub(crate) struct UnitLog {
    path: PathBuf,
    file: Mutex<File>,
}

impl UnitLog {
    fn create(name: &str) -> Result<Self, String> {
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-proc-contain");
        std::fs::create_dir_all(&directory)
            .map_err(|e| format!("create test log directory: {e}"))?;
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let path = directory.join(format!("{name}-{}-{stamp}.log", std::process::id()));
        let file = File::options()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|e| format!("create unique test log: {e}"))?;
        Ok(Self {
            path,
            file: Mutex::new(file),
        })
    }

    /// Append one line.
    pub(crate) fn line(&self, text: impl AsRef<str>) {
        let mut file = self.file.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = writeln!(file, "{}", text.as_ref());
    }
}

/// Run a unit-test body with a unique log.
pub(crate) fn logged(name: &str, body: impl FnOnce(&UnitLog) -> Result<(), String>) {
    let log = match UnitLog::create(name) {
        Ok(log) => log,
        Err(error) => panic!("test log unavailable: {error}"),
    };
    log.line(format!("test: {name}"));
    match body(&log) {
        Ok(()) => log.line("result: ok"),
        Err(message) => {
            log.line(format!("FAILED: {message}"));
            let size = std::fs::metadata(&log.path).map_or(0, |m| m.len());
            panic!("full log: {} ({size} bytes)", log.path.display());
        }
    }
}

/// The judge of a re-run of this unit-test binary (one test, by its full
/// name, with `--exact`): libtest exits successfully when `--exact` selects
/// **nothing**, so a re-running test whose target was renamed would pass
/// vacuously on the exit status alone. The same judge as `ah-plugin-host`'s
/// (`test_log::exactly_one_passed` there), which this crate's walker tests
/// came from; tested in [`tests`] below.
///
/// `Ok` when `output` — libtest's console output of a run of `test` with
/// `--exact` — shows that `test` ran and that the run passed exactly one test
/// and failed or ignored none. The error names what was found instead.
pub(crate) fn exactly_one_passed(output: &str, test: &str) -> Result<(), String> {
    let summaries: Vec<&str> =
        output.lines().filter(|line| line.starts_with("test result: ")).collect();
    let [summary] = summaries.as_slice() else {
        return Err(format!(
            "expected one libtest summary line, found {}",
            summaries.len()
        ));
    };
    // `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 52
    // filtered out; finished in 0.01s` — each count is the number right
    // before its label.
    let count = |label: &str| -> Option<u64> {
        summary.split(';').find_map(|part| {
            part.trim().strip_suffix(label)?.trim_end().rsplit(' ').next()?.parse().ok()
        })
    };
    let (passed, failed, ignored) = (count("passed"), count("failed"), count("ignored"));
    if !summary.starts_with("test result: ok.")
        || passed != Some(1)
        || failed != Some(0)
        || ignored != Some(0)
    {
        return Err(format!(
            "the run did not pass exactly one test: {summary:?} (passed {passed:?}, failed \
             {failed:?}, ignored {ignored:?})"
        ));
    }
    if !output.lines().any(|line| line == "running 1 test") {
        return Err("libtest did not report `running 1 test`".to_owned());
    }
    let started = format!("test {test} ... ");
    if !output.lines().any(|line| line.starts_with(&started)) {
        return Err(format!("`{test}` is not the test that ran"));
    }
    Ok(())
}

/// The name libtest gives unit test `name` of module `module` (its
/// `module_path!()`): the module path without the crate name.
fn test_path(module: &str, name: &str) -> String {
    let path = module.split_once("::").map_or(module, |(_, rest)| rest);
    format!("{path}::{name}")
}

/// `Ok` when `output`, a [`rerun`] of test `name` of module `module`, shows
/// that exactly that test ran and passed and nothing else did
/// ([`exactly_one_passed`]). The exit status alone cannot say so: libtest
/// also exits successfully when `--exact` selects nothing.
pub(crate) fn ran_exactly_once(output: &str, module: &str, name: &str) -> Result<(), String> {
    exactly_one_passed(output, &test_path(module, name))
}

/// `Err` with a formatted message unless `condition` holds (after logging it).
/// The condition is evaluated exactly once.
macro_rules! ensure {
    ($log:expr, $condition:expr, $($message:tt)+) => {{
        let held: bool = $condition;
        let message = format!($($message)+);
        $log.line(format!("{} {}: {message}", if held { "ok" } else { "FAIL" }, stringify!($condition)));
        if !held {
            return Err(message);
        }
    }};
}
pub(crate) use ensure;

use std::{
    ffi::OsStr,
    process::ExitStatus,
    time::{Duration, Instant},
};
/// Run the unit test `name` of module `module` (its `module_path!()`) again,
/// alone, in a child process of this binary with `env` added. Waits at most
/// `timeout` (then kills it: status `None`) and returns the exit status and
/// everything the child printed; judge the output with [`ran_exactly_once`]
/// as well as the status.
pub(crate) fn rerun(
    module: &str,
    name: &str,
    env: &[(&str, &OsStr)],
    timeout: Duration,
) -> Result<(Option<ExitStatus>, String), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let test = test_path(module, name);
    let scratch = tempfile::tempdir().map_err(|e| e.to_string())?;
    let output = scratch.path().join("output");
    let file = std::fs::File::create(&output).map_err(|e| e.to_string())?;
    let mut command = std::process::Command::new(exe);
    command
        .args([test.as_str(), "--exact", "--nocapture", "--test-threads=1"])
        .stdin(std::process::Stdio::null())
        .stdout(file.try_clone().map_err(|e| e.to_string())?)
        .stderr(file);
    for (key, value) in env {
        command.env(key, value);
    }
    let mut child = command.spawn().map_err(|e| format!("rerun {test}: {e}"))?;
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            break Some(status);
        }
        if Instant::now() >= deadline {
            // This test's own child.
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let text = std::fs::read_to_string(&output).unwrap_or_default();
    Ok((status, text))
}

/// Judging a re-run of this unit-test binary: [`exactly_one_passed`] must
/// reject the vacuous pass libtest reports when `--exact` selects nothing,
/// and accept a real run of exactly the named test. The same cases as
/// `ah-plugin-host`'s `process::tests::inner_run`, through this crate's own
/// [`rerun`].
mod tests {
    use super::{exactly_one_passed, logged, ran_exactly_once, rerun};
    use std::time::Duration;

    /// The test the acceptance case re-runs. It only has to pass.
    #[test]
    fn a_re_run_target_that_passes() {
        logged("a_re_run_target_that_passes", |_| Ok(()));
    }

    /// The vacuous pass is real, and the judge rejects it: a re-run naming a
    /// test that does not exist (a stale name after a rename) selects nothing,
    /// and libtest still exits successfully — the exit status alone would call
    /// it a pass.
    #[test]
    fn a_re_run_that_selects_no_test_is_rejected() {
        logged("a_re_run_that_selects_no_test_is_rejected", |log| {
            let name = "a_test_renamed_away";
            let (status, output) = rerun(module_path!(), name, &[], Duration::from_secs(120))?;
            log.line(format!("re-run of {name}: {status:?}\n{output}"));
            let judged = ran_exactly_once(&output, module_path!(), name);
            log.line(format!("judged: {judged:?}"));
            ensure!(
                log,
                status.is_some_and(|status| status.success()),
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
            let name = "a_re_run_target_that_passes";
            let (status, output) = rerun(module_path!(), name, &[], Duration::from_secs(120))?;
            log.line(format!("re-run of {name}: {status:?}\n{output}"));
            let judged = ran_exactly_once(&output, module_path!(), name);
            log.line(format!("judged: {judged:?}"));
            ensure!(
                log,
                status.is_some_and(|status| status.success()),
                "the re-run failed"
            );
            ensure!(log, judged.is_ok(), "a real one-test run was rejected");
            ensure!(
                log,
                ran_exactly_once(&output, module_path!(), "another_test").is_err(),
                "the run was accepted for a test that did not run"
            );
            Ok(())
        });
    }

    /// The judge's rules on synthetic libtest output: zero, two, failed,
    /// ignored or missing summaries are rejected.
    #[test]
    fn the_judge_requires_one_passed_test_and_nothing_else() {
        logged(
            "the_judge_requires_one_passed_test_and_nothing_else",
            |log| {
                let name = "walk::tests::x";
                let run = |running: &str, line: &str, summary: &str| {
                    format!("\n{running}\n{line}\n\n{summary}\n\n")
                };
                let ok_line = format!("test {name} ... ok");
                let one_passed = "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; \
                                  9 filtered out; finished in 0.01s";
                let cases: Vec<(&str, String, bool)> = vec![
                    (
                        "one passed",
                        run("running 1 test", &ok_line, one_passed),
                        true,
                    ),
                    (
                        "zero selected",
                        run(
                            "running 0 tests",
                            "",
                            "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 10 \
                             filtered out; finished in 0.00s",
                        ),
                        false,
                    ),
                    (
                        "two passed",
                        run(
                            "running 2 tests",
                            &ok_line,
                            "test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 8 \
                             filtered out; finished in 0.01s",
                        ),
                        false,
                    ),
                    (
                        "ignored",
                        run(
                            "running 1 test",
                            &format!("test {name} ... ignored"),
                            "test result: ok. 0 passed; 0 failed; 1 ignored; 0 measured; 9 \
                             filtered out; finished in 0.00s",
                        ),
                        false,
                    ),
                    (
                        "failed",
                        run(
                            "running 1 test",
                            &format!("test {name} ... FAILED"),
                            "test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 9 \
                             filtered out; finished in 0.01s",
                        ),
                        false,
                    ),
                    (
                        "another test ran",
                        run("running 1 test", "test walk::tests::y ... ok", one_passed),
                        false,
                    ),
                    ("no summary", run("running 1 test", &ok_line, ""), false),
                    (
                        "two summaries",
                        format!(
                            "{}{}",
                            run("running 1 test", &ok_line, one_passed),
                            "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 \
                             filtered out; finished in 0.00s\n"
                        ),
                        false,
                    ),
                    ("no running line", run("", &ok_line, one_passed), false),
                    (
                        "one running, none passed",
                        run(
                            "running 1 test",
                            &ok_line,
                            "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 9 \
                             filtered out; finished in 0.01s",
                        ),
                        false,
                    ),
                    (
                        "an ok summary that counts a failure",
                        run(
                            "running 1 test",
                            &ok_line,
                            "test result: ok. 1 passed; 1 failed; 0 ignored; 0 measured; 9 \
                             filtered out; finished in 0.01s",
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
}
