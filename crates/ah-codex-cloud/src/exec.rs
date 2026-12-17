// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Starting and steering Codex Cloud threads through the Codex CLI
//! (`specs/Cloud-Environments.md` § Per-service routes, "Launch").
//!
//! A launch is `codex exec --cloud --env <ENV_ID> --json -- <prompt>`, a
//! message to a running thread `codex exec --cloud --json resume -- <thread>
//! <message>` (the `codex cloud` subcommands were removed on 2026-12-02). With
//! `--json` the CLI writes one JSON event per line to stdout
//! (`codex-rs/exec/src/exec_events.rs`): `thread.started` with the
//! `thread_id` once the thread exists, `turn.started` once Codex admitted the
//! turn, then items, and `turn.completed`, `turn.failed` or `error`.
//!
//! `codex exec` stays attached until the turn ends, which for a cloud task
//! is minutes to hours. So the launcher starts it detached (its own process
//! group, so a Ctrl-C at the caller's terminal does not reach it: the CLI
//! interrupts the cloud turn on SIGINT), sends its output to a log file, and
//! returns as soon as the log shows the turn admitted. The CLI keeps running
//! and ends on its own when the turn does; the thread itself is followed
//! through the ThreadService ([`crate::threads`]), not through this log.
//!
//! The admission is the point of no return: `thread.started` is printed
//! before the turn is submitted, so a launcher that stopped there could leave
//! a thread without its prompt. A launch that ends without `turn.started`
//! reports why (the CLI's `turn.failed` or `error` message, else its exit
//! status and the end of its stderr), naming the thread when one was created
//! so it is checked before another launch.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use serde_json::Value;

use crate::threads::is_safety_block;

/// The Codex CLI program when none is configured.
pub const DEFAULT_PROGRAM: &str = "codex";
/// The environment variable naming another Codex CLI program.
pub const PROGRAM_ENV: &str = "AH_CODEX_BIN";
/// How long a launch waits for the turn's admission.
pub const DEFAULT_ADMISSION_TIMEOUT: Duration = Duration::from_secs(150);
/// How often the log is read while waiting.
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(200);
/// The most characters of the CLI's stderr an error keeps.
pub const STDERR_TAIL_CHARS: usize = 600;

/// What to run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExecRequest {
    /// A new thread in a saved environment.
    Start {
        /// The environment configuration id (`codex exec --cloud --env`).
        environment_id: String,
        /// The prompt.
        prompt: String,
    },
    /// A message to an existing thread.
    Resume {
        /// The thread.
        thread_id: String,
        /// The message.
        message: String,
    },
}

impl ExecRequest {
    /// The CLI's arguments. Every value follows `--`, so a prompt starting
    /// with `-` is never read as a flag.
    pub fn args(&self) -> Vec<String> {
        let mut args: Vec<String> = ["exec", "--cloud", "--json", "--skip-git-repo-check"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        match self {
            Self::Start {
                environment_id,
                prompt,
            } => {
                args.extend(["--env".to_owned(), environment_id.clone()]);
                args.extend(["--".to_owned(), prompt.clone()]);
            }
            Self::Resume { thread_id, message } => {
                args.extend([
                    "resume".to_owned(),
                    "--".to_owned(),
                    thread_id.clone(),
                    message.clone(),
                ]);
            }
        }
        args
    }
}

/// A turn Codex admitted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Admitted {
    /// The thread.
    pub thread_id: String,
    /// The CLI's event log (it keeps writing until the turn ends).
    pub log: PathBuf,
    /// Whether the turn already ended (a short turn can end before the
    /// launcher looks).
    pub completed: bool,
}

