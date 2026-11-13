// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Forks made as a **separate short-lived process** of the agent's own CLI.
//!
//! - **Claude Code**: `claude -p --resume <id> --fork-session`
//!   (<https://code.claude.com/docs/en/cli-reference>). The fork also gets
//!   `--no-session-persistence`, so it writes no transcript and leaves nothing
//!   behind when it exits; measured against 2.1.272 it does not change the
//!   request prefix. A parent with a turn in flight is forked at its latest
//!   completed turn with the hidden `--resume-session-at <entry uuid>` flag,
//!   whose value is the transcript `uuid` of that turn's final assistant entry
//!   ([`claude_latest_completed_turn`]).
//! - **Codex**: `codex exec fork [--ephemeral] <id> -` with the question on
//!   stdin. `codex fork` is the interactive picker and is not used. Only an
//!   ephemeral fork can keep the parent's `prompt_cache_key` (Codex 0.155+).
//!   `codex exec fork` has no fork-point flag, so a busy Codex CLI parent cannot
//!   be forked this way ([`super::ForkPointError::ParentBusyUnsupported`]).
//!
//! The question is always passed on stdin, never as an argument, so a question
//! that starts with `-` cannot be read as a flag.

use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::{Duration, SystemTime};

use anyhow::{Context as _, Result, bail};
use serde_json::Value;
use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;

use super::ForkPointError;

/// Which CLI fork to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessForkKind {
    /// `claude -p --resume <id> --fork-session`.
    ClaudeCode {
        /// The parent's transcript `uuid` to fork at, for a busy parent.
        resume_session_at: Option<String>,
    },
    /// `codex exec fork [--ephemeral] <id> -`.
    Codex {
        /// Whether to pass `--ephemeral`.
        ephemeral: bool,
    },
}

/// Everything needed to run one process fork.
#[derive(Debug, Clone)]
pub struct ProcessForkSpec {
    /// Claude Code or Codex, and its fork options.
    pub kind: ProcessForkKind,
    /// The agent binary.
    pub program: PathBuf,
    /// Arguments that precede the fork arguments: for Codex, its `-c`
    /// overrides go here (`codex exec <these> --json fork …`); for Claude,
    /// options such as `--model`.
    pub agent_args: Vec<String>,
    /// The parent's agent-native session (Claude) or thread (Codex) ID.
    pub parent_native_session_id: String,
    /// The parent's working directory, which the fork runs in.
    pub working_dir: PathBuf,
    /// Environment for the fork: the parent's environment, with the fork's
    /// own proxy credential in place of the parent's.
    pub env: Vec<(String, String)>,
    /// Environment variables to remove from the inherited environment.
    pub env_remove: Vec<String>,
    /// The question the fork answers.
    pub question: String,
    /// How long the fork may run.
    pub timeout: Duration,
    /// File the fork's stderr is appended to.
    pub stderr_log: Option<PathBuf>,
}

/// What a finished process fork produced.
#[derive(Debug, Clone)]
pub struct ProcessForkOutcome {
    /// The fork's answer.
    pub answer: String,
    /// The agent-native ID the fork ran under.
    pub fork_native_session_id: Option<String>,
    /// The process's exit status: the fork has exited when this exists.
    pub exit_status: ExitStatus,
    /// The process ID it ran as, for verifying it is gone.
    pub pid: Option<u32>,
    /// When the process was started and when it exited.
    pub started_at: SystemTime,
    /// When the process exited.
    pub finished_at: SystemTime,
}

