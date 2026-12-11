// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Run a binary through its own logging path with a planted credential and
//! check what reached its log (FOBS-AREQ4, specs/Fleet-Observability.md;
//! specs/Logging-Guidelines.md § Required CLI Parameters).
//!
//! Every Agent Harbor binary initialises logging through this crate, whose
//! writer scrubs credentials from every record ([`crate::RedactingMakeWriter`]).
//! A binary's own integration test proves it does: it puts [`PLANTED_SECRET`]
//! into an input the binary logs, runs the binary with
//! `--log-level debug --log-file <file>` ([`command_with_debug_log`],
//! [`run_until_logged`]) and asserts that the record reached the file with the
//! secret scrubbed ([`LoggedRun::assert_scrubbed`]). A binary that installs
//! its own subscriber fails that test twice over: clap rejects the flags, and
//! a log it writes keeps the secret. A server is made to log a request with
//! [`run_until_logged_with`] and [`send_when_listening`].
//!
//! The helpers use only `std`, so a test needs no further dependency. Logs go
//! to a unique file under the caller's directory (an integration test passes
//! `env!("CARGO_TARGET_TMPDIR")`); a passing run deletes its files, a failing
//! one keeps them and names them, with their sizes, in the panic message.

use std::ffi::OsStr;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// A credential of a shape the scrubbing writer recognises by itself: an Agent
/// Harbor device token (`ah_rest_api_contract::redaction::redact_secret_tokens`
/// replaces it with `[AH_TOKEN_REDACTED]`).
pub const PLANTED_SECRET: &str = "ahpx_plantedLogCanary0123456789abcdef";

/// The part of [`PLANTED_SECRET`] no placeholder contains: if it is in a log,
/// some of the secret leaked, whatever was cut around it.
const PLANTED_SECRET_BODY: &str = "plantedLogCanary0123456789abcdef";

/// How long [`run_until_logged`] waits for a binary by default. Generous: a
/// cold debug binary on a loaded CI host starts slowly.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);

/// Bytes of the child's stdout or stderr quoted in a failure message; the
/// whole text is kept in a file beside the log.
const QUOTED_OUTPUT_BYTES: usize = 1_500;

/// A log file path under `dir` that no other test or run uses: `name`, the
/// process id, the time in nanoseconds and a per-process sequence number (two
/// calls within one clock tick still differ). `dir` is created if missing.
pub fn unique_log_path(dir: &Path, name: &str) -> PathBuf {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    std::fs::create_dir_all(dir)
        .unwrap_or_else(|error| panic!("create the log directory {}: {error}", dir.display()));
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    dir.join(format!(
        "{name}-{}-{nanos}-{sequence}.log",
        std::process::id()
    ))
}

/// A new, empty directory under `parent` for the inputs a binary is given,
/// named as [`unique_log_path`] names a log. A test removes it once it
/// passes; a failing one leaves it for inspection.
pub fn unique_scratch_dir(parent: &Path, name: &str) -> PathBuf {
    let dir = unique_log_path(parent, name).with_extension("d");
    std::fs::create_dir(&dir)
        .unwrap_or_else(|error| panic!("create the scratch directory {}: {error}", dir.display()));
    dir
}

/// A command for `program` that logs at DEBUG into `log_file`.
///
/// The standard logging flags come first because [`crate::CliLoggingArgs`]
/// is flattened into a binary's top-level arguments, not marked global: they
/// must precede a subcommand, so the caller appends its arguments after them.
/// `RUST_LOG` and [`crate::AH_LOG_FILE_ENV`] are removed so that the flags, not
/// the test runner's environment, decide where the records go and at which
/// level. Stdin is closed; stdout and stderr are captured.
pub fn command_with_debug_log(program: impl AsRef<OsStr>, log_file: &Path) -> Command {
    command_with_log_level(program, log_file, "debug")
}