/// Why a launch or message was not admitted.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ExecError {
    /// The CLI could not be started.
    #[error("could not run the Codex CLI {program}: {detail}")]
    Spawn {
        /// The program.
        program: String,
        /// Why.
        detail: String,
    },
    /// Codex refused the turn (a `turn.failed` or `error` event).
    #[error("Codex refused the turn{}: {message}", thread_suffix(.thread_id))]
    Refused {
        /// The thread, when one was created.
        thread_id: Option<String>,
        /// The CLI's message.
        message: String,
    },
    /// Codex's safety filter refused the turn.
    #[error("Codex's safety filter blocked the turn{}: {message}", thread_suffix(.thread_id))]
    SafetyBlocked {
        /// The thread, when one was created.
        thread_id: Option<String>,
        /// The CLI's message.
        message: String,
    },
    /// The CLI exited before the turn was admitted.
    #[error(
        "the Codex CLI exited with {status} before the turn was admitted{}: {stderr}",
        thread_suffix(.thread_id)
    )]
    Exited {
        /// The thread, when one was created.
        thread_id: Option<String>,
        /// The exit status.
        status: String,
        /// The end of its stderr.
        stderr: String,
    },
    /// No admission within the wait. The CLI keeps running.
    #[error(
        "the Codex CLI did not report the turn admitted within {seconds} s{}; check the thread \
         before launching again",
        thread_suffix(.thread_id)
    )]
    Timeout {
        /// The thread, when one was created.
        thread_id: Option<String>,
        /// The wait.
        seconds: u64,
    },
    /// The log could not be written or read.
    #[error("the Codex CLI's log {path}: {detail}")]
    Log {
        /// The log.
        path: String,
        /// Why.
        detail: String,
    },
}

fn thread_suffix(thread_id: &Option<String>) -> String {
    thread_id.as_deref().map(|t| format!(" (thread {t})")).unwrap_or_default()
}

impl ExecError {
    /// The stable code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Spawn { .. } => "codex_cli_missing",
            Self::Refused { .. } => "launch_refused",
            Self::SafetyBlocked { .. } => "safety_blocked",
            Self::Exited { .. } => "launch_failed",
            Self::Timeout { .. } => "launch_timeout",
            Self::Log { .. } => "launch_failed",
        }
    }

    /// The thread the failed launch created, if any.
    pub fn thread_id(&self) -> Option<&str> {
        match self {
            Self::Refused { thread_id, .. }
            | Self::SafetyBlocked { thread_id, .. }
            | Self::Exited { thread_id, .. }
            | Self::Timeout { thread_id, .. } => thread_id.as_deref(),
            Self::Spawn { .. } | Self::Log { .. } => None,
        }
    }
}

/// What the event log showed so far.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LogFacts {
    /// `thread.started`'s id.
    pub thread_id: Option<String>,
    /// `turn.started` was seen.
    pub turn_started: bool,
    /// `turn.completed` was seen.
    pub turn_completed: bool,
    /// The message of the first `turn.failed` or `error`.
    pub failure: Option<String>,
}

/// Reads the CLI's JSONL events (module docs). Lines that are not JSON
/// events (a partial last line, other output) are skipped.
pub fn read_log(text: &str) -> LogFacts {
    let mut facts = LogFacts::default();
    for line in text.lines() {
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match event.get("type").and_then(Value::as_str) {
            Some("thread.started") => {
                if let Some(id) = event.get("thread_id").and_then(Value::as_str) {
                    facts.thread_id.get_or_insert_with(|| id.to_owned());
                }
            }
            Some("turn.started") => facts.turn_started = true,
            Some("turn.completed") => facts.turn_completed = true,
            Some("turn.failed") => {
                let message = event
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("the turn failed");
                facts.failure.get_or_insert_with(|| message.to_owned());
            }
            Some("error") => {
                let message =
                    event.get("message").and_then(Value::as_str).unwrap_or("the stream failed");
                facts.failure.get_or_insert_with(|| message.to_owned());
            }
            _ => {}
        }
    }
    facts
}

/// Runs the Codex CLI (module docs).
#[derive(Clone, Debug)]
pub struct ExecLauncher {
    program: PathBuf,
    codex_home: Option<PathBuf>,
    log_dir: PathBuf,
    admission_timeout: Duration,
    poll_interval: Duration,
}