impl ProcessForkSpec {
    /// The command line, minus the program.
    ///
    /// # Errors
    ///
    /// Claude Code's resume of the parent (the recovery capability
    /// registry's recipe) refuses the parent's id.
    pub fn args(&self) -> Result<Vec<String>> {
        let mut args = Vec::new();
        match &self.kind {
            ProcessForkKind::ClaudeCode { resume_session_at } => {
                args.extend([
                    "-p".to_string(),
                    "--output-format".to_string(),
                    "json".to_string(),
                ]);
                args.extend(self.agent_args.iter().cloned());
                // The parent's resume, then the switch that forks it.
                args.extend(claude_resume_of(&self.parent_native_session_id)?);
                args.extend([
                    "--fork-session".to_string(),
                    "--no-session-persistence".to_string(),
                ]);
                if let Some(entry) = resume_session_at {
                    args.push(format!("--resume-session-at={entry}"));
                }
            }
            ProcessForkKind::Codex { ephemeral } => {
                args.push("exec".to_string());
                args.extend(self.agent_args.iter().cloned());
                args.extend(["--json".to_string(), "fork".to_string()]);
                if *ephemeral {
                    args.push("--ephemeral".to_string());
                }
                args.push(self.parent_native_session_id.clone());
                // `-` reads the prompt from stdin.
                args.push("-".to_string());
            }
        }
        Ok(args)
    }

    /// Run the fork to completion: it answers, the answer is returned, and
    /// the process has exited (its whole process group is killed on timeout).
    pub async fn run(&self) -> Result<ProcessForkOutcome> {
        let mut command = Command::new(&self.program);
        command.args(self.args()?);
        for key in &self.env_remove {
            command.env_remove(key);
        }
        command.envs(self.env.iter().cloned());
        super::set_working_dir(&mut command, &self.working_dir);
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).kill_on_drop(true);
        match &self.stderr_log {
            Some(path) => {
                let file = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                    .with_context(|| format!("open fork stderr log {}", path.display()))?;
                command.stderr(file);
            }
            None => {
                command.stderr(Stdio::null());
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            command.as_std_mut().process_group(0);
        }

        let started_at = SystemTime::now();
        let mut child =
            command.spawn().with_context(|| format!("spawn {}", self.program.display()))?;
        let pid = child.id();
        let mut stdin = child.stdin.take().context("fork stdin")?;
        stdin.write_all(self.question.as_bytes()).await.context("write the question")?;
        stdin.shutdown().await.context("close the fork's stdin")?;
        drop(stdin);

        let output = match tokio::time::timeout(self.timeout, child.wait_with_output()).await {
            Ok(output) => output.context("wait for the fork")?,
            Err(_) => {
                kill_group(pid);
                bail!(
                    "the {:?} fork of {} did not finish within {:?}",
                    self.kind,
                    self.parent_native_session_id,
                    self.timeout
                );
            }
        };
        let finished_at = SystemTime::now();
        // A fork that spawned helpers must not leave them running.
        kill_group(pid);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let (answer, fork_native_session_id) = match &self.kind {
            ProcessForkKind::ClaudeCode { .. } => parse_claude_print_json(&stdout)?,
            ProcessForkKind::Codex { .. } => parse_codex_exec_jsonl(&stdout)?,
        };
        if !output.status.success() {
            bail!(
                "the fork exited with {}; answer so far: {answer:?}",
                output.status
            );
        }
        Ok(ProcessForkOutcome {
            answer,
            fork_native_session_id,
            exit_status: output.status,
            pid,
            started_at,
            finished_at,
        })
    }
}

/// Refuse a process fork of a busy Codex CLI parent: `codex exec fork` has no
/// way to stop before the turn in flight.
pub fn ensure_codex_parent_idle(parent_busy: bool) -> Result<(), ForkPointError> {
    if parent_busy {
        Err(ForkPointError::ParentBusyUnsupported {
            mechanism: "codex_exec_fork",
        })
    } else {
        Ok(())
    }
}

