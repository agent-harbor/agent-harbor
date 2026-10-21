// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The CLI transport: one `guiassert <argv…>` child process per verb.
//!
//! GuiAssert spec §7.1–§7.2: the child prints exactly one line on stdout, a
//! compact JSON envelope, and exits with the envelope's `error.code` (0 on
//! success). Diagnostics go to stderr, which is not part of the contract: the
//! binding keeps a bounded tail of it for an internal-error message and never
//! decides anything from it.
//!
//! # Bounds
//!
//! Nothing a child does can make the binding block or grow without limit:
//!
//! * stdout is kept up to [`MAX_ENVELOPE_BYTES`] (an envelope that does not
//!   fit is an internal error, never a truncated parse) and stderr only keeps
//!   its last [`STDERR_TAIL_BYTES`]; both pipes are still drained to their
//!   end, so a chatty child cannot stall on a full pipe.
//! * The binding waits for the child's *exit*, not for the end of its pipes: a
//!   process the verb started (an `app-launch`ed application) may inherit them
//!   and hold them open long after `guiassert` exited. Once the child has
//!   exited the readers get [`PIPE_DRAIN_GRACE`] to finish.
//! * With a client deadline (the verb's `--timeout-ms` plus a grace, as on the
//!   serve transport) a child still running at the deadline is killed, and
//!   the outcome is [`GuiAssertError::StateUnknown`]: the verb may have run.
//! * Every child is reaped: an early error return kills and waits for it.

use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::error::GuiAssertError;
use crate::transport::RawOutcome;

/// How much of a failed child's stderr an internal error quotes.
const STDERR_TAIL_BYTES: usize = 2048;

/// The largest envelope line accepted on stdout. Envelopes carry metadata and
/// file paths, not pixels (captures are written to files, GuiAssert spec
/// §7.5), so even a large accessibility tree stays far below this.
const MAX_ENVELOPE_BYTES: usize = 64 * 1024 * 1024;

/// How long the pipe readers may take to reach end-of-stream after the child
/// exited. The envelope is written before the exit, so it is already in the
/// pipe; only a descendant holding the pipe open makes this expire.
const PIPE_DRAIN_GRACE: Duration = Duration::from_secs(2);

/// The longest pause between two checks of whether the child has exited.
const MAX_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Spawns the `guiassert` binary once per verb.
#[derive(Debug, Clone)]
pub(crate) struct CliTransport {
    binary: PathBuf,
    child_env: Vec<(OsString, OsString)>,
}

/// What a pipe reader thread has collected.
#[derive(Debug, Default)]
struct Captured {
    /// The bytes kept (the head of stdout, or the tail of stderr).
    bytes: Vec<u8>,
    /// stdout only: more than [`MAX_ENVELOPE_BYTES`] arrived.
    overflowed: bool,
    /// The pipe reached end-of-stream (or failed).
    finished: bool,
    /// The read error that ended the pipe, if one did.
    error: Option<String>,
}

/// Which part of a pipe a reader keeps once its limit is reached.
#[derive(Debug, Clone, Copy)]
enum Keep {
    /// The first `n` bytes, flagging an overflow (stdout).
    Head(usize),
    /// The last `n` bytes (stderr).
    Tail(usize),
}

/// Drain `pipe` to its end on a thread, keeping a bounded part of it.
fn spawn_reader(
    mut pipe: impl Read + Send + 'static,
    keep: Keep,
) -> (Arc<Mutex<Captured>>, JoinHandle<()>) {
    let captured = Arc::new(Mutex::new(Captured::default()));
    let sink = Arc::clone(&captured);
    let handle = std::thread::spawn(move || {
        let mut chunk = vec![0u8; 64 * 1024];
        loop {
            let read = pipe.read(&mut chunk);
            let mut state = sink.lock().unwrap_or_else(|e| e.into_inner());
            match read {
                Ok(0) => {
                    state.finished = true;
                    return;
                }
                Ok(n) => match keep {
                    Keep::Head(limit) => {
                        let room = limit.saturating_sub(state.bytes.len());
                        state.bytes.extend_from_slice(&chunk[..n.min(room)]);
                        if n > room {
                            state.overflowed = true;
                        }
                    }
                    Keep::Tail(limit) => {
                        state.bytes.extend_from_slice(&chunk[..n]);
                        let excess = state.bytes.len().saturating_sub(limit);
                        state.bytes.drain(..excess);
                    }
                },
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => {
                    state.error = Some(e.to_string());
                    state.finished = true;
                    return;
                }
            }
        }
    });
    (captured, handle)
}

