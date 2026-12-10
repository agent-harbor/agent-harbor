// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared helpers for the integration tests of this crate.
//!
//! [`logged`] gives every test its own full-output log file without adding an
//! I/O dependency to the pure crypto crate (AGENTS.md, "Test writing
//! guidelines"): all diagnostics go to the file, including the panic message and
//! a backtrace, and a failing test prints only the log's path and size.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

/// Run `body` with a fresh log file under
/// `<target dir>/test-logs/<suite>/<name>-<pid>-<nanos>-<sequence>.log`.
///
/// On success the log ends with `PASS` and nothing is printed. On a panic the
/// message and a backtrace are appended to the log, its path and size are
/// printed on stderr, and the panic is resumed so the test still fails.
pub fn logged(suite: &str, name: &str, body: impl FnOnce(&mut File)) {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let root = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"))
        .join("test-logs")
        .join(suite);
    std::fs::create_dir_all(&root).unwrap();
    let (mut file, path) = loop {
        let path = root.join(format!(
            "{name}-{}-{}-{}.log",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed),
        ));
        match OpenOptions::new().create_new(true).write(true).open(&path) {
            Ok(file) => break (file, path),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => panic!("cannot create test log {}: {error}", path.display()),
        }
    };
    writeln!(file, "test: {name}").unwrap();
    let result = catch_unwind(AssertUnwindSafe(|| body(&mut file)));
    if let Err(panic) = result {
        let message = panic
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| panic.downcast_ref::<&str>().copied())
            .unwrap_or("non-string panic");
        writeln!(
            file,
            "PANIC: {message}\n{}",
            std::backtrace::Backtrace::force_capture()
        )
        .unwrap();
        file.flush().unwrap();
        let _ = writeln!(
            std::io::stderr().lock(),
            "test output: {} ({} bytes)",
            path.display(),
            file.metadata().unwrap().len(),
        );
        resume_unwind(panic);
    }
    writeln!(file, "PASS").unwrap();
    file.flush().unwrap();
}
