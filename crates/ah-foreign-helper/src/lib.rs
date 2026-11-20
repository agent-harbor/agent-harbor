// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Running foreign-database work in a helper process.
//!
//! The history key must never share a process with the parse of a foreign
//! database (the SDS2 isolation condition, [`ah_foreign_sqlite::isolation`];
//! `specs/Encrypted-Chat-History-Database.md` § "Page-level encryption of the
//! history database (SDS2, SDS3)", "Foreign opens leave the daemon"). The
//! daemon will hold the history key, so every operation it performs on a
//! foreign database runs in a short-lived helper process instead, the way the
//! Apple Messages adapter reads `chat.db` through
//! `ah history read-apple-messages`.
//!
//! This module is the generic half of that arrangement, shared by every crate
//! that opens a foreign database:
//!
//! - **The caller** wraps its foreign work in [`run_or_inline`] with an
//!   operation name and a serializable request. In a process that installed a
//!   helper ([`install_for_process`]), the request goes to that helper; in any
//!   other process (the CLI, a test, the helper itself) the work runs in
//!   process as before.
//! - **Fail closed.** A process that declared it must not parse foreign files
//!   ([`require_isolation`]) but has no helper refuses the operation instead of
//!   running it in process. The daemon declares this before installing its
//!   helper, so a daemon that cannot locate its own executable reports the
//!   failure rather than silently parsing a foreign file next to the key.
//! - **The helper side** is `ah foreign-helper <operation>`: it reads the
//!   request from standard input and answers through [`serve_typed`], which
//!   calls the same in-process function the caller would have called.
//!
//! The contract matches `ah_agents::session_writer_helper`'s: one JSON
//! document each way, at most [`MAX_HELPER_REQUEST`] and
//! [`MAX_HELPER_OUTPUT`] bytes, a [`HELPER_TIMEOUT`] bound, up to 4 KiB of the
//! helper's standard error kept for the failure report, the child killed when
//! the caller gives up. The answer is an envelope ([`HelperAnswer`]): the
//! operation's value, or its own error message, which the caller gets back as
//! the same error it would have got in process.

use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// The `ah` subcommand that serves one foreign-database operation: the helper
/// runs as `ah foreign-helper <operation>`.
pub const HELPER_SUBCOMMAND: &str = "foreign-helper";

/// The largest request the helper accepts.
pub const MAX_HELPER_REQUEST: usize = 64 * 1024 * 1024;

/// The largest answer the caller accepts.
pub const MAX_HELPER_OUTPUT: usize = 512 * 1024 * 1024;

/// How long one operation may take.
pub const HELPER_TIMEOUT: Duration = Duration::from_secs(120);

/// How much of the helper's standard error is kept for a failure report.
const MAX_HELPER_STDERR: u64 = 4096;

/// How to start the helper: the `ah` binary to run.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ForeignHelper {
    program: PathBuf,
}

impl ForeignHelper {
    /// The helper of the running `ah` executable.
    ///
    /// # Errors
    ///
    /// When the running executable cannot be located.
    pub fn current_exe() -> std::io::Result<Self> {
        std::env::current_exe().map(Self::with_program)
    }

    /// The helper of `program`, an `ah` binary.
    pub fn with_program(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
        }
    }

    /// The `ah` binary this helper runs.
    pub fn program(&self) -> &std::path::Path {
        &self.program
    }
}

static PROCESS_HELPER: OnceLock<ForeignHelper> = OnceLock::new();

/// Install `helper` for this process: from now on [`run_or_inline`] sends
/// every operation to it. Returns `false` when a helper was already installed
/// (the first one stays).
pub fn install_for_process(helper: ForeignHelper) -> bool {
    PROCESS_HELPER.set(helper).is_ok()
}

/// The helper this process installed, if any.
pub fn process_helper() -> Option<&'static ForeignHelper> {
    PROCESS_HELPER.get()
}

/// The process-wide isolation flag lives in `ah-foreign-sqlite`, whose
/// hardened open refuses once it is set; it is re-exported here so callers
/// declare and read it in one place.
pub use ah_foreign_sqlite::isolation::{isolation_required, require_isolation};

/// The helper's answer: the operation's value or its own error message.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HelperAnswer<T> {
    /// The operation succeeded with this value.
    Ok(T),
    /// The operation failed with this message.
    Err(String),
}