/// Wait until the reader has finished or `deadline` passes, then take what it
/// holds. A reader that has not finished by then (a descendant of the child
/// holds its pipe) is left to end on its own, so the caller is never wedged.
fn collect(captured: &Mutex<Captured>, handle: JoinHandle<()>, deadline: Instant) -> Captured {
    let mut pause = Duration::from_millis(1);
    while !handle.is_finished() && Instant::now() < deadline {
        std::thread::sleep(pause);
        pause = (pause * 2).min(MAX_POLL_INTERVAL);
    }
    if handle.is_finished() {
        let _ = handle.join();
    }
    let mut state = captured.lock().unwrap_or_else(|e| e.into_inner());
    std::mem::take(&mut *state)
}

/// Owns the child until it has been waited for; dropping it earlier (an
/// early error return) kills and reaps it, so no running process or zombie
/// is left behind.
struct Reaper(Option<Child>);

impl Drop for Reaper {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Why waiting for the child stopped.
enum Ended {
    Exited(ExitStatus),
    /// The client deadline passed; the child was killed and reaped.
    DeadlinePassed,
}

/// Poll the child until it exits, or until `deadline` passes and it is
/// killed. Either way the child has been reaped when this returns `Ok`.
fn wait_for_exit(reaper: &mut Reaper, deadline: Option<Instant>) -> std::io::Result<Ended> {
    let mut pause = Duration::from_millis(1);
    loop {
        let Some(child) = reaper.0.as_mut() else {
            return Err(std::io::Error::other("the child was already reaped"));
        };
        if let Some(status) = child.try_wait()? {
            reaper.0 = None;
            return Ok(Ended::Exited(status));
        }
        let now = Instant::now();
        if let Some(deadline) = deadline {
            if now >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                reaper.0 = None;
                return Ok(Ended::DeadlinePassed);
            }
        }
        let sleep = deadline.map_or(pause, |d| pause.min(d.saturating_duration_since(now)));
        std::thread::sleep(sleep);
        pause = (pause * 2).min(MAX_POLL_INTERVAL);
    }
}

impl CliTransport {
    pub(crate) fn new(binary: PathBuf, child_env: Vec<(OsString, OsString)>) -> Self {
        Self { binary, child_env }
    }

