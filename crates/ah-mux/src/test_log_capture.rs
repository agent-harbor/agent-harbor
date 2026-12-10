// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test-only: capture what this crate writes through `tracing` while a
//! closure runs, the way the file log would see it, so a test can assert that
//! a pane's environment values never reach it.
//!
//! The capture records every level down to TRACE and also prints each span
//! when it is created ([`FmtSpan::NEW`]), so the fields a span recorded (an
//! `#[instrument]`ed function's arguments) are in the capture even when no
//! event fires inside that span. In the file log those fields are a prefix of
//! every event inside the span, at the span's level (INFO by default).
//!
//! The subscriber is installed for the calling thread only
//! ([`tracing::subscriber::with_default`]), so tests that a plain `cargo test`
//! runs on other threads of the same process neither add to nor see the
//! capture.
//!
//! Each capture is also written to a log file of its own under
//! `target/test-logs/ah-mux/`; assertion messages name that file and its size
//! rather than pasting the capture (the repository's test-log rule, AGENTS.md
//! "Test writing guidelines").

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::fmt::format::FmtSpan;

/// The longest excerpt of a leaking line an assertion message quotes.
const EXCERPT_LIMIT: usize = 400;

/// What a closure logged, and the file the full text was saved to.
pub(crate) struct CapturedLogs {
    text: String,
    path: PathBuf,
}

impl CapturedLogs {
    /// `log: <path> (<n> bytes)`, for assertion messages.
    pub(crate) fn location(&self) -> String {
        let size = std::fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
        format!("log: {} ({size} bytes)", self.path.display())
    }

    /// Assert that the environment value `value` never reached the capture,
    /// while the variable's name `key` did.
    ///
    /// The name is the control: it shows the code under test really logged
    /// the environment it was given, so the absence of the value is not just
    /// the absence of any log at all.
    pub(crate) fn assert_env_value_never_logged(&self, key: &str, value: &str) {
        let leaks: Vec<&str> = self.text.lines().filter(|line| line.contains(value)).collect();
        if let Some(first) = leaks.first() {
            let excerpt: String = first.chars().take(EXCERPT_LIMIT).collect();
            panic!(
                "the value of the pane environment variable {key} reached the log \
                 in {} line(s); first: {excerpt}; {}",
                leaks.len(),
                self.location()
            );
        }
        assert!(
            self.text.contains(key),
            "control: the name of the pane environment variable {key} should still be \
             logged; {}",
            self.location()
        );
    }
}

/// A clonable in-memory sink the fmt subscriber writes each record into.
#[derive(Clone, Default)]
struct SharedBuffer(Arc<Mutex<Vec<u8>>>);

impl Write for SharedBuffer {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for SharedBuffer {
    type Writer = SharedBuffer;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// Run `operation` with everything it logs captured, and save the capture to
/// a log file named after `test_name`.
pub(crate) fn capture_logs<T>(test_name: &str, operation: impl FnOnce() -> T) -> (T, CapturedLogs) {
    let buffer = SharedBuffer::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(buffer.clone())
        .with_max_level(tracing::Level::TRACE)
        .with_span_events(FmtSpan::NEW)
        .with_ansi(false)
        .finish();
    let result = tracing::subscriber::with_default(subscriber, operation);

    let text = {
        let bytes = buffer.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        String::from_utf8_lossy(&bytes).into_owned()
    };
    let path = unique_log_path(test_name);
    std::fs::write(&path, &text)
        .unwrap_or_else(|error| panic!("failed to write {}: {error}", path.display()));
    (result, CapturedLogs { text, path })
}

/// `target/test-logs/ah-mux/<test_name>-<pid>-<nanos>.log`.
fn unique_log_path(test_name: &str) -> PathBuf {
    let log_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/ah-mux");
    std::fs::create_dir_all(&log_dir)
        .unwrap_or_else(|error| panic!("failed to create {}: {error}", log_dir.display()));
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock must be after the Unix epoch")
        .as_nanos();
    log_dir.join(format!("{test_name}-{}-{unique}.log", std::process::id()))
}

/// Write a stand-in executable `name` into `dir` and put `dir` first on
/// `PATH`, so a backend under test runs the stand-in instead of a real
/// terminal: none is needed, and a real one on a developer's desktop is never
/// touched.
///
/// The stand-in appends each argument it is given to `<dir>/<name>.args`, one
/// per line, and prints `stdout`. Returns the path of that record, which lets
/// a test check what the terminal would have received.
///
/// Only for a `#[serial_test::serial(env)]` test that holds a
/// [`crate::test_env::EnvSnapshot`], which puts `PATH` back.
pub(crate) fn put_stand_in_first_on_path(dir: &Path, name: &str, stdout: &str) -> PathBuf {
    let record = dir.join(format!("{name}.args"));
    let script = format!(
        "#!/bin/sh\nfor arg in \"$@\"; do printf '%s\\n' \"$arg\"; done >> {record}\nprintf '%s\\n' {stdout}\n",
        record = shell_single_quote(&record.to_string_lossy()),
        stdout = shell_single_quote(stdout),
    );
    ah_test_process_tree::write_executable(dir.join(name), script)
        .unwrap_or_else(|error| panic!("failed to write the stand-in {name}: {error}"));

    let mut entries = vec![dir.to_path_buf()];
    entries.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let path = std::env::join_paths(entries).expect("PATH entries must join");
    std::env::set_var("PATH", path);
    record
}

/// `value` as one POSIX shell word.
fn shell_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}