impl ExecLauncher {
    /// A launcher of `program` writing its logs under `log_dir`;
    /// `codex_home` is passed as `CODEX_HOME` when given.
    pub fn new(program: impl Into<PathBuf>, codex_home: Option<PathBuf>, log_dir: PathBuf) -> Self {
        Self {
            program: program.into(),
            codex_home,
            log_dir,
            admission_timeout: DEFAULT_ADMISSION_TIMEOUT,
            poll_interval: DEFAULT_POLL_INTERVAL,
        }
    }

    /// The same launcher with another wait.
    pub fn with_timing(mut self, admission_timeout: Duration, poll_interval: Duration) -> Self {
        self.admission_timeout = admission_timeout;
        self.poll_interval = poll_interval;
        self
    }

    /// Where the logs go.
    pub fn log_dir(&self) -> &Path {
        &self.log_dir
    }

    /// Runs `request` and waits for the turn's admission.
    pub async fn run(&self, request: &ExecRequest) -> Result<Admitted, ExecError> {
        let log_error = |path: &Path, e: std::io::Error| ExecError::Log {
            path: path.display().to_string(),
            detail: e.to_string(),
        };
        std::fs::create_dir_all(&self.log_dir).map_err(|e| log_error(&self.log_dir, e))?;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let stem = format!("codex-exec-{stamp}-{}", std::process::id());
        let log = self.log_dir.join(format!("{stem}.jsonl"));
        let err_log = self.log_dir.join(format!("{stem}.stderr"));
        let stdout = File::create(&log).map_err(|e| log_error(&log, e))?;
        let stderr = File::create(&err_log).map_err(|e| log_error(&err_log, e))?;

        let mut command = Command::new(&self.program);
        command
            .args(request.args())
            // Not the caller's checkout: a saved environment brings its own
            // repositories, and the CLI must not read this directory's
            // project configuration into a cloud turn.
            .current_dir(&self.log_dir)
            .stdin(Stdio::null())
            .stdout(stdout)
            .stderr(stderr);
        if let Some(home) = &self.codex_home {
            command.env(crate::login::CODEX_HOME_ENV, home);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            // Its own process group: the caller's Ctrl-C must not interrupt
            // the cloud turn (module docs).
            command.process_group(0);
        }
        let mut child = ah_process_output::spawn(&mut command).map_err(|e| ExecError::Spawn {
            program: self.program.display().to_string(),
            detail: e.to_string(),
        })?;

        let deadline = tokio::time::Instant::now() + self.admission_timeout;
        let outcome = loop {
            let text = std::fs::read_to_string(&log).map_err(|e| log_error(&log, e))?;
            let facts = read_log(&text);
            let exited = child.try_wait().map_err(|e| log_error(&log, e))?;
            if let Some(outcome) = decide(&facts, exited.map(|s| s.to_string()), || {
                tail(&std::fs::read_to_string(&err_log).unwrap_or_default())
            }) {
                break outcome.map(|completed| Admitted {
                    thread_id: facts.thread_id.clone().unwrap_or_default(),
                    log: log.clone(),
                    completed,
                });
            }
            if tokio::time::Instant::now() >= deadline {
                break Err(ExecError::Timeout {
                    thread_id: facts.thread_id,
                    seconds: self.admission_timeout.as_secs(),
                });
            }
            tokio::time::sleep(self.poll_interval).await;
        };
        // The CLI runs on until the turn ends; reap it when it does, so no
        // zombie is left behind in a long-lived caller.
        let reaper =
            std::thread::Builder::new().name("codex-exec-reaper".into()).spawn(move || {
                let _ = child.wait();
            });
        drop(reaper);
        outcome
    }
}