/// How a helper run failed, as opposed to the operation failing.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum HelperError {
    /// The operation's own error, as it would have been reported in process.
    #[error("{0}")]
    Operation(String),
    /// The helper could not run the operation.
    #[error("the foreign-database helper for {operation} {detail}")]
    Helper {
        /// The operation name.
        operation: String,
        /// What went wrong.
        detail: String,
    },
    /// The process requires isolation and has no helper.
    #[error(
        "{operation} parses a database Agent Harbor did not create, and this process may not do \
         that itself (it holds or will hold the history key) and has no helper to run it in"
    )]
    NoHelper {
        /// The operation name.
        operation: String,
    },
}

/// Where an operation runs, for a caller that cannot use [`run_or_inline`]
/// (an async one, which runs the helper on a blocking thread).
#[derive(Debug, Clone, Copy)]
pub enum Route {
    /// In this process's helper.
    Helper(&'static ForeignHelper),
    /// In this process.
    InProcess,
}

/// Where `operation` runs: the installed helper, else this process, unless
/// this process declared [`require_isolation`].
///
/// # Errors
///
/// [`HelperError::NoHelper`] in an isolated process with no helper.
pub fn route(operation: &str) -> Result<Route, HelperError> {
    match process_helper() {
        Some(helper) => Ok(Route::Helper(helper)),
        None if isolation_required() => Err(HelperError::NoHelper {
            operation: operation.to_owned(),
        }),
        None => Ok(Route::InProcess),
    }
}

/// Run `operation` in this process's helper when one is installed, otherwise
/// with `inline` in this process. A process that declared
/// [`require_isolation`] and has no helper gets [`HelperError::NoHelper`].
///
/// `inline` is the operation itself; the helper process calls the same
/// function through [`serve_typed`], so the two paths cannot drift. In
/// process, `inline`'s own error comes back unchanged; from the helper, the
/// operation's error arrives as its message ([`HelperError::Operation`]) and is
/// converted to `E`, as is a failure of the helper itself.
///
/// # Errors
///
/// The operation's own error, or why the helper could not run it.
pub fn run_or_inline<Req, Resp, E>(
    operation: &str,
    request: Req,
    inline: impl FnOnce(Req) -> Result<Resp, E>,
) -> Result<Resp, E>
where
    Req: Serialize,
    Resp: DeserializeOwned,
    E: From<HelperError>,
{
    match route(operation)? {
        Route::Helper(helper) => Ok(run_in_helper(helper, operation, &request)?),
        Route::InProcess => inline(request),
    }
}

impl From<HelperError> for String {
    fn from(error: HelperError) -> Self {
        error.to_string()
    }
}

/// Run `operation` in `helper` with `request`.
///
/// # Errors
///
/// As [`run_or_inline`].
pub fn run_in_helper<Req, Resp>(
    helper: &ForeignHelper,
    operation: &str,
    request: &Req,
) -> Result<Resp, HelperError>
where
    Req: Serialize,
    Resp: DeserializeOwned,
{
    let fail = |detail: String| HelperError::Helper {
        operation: operation.to_owned(),
        detail,
    };
    let body = serde_json::to_vec(request).map_err(|error| fail(format!("request: {error}")))?;
    if body.len() > MAX_HELPER_REQUEST {
        return Err(fail(format!(
            "request is larger than {MAX_HELPER_REQUEST} bytes"
        )));
    }
    let mut command = std::process::Command::new(&helper.program);
    command
        .args([OsString::from(HELPER_SUBCOMMAND), OsString::from(operation)])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = ah_process_output::spawn(&mut command)
        .map_err(|error| fail(format!("did not start: {error}")))?;
    let started = Instant::now();

    let stdin = child.stdin.take();
    let writer = std::thread::spawn(move || {
        // A helper that exits early closes its end; the exit status reports it.
        if let Some(mut stdin) = stdin {
            let _ = stdin.write_all(&body);
        }
    });
    let stdout = child.stdout.take();
    let reader = std::thread::spawn(move || -> Result<Vec<u8>, String> {
        let Some(stdout) = stdout else {
            return Err("has no output".to_string());
        };
        let mut out = Vec::new();
        stdout
            .take(MAX_HELPER_OUTPUT as u64 + 1)
            .read_to_end(&mut out)
            .map_err(|error| format!("output: {error}"))?;
        if out.len() > MAX_HELPER_OUTPUT {
            return Err(format!("answer is larger than {MAX_HELPER_OUTPUT} bytes"));
        }
        Ok(out)
    });
    let stderr = child.stderr.take();
    let errors = std::thread::spawn(move || {
        let mut text = Vec::new();
        if let Some(stderr) = stderr {
            let mut limited = stderr.take(MAX_HELPER_STDERR);
            let _ = limited.read_to_end(&mut text);
            // Drain the rest so the helper never blocks on a full pipe.
            let _ = std::io::copy(&mut limited.into_inner(), &mut std::io::sink());
        }
        text
    });

    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() >= HELPER_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(fail(format!(
                    "timed out after {} seconds",
                    HELPER_TIMEOUT.as_secs()
                )));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
            Err(error) => {
                let _ = child.kill();
                return Err(fail(format!("could not be waited for: {error}")));
            }
        }
    };
    let _ = writer.join();
    let output = reader
        .join()
        .unwrap_or_else(|_| Err("output reader panicked".to_string()))
        .map_err(fail)?;
    let errors = errors.join().unwrap_or_default();
    if !status.success() {
        return Err(fail(format!(
            "failed ({status}): {}",
            String::from_utf8_lossy(&errors).trim()
        )));
    }
    match serde_json::from_slice::<HelperAnswer<Resp>>(&output)
        .map_err(|error| fail(format!("answer: {error}")))?
    {
        HelperAnswer::Ok(value) => Ok(value),
        HelperAnswer::Err(message) => Err(HelperError::Operation(message)),
    }
}

