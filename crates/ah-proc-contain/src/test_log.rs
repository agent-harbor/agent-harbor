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

// Used only by `rerun`, which is Linux-only for the reason given there.
#[cfg(target_os = "linux")]
use std::{
    ffi::OsStr,
    process::ExitStatus,
    time::{Duration, Instant},
};
/// Both call sites (`retirement.rs`, `walk/tests.rs`) are
/// `#[cfg(target_os = "linux")]`, so without the same gate this is dead code
/// on macOS and `-D warnings` fails the whole `ah-proc-contain` lib test there.
#[cfg(target_os = "linux")]
pub(crate) fn rerun(
    module: &str,
    name: &str,
    env: &[(&str, &OsStr)],
    timeout: Duration,
) -> Result<(Option<ExitStatus>, String), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let path = module.split_once("::").map_or(module, |(_, rest)| rest);
    let test = format!("{path}::{name}");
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