    /// Run one invocation and return its exit code and envelope.
    ///
    /// `argv` excludes the program name. `stdin` is written whole to the
    /// child's standard input and then closed (what `type --stdin` and
    /// `element-action … --value-stdin` read); without it the child's stdin is
    /// `/dev/null`. Secrets therefore travel over a pipe, never in `argv`.
    ///
    /// `deadline` is the client-side bound (module docs): a child still
    /// running then is killed, and the outcome is unknown.
    pub(crate) fn run(
        &self,
        verb: &str,
        argv: &[String],
        stdin: Option<&str>,
        deadline: Option<Instant>,
    ) -> Result<RawOutcome, GuiAssertError> {
        let internal = |message: String| GuiAssertError::Internal {
            verb: verb.to_string(),
            message,
        };

        let mut command = Command::new(&self.binary);
        command
            .args(argv)
            .envs(self.child_env.iter().map(|(k, v)| (k, v)))
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = command.spawn().map_err(|e| self.spawn_error(verb, &e))?;
        let pipes = (child.stdin.take(), child.stdout.take(), child.stderr.take());
        let mut reaper = Reaper(Some(child));
        let (stdin_pipe, Some(stdout), Some(stderr)) = pipes else {
            return Err(internal(
                "the child's output pipes were not created".to_string(),
            ));
        };

        // Feed stdin from its own thread so a child that writes a large
        // envelope before reading its input cannot deadlock against us. The
        // thread ends when the write completes or the pipe closes, which the
        // child's exit (or its kill) guarantees.
        if let (Some(text), Some(mut pipe)) = (stdin, stdin_pipe) {
            let bytes = text.as_bytes().to_vec();
            std::thread::spawn(move || {
                // A child that exits before reading everything closes the
                // pipe; its envelope then says what happened, so a write
                // error here is not itself a decision input.
                let _ = pipe.write_all(&bytes);
            });
        }

        let (stdout, stdout_reader) = spawn_reader(stdout, Keep::Head(MAX_ENVELOPE_BYTES));
        let (stderr, stderr_reader) = spawn_reader(stderr, Keep::Tail(STDERR_TAIL_BYTES));

        let ended = wait_for_exit(&mut reaper, deadline)
            .map_err(|e| internal(format!("waiting for {}: {e}", self.binary.display())))?;
        let drain_deadline = Instant::now() + PIPE_DRAIN_GRACE;
        let stdout = collect(&stdout, stdout_reader, drain_deadline);
        let stderr = collect(&stderr, stderr_reader, drain_deadline);

        let status = match ended {
            Ended::Exited(status) => status,
            Ended::DeadlinePassed => {
                return Err(GuiAssertError::StateUnknown {
                    verb: verb.to_string(),
                    message: format!(
                        "{} did not exit before the client deadline and was killed{}",
                        self.binary.display(),
                        stderr_tail(&stderr.bytes)
                    ),
                });
            }
        };

        let Some(exit) = status.code() else {
            return Err(internal(format!(
                "{} was killed by a signal ({status}){}",
                self.binary.display(),
                stderr_tail(&stderr.bytes)
            )));
        };

        let envelope = check_complete(&stdout)
            .and_then(|()| parse_single_line(&stdout.bytes))
            .map_err(|why| {
                internal(format!(
                    "{} exited {exit} without a contract envelope: {why}{}",
                    self.binary.display(),
                    stderr_tail(&stderr.bytes)
                ))
            })?;

        Ok(RawOutcome {
            exit: i64::from(exit),
            envelope,
        })
    }

    fn spawn_error(&self, verb: &str, error: &std::io::Error) -> GuiAssertError {
        match error.kind() {
            std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied => {
                GuiAssertError::CapabilityUnavailable {
                    verb: verb.to_string(),
                    feature: Some("guiassert".to_string()),
                    reason: Some("missing-binary".to_string()),
                    message: format!(
                        "the GuiAssert binary `{}` is missing or not executable ({error})",
                        self.binary.display()
                    ),
                    remedy: Some(
                        format!(
                            "enter the Agent Harbor Nix dev shell or install the `ah` package \
                             (both provide `guiassert`), or point {} at a guiassert binary",
                            crate::config::BIN_ENV
                        )
                        .into(),
                    ),
                }
            }
            _ => GuiAssertError::Internal {
                verb: verb.to_string(),
                message: format!("spawning {}: {error}", self.binary.display()),
            },
        }
    }
}

/// stdout must have been read whole before it is parsed: an overflow, a read
/// error, or a pipe still held open by a process the verb started all mean
/// the line may be incomplete, and a partial envelope is never parsed.
fn check_complete(stdout: &Captured) -> Result<(), String> {
    if stdout.overflowed {
        return Err(format!(
            "stdout exceeded the {MAX_ENVELOPE_BYTES}-byte envelope limit"
        ));
    }
    if let Some(error) = &stdout.error {
        return Err(format!("reading stdout failed: {error}"));
    }
    if !stdout.finished {
        return Err(
            "stdout was still open after the process exited (a process it started holds it)"
                .to_string(),
        );
    }
    Ok(())
}

/// The child's stdout must be exactly one line of JSON (a trailing newline is
/// allowed). Anything else — nothing, two lines, not JSON — is not an
/// envelope.
fn parse_single_line(stdout: &[u8]) -> Result<serde_json::Value, String> {
    let text = std::str::from_utf8(stdout).map_err(|e| format!("stdout is not UTF-8: {e}"))?;
    let line = text.strip_suffix('\n').unwrap_or(text);
    if line.is_empty() {
        return Err("stdout was empty".to_string());
    }
    if line.contains('\n') {
        return Err("stdout held more than one line".to_string());
    }
    serde_json::from_str(line).map_err(|e| format!("stdout is not JSON: {e}"))
}