/// The launch's outcome from the log so far and the CLI's exit, or `None`
/// to keep waiting. `Ok(completed)` once the turn was admitted.
fn decide(
    facts: &LogFacts,
    exited: Option<String>,
    stderr: impl FnOnce() -> String,
) -> Option<Result<bool, ExecError>> {
    if facts.turn_started && facts.thread_id.is_some() {
        return Some(Ok(facts.turn_completed));
    }
    if let Some(message) = &facts.failure {
        let thread_id = facts.thread_id.clone();
        let message = message.clone();
        return Some(Err(if is_safety_block(&message) {
            ExecError::SafetyBlocked { thread_id, message }
        } else {
            ExecError::Refused { thread_id, message }
        }));
    }
    exited.map(|status| {
        Err(ExecError::Exited {
            thread_id: facts.thread_id.clone(),
            status,
            stderr: stderr(),
        })
    })
}

/// The end of `text`, at most [`STDERR_TAIL_CHARS`] characters.
fn tail(text: &str) -> String {
    let text = text.trim();
    let count = text.chars().count();
    if count <= STDERR_TAIL_CHARS {
        return text.to_owned();
    }
    let skip = count - STDERR_TAIL_CHARS;
    format!("…{}", text.chars().skip(skip).collect::<String>())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn args_put_every_value_after_the_separator() {
        let start = ExecRequest::Start {
            environment_id: "u~asenvcfg_1".into(),
            prompt: "--not-a-flag".into(),
        };
        assert_eq!(
            start.args(),
            [
                "exec",
                "--cloud",
                "--json",
                "--skip-git-repo-check",
                "--env",
                "u~asenvcfg_1",
                "--",
                "--not-a-flag"
            ]
        );
        let resume = ExecRequest::Resume {
            thread_id: "t".into(),
            message: "more".into(),
        };
        assert_eq!(&resume.args()[4..], ["resume", "--", "t", "more"]);
    }

    #[test]
    fn the_log_is_read_line_by_line_skipping_noise() {
        let text = concat!(
            "not json\n",
            r#"{"type":"thread.started","thread_id":"t-1"}"#,
            "\n",
            r#"{"type":"turn.started"}"#,
            "\n",
            r#"{"type":"item.completed","item":{"id":"i","type":"agent_message","text":"x"}}"#,
            "\n",
            r#"{"type":"turn.completed","usage":{}}"#,
            "\n",
            r#"{"type":"turn.fai"#
        );
        let facts = read_log(text);
        assert_eq!(facts.thread_id.as_deref(), Some("t-1"));
        assert!(facts.turn_started && facts.turn_completed);
        assert_eq!(facts.failure, None);
    }

    #[test]
    fn a_thread_without_an_admitted_turn_is_not_a_launch() {
        // `thread.started` alone: the prompt was not submitted yet.
        let facts = read_log(r#"{"type":"thread.started","thread_id":"t-1"}"#);
        assert_eq!(decide(&facts, None, String::new), None);
        let err = decide(&facts, Some("exit status: 1".into()), || "boom".into())
            .unwrap()
            .unwrap_err();
        assert_eq!(err.code(), "launch_failed");
        assert_eq!(err.thread_id(), Some("t-1"));
        assert!(err.to_string().contains("boom"));
    }

    #[test]
    fn failures_before_admission_are_named_and_safety_is_its_own_code() {
        let facts = read_log(concat!(
            r#"{"type":"thread.started","thread_id":"t-2"}"#,
            "\n",
            r#"{"type":"turn.failed","error":{"message":"This request was flagged under our cyber_policy"}}"#
        ));
        let err = decide(&facts, None, String::new).unwrap().unwrap_err();
        assert_eq!(err.code(), "safety_blocked");
        assert_eq!(err.thread_id(), Some("t-2"));

        let facts = read_log(r#"{"type":"error","message":"environment not found"}"#);
        let err = decide(&facts, None, String::new).unwrap().unwrap_err();
        assert_eq!(err.code(), "launch_refused");
        assert!(err.to_string().contains("environment not found"));
    }

    #[test]
    fn the_stderr_tail_is_bounded() {
        let long = "x".repeat(STDERR_TAIL_CHARS * 2);
        assert_eq!(tail(&long).chars().count(), STDERR_TAIL_CHARS + 1);
        assert_eq!(tail(" short \n"), "short");
    }
}