/// The helper side of one operation: read the request from `input` (at most
/// [`MAX_HELPER_REQUEST`] bytes), run `operation` on it, and write the
/// [`HelperAnswer`] to `output`. A request that does not parse is answered as
/// the operation's error, so the caller sees why.
///
/// # Errors
///
/// Only when `input` or `output` fails.
pub fn serve_typed<Req, Resp>(
    input: impl Read,
    mut output: impl Write,
    operation: impl FnOnce(Req) -> Result<Resp, String>,
) -> std::io::Result<()>
where
    Req: DeserializeOwned,
    Resp: Serialize,
{
    let mut raw = Vec::new();
    input.take(MAX_HELPER_REQUEST as u64 + 1).read_to_end(&mut raw)?;
    let answer = if raw.len() > MAX_HELPER_REQUEST {
        HelperAnswer::Err(format!(
            "the request is larger than {MAX_HELPER_REQUEST} bytes"
        ))
    } else {
        match serde_json::from_slice::<Req>(&raw) {
            Ok(request) => match operation(request) {
                Ok(value) => HelperAnswer::Ok(value),
                Err(message) => HelperAnswer::Err(message),
            },
            Err(error) => HelperAnswer::Err(format!("the request does not parse: {error}")),
        }
    };
    serde_json::to_writer(&mut output, &answer).map_err(std::io::Error::other)?;
    output.flush()
}

impl<T: PartialEq> PartialEq for HelperAnswer<T> {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Ok(a), Self::Ok(b)) => a == b,
            (Self::Err(a), Self::Err(b)) => a == b,
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serve_typed_answers_the_value_or_the_operations_error() {
        let mut out = Vec::new();
        serve_typed(&b"21"[..], &mut out, |n: u32| Ok::<_, String>(n * 2)).unwrap();
        assert_eq!(
            serde_json::from_slice::<HelperAnswer<u32>>(&out).unwrap(),
            HelperAnswer::Ok(42)
        );

        let mut out = Vec::new();
        serve_typed(&b"21"[..], &mut out, |_: u32| {
            Err::<u32, _>("nope".to_string())
        })
        .unwrap();
        assert_eq!(
            serde_json::from_slice::<HelperAnswer<u32>>(&out).unwrap(),
            HelperAnswer::Err("nope".to_string())
        );

        let mut out = Vec::new();
        serve_typed(&b"not json"[..], &mut out, |n: u32| Ok::<_, String>(n)).unwrap();
        assert!(matches!(
            serde_json::from_slice::<HelperAnswer<u32>>(&out).unwrap(),
            HelperAnswer::Err(message) if message.starts_with("the request does not parse")
        ));
    }

    #[test]
    fn without_a_helper_the_operation_runs_in_process() {
        // This test process installs no helper and declares no isolation.
        assert!(process_helper().is_none());
        assert!(!isolation_required());
        assert_eq!(
            run_or_inline("double", 21u32, |n| Ok::<_, String>(n * 2)),
            Ok(42u32)
        );
        // In process, the operation's own error comes back unchanged.
        assert_eq!(
            run_or_inline("fail", 1u32, |_| Err::<u32, _>("its own error".to_string())),
            Err("its own error".to_string())
        );
    }
}