fn stderr_tail(stderr: &[u8]) -> String {
    if stderr.is_empty() {
        return String::new();
    }
    let start = stderr.len().saturating_sub(STDERR_TAIL_BYTES);
    format!(
        "; stderr: {}",
        String::from_utf8_lossy(&stderr[start..]).trim_end()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exactly_one_line_of_json_is_an_envelope() {
        assert!(parse_single_line(b"{\"ok\":true}\n").is_ok());
        assert!(parse_single_line(b"{\"ok\":true}").is_ok());
        assert!(parse_single_line(b"").is_err());
        assert!(parse_single_line(b"\n").is_err());
        assert!(parse_single_line(b"{\"ok\":true}\n{\"ok\":true}\n").is_err());
        assert!(parse_single_line(b"usage: guiassert ...\n").is_err());
    }

    #[test]
    fn a_missing_binary_is_a_capability_error_naming_guiassert() {
        let cli = CliTransport::new(PathBuf::from("/nonexistent/guiassert-for-test"), Vec::new());
        let err = cli.run("version", &["version".to_string()], None, None).unwrap_err();
        assert_eq!(err.code(), "capability-unavailable");
        assert_eq!(err.feature(), Some("guiassert"));
    }

    #[test]
    fn readers_keep_a_bounded_head_or_tail_and_drain_the_rest() {
        let data: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let (head, reader) = spawn_reader(std::io::Cursor::new(data.clone()), Keep::Head(1000));
        let head = collect(&head, reader, Instant::now() + Duration::from_secs(5));
        assert!(head.finished && head.overflowed);
        assert_eq!(head.bytes, data[..1000]);
        assert!(
            check_complete(&head).is_err(),
            "an overflow is never parsed"
        );

        let (tail, reader) = spawn_reader(std::io::Cursor::new(data.clone()), Keep::Tail(1000));
        let tail = collect(&tail, reader, Instant::now() + Duration::from_secs(5));
        assert!(tail.finished && !tail.overflowed);
        assert_eq!(tail.bytes, data[data.len() - 1000..]);
    }

    /// A `sh` stand-in for a misbehaving binary: the transport's bounds are
    /// properties of process handling, which no well-behaved GuiAssert build
    /// exercises (the fixture-backed contract tests cover the real binary).
    #[cfg(unix)]
    fn shell(script: &str) -> (tempfile::TempDir, CliTransport) {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("fake-guiassert");
        std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).expect("write script");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        (dir, CliTransport::new(path, Vec::new()))
    }

    #[cfg(unix)]
    #[test]
    fn a_child_past_the_client_deadline_is_killed_and_the_outcome_unknown() {
        let (_dir, cli) = shell("sleep 30");
        let started = Instant::now();
        let err = cli
            .run(
                "click",
                &[],
                None,
                Some(Instant::now() + Duration::from_millis(200)),
            )
            .unwrap_err();
        assert_eq!(err.code(), "state-unknown", "{err}");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the deadline bounded the call: {:?}",
            started.elapsed()
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_descendant_holding_stdout_does_not_wedge_the_call() {
        // The envelope is printed and `guiassert` exits, but a background
        // process it started keeps stdout open (an app-launched application
        // inheriting the pipe).
        let (_dir, cli) = shell(
            r#"printf '%s\n' '{"ok":true,"verb":"app-launch","data":{}}'; sleep 30 & exit 0"#,
        );
        let started = Instant::now();
        let err = cli.run("app-launch", &[], None, None).unwrap_err();
        assert_eq!(err.code(), "internal", "{err}");
        assert!(err.to_string().contains("still open"), "{err}");
        assert!(
            started.elapsed() < PIPE_DRAIN_GRACE + Duration::from_secs(5),
            "bounded by the drain grace: {:?}",
            started.elapsed()
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_oversized_envelope_is_an_internal_error_not_a_truncated_parse() {
        let (_dir, cli) = shell(&format!(
            "head -c {} /dev/zero | tr '\\0' 'x'; exit 0",
            MAX_ENVELOPE_BYTES + 1
        ));
        let err = cli.run("tree", &[], None, None).unwrap_err();
        assert_eq!(err.code(), "internal", "{err}");
        assert!(err.to_string().contains("envelope limit"), "{err}");
    }
}
