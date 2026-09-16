// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Persistent, per-test output for the pure EX18 integration tests. Test bodies
//! write diagnostics through the supplied file (they do not spawn subprocesses).

use std::fs::File;
use std::io::Write;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};

pub fn logged(name: &str, body: impl FnOnce(&mut File) -> Result<(), Box<dyn std::error::Error>>) {
    // The suite's per-run TEMP is collected on later runs. Keep review evidence
    // under the Cargo target instead, outside that short-lived directory.
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target")
        });
    let directory = target.join("test-logs/extras-capabilities");
    std::fs::create_dir_all(&directory).expect("create persistent test-log directory");
    let temporary = tempfile::Builder::new()
        .prefix(&format!("ah-extras-{name}-"))
        .suffix(".log")
        .tempfile_in(directory)
        .expect("create unique test log");
    let (mut file, path) = temporary.keep().expect("retain full test output");
    writeln!(file, "test: {name}").unwrap();
    let result = catch_unwind(AssertUnwindSafe(|| body(&mut file)));
    match &result {
        Ok(Ok(())) => writeln!(file, "PASS").unwrap(),
        Ok(Err(error)) => writeln!(file, "ERROR: {error:?}").unwrap(),
        Err(panic) => {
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
        }
    }
    file.flush().unwrap();
    if !matches!(result, Ok(Ok(()))) {
        // This is the test runner's bounded failure artifact report, not an
        // application log. A broken stderr must not replace the original panic.
        let _ = writeln!(
            std::io::stderr().lock(),
            "test output: {} ({} bytes)",
            path.display(),
            file.metadata().unwrap().len()
        );
    }
    match result {
        Ok(Ok(())) => {}
        Ok(Err(error)) => panic!(
            "test failed; full error retained at {}: {error}",
            path.display()
        ),
        Err(panic) => resume_unwind(panic),
    }
}
