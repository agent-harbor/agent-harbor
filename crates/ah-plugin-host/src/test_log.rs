// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unique per-test logs for this crate's unit tests (AGENTS.md "Test writing
//! guidelines"): the full output goes to
//! `target/test-logs/ah-plugin-host/<test>-<pid>-<nanos>.log`; a passing test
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
    fn create(name: &str) -> Self {
        let directory =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/ah-plugin-host");
        std::fs::create_dir_all(&directory).expect("create test log directory");
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let path = directory.join(format!("{name}-{}-{stamp}.log", std::process::id()));
        let file = File::options()
            .write(true)
            .create_new(true)
            .open(&path)
            .expect("create unique test log");
        Self {
            path,
            file: Mutex::new(file),
        }
    }

    /// Append one line.
    pub(crate) fn line(&self, text: impl AsRef<str>) {
        let mut file = self.file.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = writeln!(file, "{}", text.as_ref());
    }
}

/// Run a unit-test body with a unique log.
pub(crate) fn logged(name: &str, body: impl FnOnce(&UnitLog) -> Result<(), String>) {
    let log = UnitLog::create(name);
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
/// vacuously on the exit status alone. Tested in `process::tests::inner_run`.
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