/// [`command_with_debug_log`] at another level, for a binary whose record
/// with the planted secret is logged below DEBUG (a dependency's TRACE event).
pub fn command_with_log_level(program: impl AsRef<OsStr>, log_file: &Path, level: &str) -> Command {
    let mut command = Command::new(program);
    command
        .arg("--log-level")
        .arg(level)
        .arg("--log-file")
        .arg(log_file)
        .env_remove("RUST_LOG")
        .env_remove(crate::AH_LOG_FILE_ENV)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

/// What one run of a binary left behind.
#[derive(Debug)]
pub struct LoggedRun {
    /// The file the binary was told to log into.
    pub log_file: PathBuf,
    /// Its text when the run ended (empty when the binary wrote none).
    pub log: String,
    /// How the binary exited; `None` when [`run_until_logged`] stopped it.
    pub status: Option<ExitStatus>,
    /// Whether the run was stopped because `timeout` passed first.
    pub timed_out: bool,
    /// Everything the binary wrote to stdout.
    pub stdout: String,
    /// Everything the binary wrote to stderr.
    pub stderr: String,
}

/// Spawns `command` (built with [`command_with_debug_log`]) and waits until
/// the binary exits, or `record` appears in `log_file` (a server, which is
/// then killed), or `timeout` passes (the binary is killed and
/// [`LoggedRun::timed_out`] is set).
pub fn run_until_logged(
    command: Command,
    log_file: &Path,
    record: &str,
    timeout: Duration,
) -> LoggedRun {
    run_until_logged_with(command, log_file, record, timeout, || {})
}

/// [`run_until_logged`] for a binary that needs input while it runs: `poke` is
/// called on every poll (every 50 ms) until the run ends, for instance
/// [`send_when_listening`] to make a server log a request.
pub fn run_until_logged_with(
    mut command: Command,
    log_file: &Path,
    record: &str,
    timeout: Duration,
    mut poke: impl FnMut(),
) -> LoggedRun {
    let mut child = command.spawn().unwrap_or_else(|error| panic!("spawn {command:?}: {error}"));
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());
    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {}
            Err(error) => panic!("wait for {command:?}: {error}"),
        }
        if read_lossy(log_file).contains(record) {
            stop(&mut child);
            break None;
        }
        poke();
        if Instant::now() >= deadline {
            timed_out = true;
            stop(&mut child);
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    LoggedRun {
        log_file: log_file.to_path_buf(),
        log: read_lossy(log_file),
        status,
        timed_out,
        stdout: joined(stdout),
        stderr: joined(stderr),
    }
}

/// A loopback port that was free a moment ago, for a server under test that
/// takes its port as an argument. Another process could take it in between,
/// which a test then reports as a server that never logged its record.
pub fn free_local_port() -> u16 {
    TcpListener::bind(("127.0.0.1", 0))
        .and_then(|listener| listener.local_addr())
        .map(|addr| addr.port())
        .unwrap_or_else(|error| panic!("find a free loopback port: {error}"))
}

/// A `poke` for [`run_until_logged_with`] that sends `request` to `addr` once
/// the server under test accepts a connection, and does nothing after that.
/// The connection stays open until the run ends, so the server reads the whole
/// request before it sees the client go.
pub fn send_when_listening(addr: SocketAddr, request: Vec<u8>) -> impl FnMut() {
    let mut connection: Option<TcpStream> = None;
    move || {
        if connection.is_some() {
            return;
        }
        if let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(200)) {
            // A failed write shows up as a record that never appears, which
            // the test reports with the server's output.
            let _ = stream.write_all(&request);
            let _ = stream.flush();
            connection = Some(stream);
        }
    }
}

impl LoggedRun {
    /// Asserts that the run logged `record` (the line that carried the
    /// planted secret, so the test cannot pass on a log the secret never
    /// reached) and that [`PLANTED_SECRET`] was scrubbed from it. Deletes the
    /// log and its captures when the assertions hold; otherwise keeps them
    /// and panics naming them.
    pub fn assert_scrubbed(&self, record: &str) {
        let failure = if self.log.is_empty() {
            Some(format!(
                "the binary wrote no log at {} (does it accept --log-level and --log-file, \
                 i.e. initialise logging through ah_logging::CliLoggingArgs?)",
                self.log_file.display()
            ))
        } else if !self.log.contains(record) {
            Some(format!(
                "the log at {} lacks the record {record:?}, so it cannot show whether the \
                 planted secret was scrubbed",
                self.log_file.display()
            ))
        } else if self.log.contains(PLANTED_SECRET_BODY) {
            Some(format!(
                "the planted secret reached the log at {} unscrubbed: the binary's logger \
                 bypasses ah_logging's RedactingMakeWriter",
                self.log_file.display()
            ))
        } else if !self.log.contains("REDACTED") {
            Some(format!(
                "the log at {} carries the record but no redaction placeholder: the planted \
                 secret never reached the record, so the test proves nothing",
                self.log_file.display()
            ))
        } else {
            None
        };
        match failure {
            None => {
                let _ = std::fs::remove_file(&self.log_file);
            }
            Some(reason) => panic!("{reason}\n{}", self.diagnostics()),
        }
    }

