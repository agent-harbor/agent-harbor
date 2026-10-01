// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-test logs for the crate's unit tests.
//!
//! The repository test contract (AGENTS.md "Test writing guidelines", and the
//! Active Proxy campaign rule in `milestones/Active-Proxy.milestones.org`)
//! requires every test to create a unique log with its complete output, stay
//! terse on success, and print only the log path and size on failure. The
//! integration tests under `tests/` follow the same layout.
//!
//! Every unit test also asserts that it terminates: the framer and the JSON
//! meter are loops over buffered input, and a regression that stops them from
//! advancing must fail the test, not hang the run until an outer deadline.

use std::fs::File;
use std::io::Write;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Every unit test finishes in milliseconds; this bound only separates a
/// loop that no longer advances from a slow host.
const DEADLINE: Duration = Duration::from_secs(60);

/// Run `test` with a unique, create-only log under
/// `target/test-logs/ah-active-proxy/unit/`. A panic inside `test`, or a
/// `test` still running after [`DEADLINE`], is recorded in the log and
/// re-raised with the log path and size.
pub(crate) fn run_logged(test_name: &str, test: impl FnOnce(&mut File) + Send + 'static) {
    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/test-logs/ah-active-proxy/unit");
    std::fs::create_dir_all(&directory).expect("create unit-test log directory");
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let path = directory.join(format!("{test_name}-{}-{stamp}.log", std::process::id()));
    let mut log = File::options()
        .write(true)
        .create_new(true)
        .open(&path)
        .expect("create unique unit-test log");
    let _ = writeln!(log, "test: {test_name}");
    let mut worker_log = log.try_clone().expect("share the unit-test log");
    let (done, outcome) = mpsc::channel();
    std::thread::spawn(move || {
        let result = catch_unwind(AssertUnwindSafe(|| test(&mut worker_log)));
        let _ = done.send(result.map_err(|payload| {
            payload
                .downcast_ref::<&str>()
                .map(|s| (*s).to_owned())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "test panicked".to_owned())
        }));
    });
    let message = match outcome.recv_timeout(DEADLINE) {
        Ok(Ok(())) => {
            let _ = writeln!(log, "result: ok");
            return;
        }
        Ok(Err(message)) => message,
        Err(_) => format!("did not finish within {DEADLINE:?}"),
    };
    let _ = writeln!(log, "FAILED: {message}");
    let _ = log.flush();
    let size = std::fs::metadata(&path).map_or(0, |m| m.len());
    panic!("{message}\nfull log: {} ({size} bytes)", path.display());
}