/// The transcript `uuid` of the final assistant entry of the parent's latest
/// **completed** turn, when the transcript holds a later, unfinished turn.
///
/// Returns `Ok(None)` when the transcript ends with a completed turn (nothing
/// to cut), and `Err` when there is no completed turn at all. A turn is
/// complete when its last assistant entry has `stop_reason: "end_turn"`; a
/// user entry after it opens the turn in flight.
pub fn claude_latest_completed_turn(transcript: &Path) -> Result<Option<String>> {
    let text = std::fs::read_to_string(transcript)
        .with_context(|| format!("read Claude transcript {}", transcript.display()))?;
    let mut last_completed: Option<(usize, String)> = None;
    let mut last_conversational = 0usize;
    for (index, line) in text.lines().enumerate() {
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match entry.get("type").and_then(Value::as_str) {
            Some("assistant") => {
                last_conversational = index;
                if entry.pointer("/message/stop_reason").and_then(Value::as_str) == Some("end_turn")
                {
                    if let Some(uuid) = entry.get("uuid").and_then(Value::as_str) {
                        last_completed = Some((index, uuid.to_string()));
                    }
                }
            }
            Some("user") => last_conversational = index,
            _ => {}
        }
    }
    let Some((index, uuid)) = last_completed else {
        return Err(ForkPointError::NoCompletedTurn.into());
    };
    Ok((last_conversational > index).then_some(uuid))
}

/// Parse `claude -p --output-format json` output: `{"result", "session_id",
/// "is_error"}`.
fn parse_claude_print_json(stdout: &str) -> Result<(String, Option<String>)> {
    let value: Value = serde_json::from_str(stdout.trim())
        .with_context(|| format!("Claude Code printed no JSON result: {stdout:?}"))?;
    if value.get("is_error").and_then(Value::as_bool) == Some(true) {
        bail!("Claude Code reported an error: {value}");
    }
    let answer = value
        .get("result")
        .and_then(Value::as_str)
        .context("Claude Code result has no `result`")?
        .to_string();
    let session = value.get("session_id").and_then(Value::as_str).map(str::to_string);
    Ok((answer, session))
}

/// Parse `codex exec --json` output: `thread.started` names the thread and the
/// last `agent_message` item is the answer.
fn parse_codex_exec_jsonl(stdout: &str) -> Result<(String, Option<String>)> {
    let mut thread = None;
    let mut answer = None;
    for line in stdout.lines() {
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match event.get("type").and_then(Value::as_str) {
            Some("thread.started") => {
                thread = event.get("thread_id").and_then(Value::as_str).map(str::to_string);
            }
            Some("item.completed")
                if event.pointer("/item/type").and_then(Value::as_str) == Some("agent_message") =>
            {
                answer = event.pointer("/item/text").and_then(Value::as_str).map(str::to_string);
            }
            Some("turn.failed") => bail!("Codex reported a failed turn: {event}"),
            _ => {}
        }
    }
    let answer = answer.with_context(|| format!("Codex printed no agent message: {stdout:?}"))?;
    Ok((answer, thread))
}

/// `--resume <parent>`: Claude Code's resume of `parent`, rendered by the
/// recovery capability registry, which refuses an id that is not a session
/// UUID.
fn claude_resume_of(parent: &str) -> Result<Vec<String>> {
    ah_recovery_capability::registry()
        .native_resume(ah_domain_types::AgentSoftware::Claude)
        .map_err(|refusal| anyhow::anyhow!("{refusal}"))?
        .passthrough_args(parent)
        .with_context(|| format!("Claude Code cannot resume the fork's parent {parent:?}"))
}