    /// The exit, the kept files with their sizes, and the start of the
    /// captured output: what a reader needs to open the right file next.
    fn diagnostics(&self) -> String {
        let stdout_file = keep_beside(&self.log_file, "stdout", &self.stdout);
        let stderr_file = keep_beside(&self.log_file, "stderr", &self.stderr);
        let ending = match (self.status, self.timed_out) {
            (Some(status), _) => format!("exited with {status}"),
            (None, true) => "was killed when the timeout passed".to_string(),
            (None, false) => "was stopped once the record appeared".to_string(),
        };
        format!(
            "the binary {ending}\n  log:    {} ({} bytes)\n  stdout: {} ({} bytes)\n  \
             stderr: {} ({} bytes)\n  stderr begins: {}",
            self.log_file.display(),
            self.log.len(),
            stdout_file.display(),
            self.stdout.len(),
            stderr_file.display(),
            self.stderr.len(),
            quoted(&self.stderr),
        )
    }
}

fn drain(stream: Option<impl Read + Send + 'static>) -> Option<JoinHandle<Vec<u8>>> {
    stream.map(|mut stream| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = stream.read_to_end(&mut bytes);
            bytes
        })
    })
}

fn joined(handle: Option<JoinHandle<Vec<u8>>>) -> String {
    handle
        .and_then(|handle| handle.join().ok())
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default()
}

fn stop(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn read_lossy(path: &Path) -> String {
    std::fs::read(path)
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default()
}

fn keep_beside(log_file: &Path, stream: &str, text: &str) -> PathBuf {
    let mut name = log_file.as_os_str().to_owned();
    name.push(format!(".{stream}"));
    let path = PathBuf::from(name);
    let _ = std::fs::write(&path, text);
    path
}

fn quoted(text: &str) -> String {
    let mut end = text.len().min(QUOTED_OUTPUT_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let tail = if end < text.len() { " [...]" } else { "" };
    format!("{:?}{tail}", &text[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The constant only proves anything while the writer recognises it.
    #[test]
    fn the_writer_scrubs_the_planted_secret() {
        let record = format!("connecting to /srv/{PLANTED_SECRET}/socket\n");
        let scrubbed = ah_rest_api_contract::redaction::redact_secret_tokens(&record);
        assert!(!scrubbed.contains(PLANTED_SECRET_BODY), "{scrubbed}");
        assert!(scrubbed.contains("REDACTED"), "{scrubbed}");
        assert!(PLANTED_SECRET.ends_with(PLANTED_SECRET_BODY));
    }

    #[test]
    fn unique_log_paths_differ() {
        let dir = std::env::temp_dir();
        assert_ne!(
            unique_log_path(&dir, "same-name"),
            unique_log_path(&dir, "same-name")
        );
    }

    /// The request goes out once, after the server starts listening.
    #[test]
    fn the_request_is_sent_once_the_server_listens() {
        let port = free_local_port();
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        let sent: &[u8] = b"GET /probe HTTP/1.1\r\n\r\n";
        let mut poke = send_when_listening(addr, sent.to_vec());
        poke(); // Nothing listens yet: no request, and no panic.
        let listener = TcpListener::bind(addr).expect("bind the port just found free");
        poke();
        poke(); // Already sent: no second connection.
        let (mut stream, _) = listener.accept().expect("the request's connection");
        let mut received = vec![0_u8; sent.len()];
        stream.read_exact(&mut received).expect("the request");
        assert_eq!(received, sent);
        listener.set_nonblocking(true).expect("non-blocking listener");
        assert!(listener.accept().is_err(), "a second connection was made");
    }

    #[test]
    fn a_long_capture_is_cut_at_a_character_boundary() {
        let text = "é".repeat(QUOTED_OUTPUT_BYTES);
        let quoted = quoted(&text);
        assert!(quoted.ends_with(" [...]"), "{quoted}");
    }
}