fn kill_group(pid: Option<u32>) {
    #[cfg(unix)]
    if let Some(pid) = pid.and_then(|pid| libc::pid_t::try_from(pid).ok()) {
        // SAFETY: kill(2) on the process group this module created; ESRCH
        // (already gone) is the common and harmless case.
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    let _ = pid;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Claude Code session id: the registry's identity format is a UUID.
    const CLAUDE_PARENT: &str = "0199a1b2-3c4d-7e5f-8a9b-0c1d2e3f4a5b";

    fn spec(kind: ProcessForkKind) -> ProcessForkSpec {
        ProcessForkSpec {
            kind,
            program: PathBuf::from("agent"),
            agent_args: vec!["-c".into(), "model=\"m\"".into()],
            parent_native_session_id: "parent-1".into(),
            working_dir: PathBuf::from("/work"),
            env: vec![],
            env_remove: vec![],
            question: "-not-a-flag".into(),
            timeout: Duration::from_secs(1),
            stderr_log: None,
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn claude_fork_resumes_forks_and_persists_nothing() {
        let mut claude = spec(ProcessForkKind::ClaudeCode {
            resume_session_at: Some("entry-7".into()),
        });
        claude.parent_native_session_id = CLAUDE_PARENT.into();
        let args = claude.args().expect("a session UUID renders");
        assert_eq!(&args[..3], ["-p", "--output-format", "json"]);
        let tail = &args[args.len() - 5..];
        assert_eq!(
            tail,
            [
                "--resume",
                CLAUDE_PARENT,
                "--fork-session",
                "--no-session-persistence",
                "--resume-session-at=entry-7"
            ]
        );
        assert!(
            !args.iter().any(|arg| arg == "-not-a-flag"),
            "the question goes on stdin"
        );
        // A parent id that is not a session UUID is refused, not passed on.
        assert!(
            spec(ProcessForkKind::ClaudeCode {
                resume_session_at: None
            })
            .args()
            .is_err()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn codex_fork_reads_the_question_from_stdin() {
        let ephemeral = spec(ProcessForkKind::Codex { ephemeral: true }).args().expect("codex");
        assert_eq!(
            ephemeral,
            [
                "exec",
                "-c",
                "model=\"m\"",
                "--json",
                "fork",
                "--ephemeral",
                "parent-1",
                "-"
            ]
        );
        let durable = spec(ProcessForkKind::Codex { ephemeral: false }).args().expect("codex");
        assert!(!durable.iter().any(|arg| arg == "--ephemeral"));
        assert!(ensure_codex_parent_idle(true).is_err());
        assert!(ensure_codex_parent_idle(false).is_ok());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn output_parsers_read_answers_and_ids() {
        let (answer, session) = parse_claude_print_json(
            r#"{"type":"result","result":"FORK-ANSWER","session_id":"s-2","is_error":false}"#,
        )
        .expect("claude result");
        assert_eq!(
            (answer.as_str(), session.as_deref()),
            ("FORK-ANSWER", Some("s-2"))
        );
        assert!(parse_claude_print_json(r#"{"result":"x","is_error":true}"#).is_err());

        let jsonl = concat!(
            r#"{"type":"thread.started","thread_id":"t-9"}"#,
            "\n",
            r#"{"type":"item.completed","item":{"type":"error","message":"warn"}}"#,
            "\n",
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"ANSWER"}}"#,
            "\n",
            r#"{"type":"turn.completed"}"#
        );
        let (answer, thread) = parse_codex_exec_jsonl(jsonl).expect("codex result");
        assert_eq!(
            (answer.as_str(), thread.as_deref()),
            ("ANSWER", Some("t-9"))
        );
        assert!(parse_codex_exec_jsonl(r#"{"type":"turn.failed","error":{}}"#).is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn latest_completed_claude_turn_is_found_only_when_a_later_turn_is_open() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("t.jsonl");
        let idle = [
            r#"{"type":"user","uuid":"u1"}"#,
            r#"{"type":"assistant","uuid":"a1","message":{"stop_reason":"end_turn"}}"#,
            r#"{"type":"last-prompt"}"#,
        ]
        .join("\n");
        std::fs::write(&path, &idle).expect("write");
        assert_eq!(claude_latest_completed_turn(&path).expect("idle"), None);

        let busy = format!(
            "{idle}\n{}\n{}",
            r#"{"type":"user","uuid":"u2"}"#,
            r#"{"type":"assistant","uuid":"a2","message":{"stop_reason":"tool_use"}}"#
        );
        std::fs::write(&path, busy).expect("write");
        assert_eq!(
            claude_latest_completed_turn(&path).expect("busy").as_deref(),
            Some("a1")
        );

        std::fs::write(&path, r#"{"type":"user","uuid":"u1"}"#).expect("write");
        assert!(claude_latest_completed_turn(&path).is_err());
    }
}
