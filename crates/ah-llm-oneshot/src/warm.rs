// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Warm one-shot sessions (specs/One-Shot-LLM-Calls.md § Latency, "Warm
//! sessions"): one long-lived non-interactive process of the same harness,
//! launched through `ah` the same way, that takes one question per turn over
//! the harness's own multi-turn input (the table's `warm-args`). It pays the
//! launch's set-up once per session instead of once per question.
//!
//! A session is per agent, model and answer schema (a caller's purpose has
//! one of each). It is replaced after `max_turns` questions, so that calls
//! stay independent of earlier turns, and after `idle` without a question.
//! Its account is the one its launch chose; a restart chooses again.
//!
//! The process runs through `ah <agent> --no-record`: a recorded launch does
//! not pass a piped standard input to the agent (the recorder reads input only
//! from a terminal), and `--non-interactive` needs the prompt at launch.

use std::ffi::OsString;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout};

use crate::answer::{AgentOutput, read_output};
use crate::launch::{Launcher, stop_group, work_dir};
use crate::schema::AnswerSchema;
use crate::table::{OneShotRow, SchemaForm};

/// How warm sessions are kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WarmSettings {
    /// A session ends after this long without a question (`warm_idle_s`,
    /// default 300 s).
    pub idle: Duration,
    /// A session is replaced after this many questions (`warm_max_turns`,
    /// default 20).
    pub max_turns: u32,
}

impl Default for WarmSettings {
    fn default() -> Self {
        Self {
            idle: Duration::from_secs(300),
            max_turns: 20,
        }
    }
}

/// What identifies a warm session's use: the agent, the model and the
/// answer schema's text.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WarmKey {
    pub agent: String,
    pub model: String,
    pub schema: Option<String>,
}

/// The arguments of a warm session's launch.
pub fn plan_warm(
    row: &OneShotRow,
    launcher: &Launcher,
    agent: &str,
    model: &str,
    schema: Option<&AnswerSchema>,
    call_dir: &Path,
) -> (Vec<OsString>, Vec<(std::path::PathBuf, String)>) {
    let work = work_dir(call_dir);
    let mut files = Vec::new();
    let mut args: Vec<OsString> = Vec::new();
    if let Some(mode) = &row.approval_mode {
        let layer = call_dir.join("ah-config.toml");
        files.push((
            layer.clone(),
            format!(
                "[agent-config.permissions]\napproval-mode = {}\n",
                toml::Value::String(mode.clone())
            ),
        ));
        args.push("--config".into());
        args.push(layer.into_os_string());
    }
    args.push(agent.into());
    args.push("--no-record".into());
    args.push("--cwd".into());
    args.push(work.clone().into_os_string());
    args.push("--model".into());
    args.push(model.into());
    args.extend(launcher.launch_args.iter().cloned());
    args.push("--".into());
    args.extend(row.warm_args.iter().map(OsString::from));
    if let (Some(schema), Some(option), Some(form)) = (schema, &row.schema_option, row.schema_form)
    {
        args.push(option.into());
        match form {
            SchemaForm::Inline => args.push(schema.text().into()),
            SchemaForm::File => {
                let file = work.join(".answer-schema.json");
                files.push((file.clone(), schema.text().to_string()));
                args.push(file.into_os_string());
            }
        }
    }
    args.extend(row.tools_off_args.iter().map(OsString::from));
    args.extend(row.extra_args.iter().map(OsString::from));
    (args, files)
}

/// The most of a warm session's standard error kept for a failure message.
const STDERR_TAIL: usize = 4096;

/// One running warm session.
pub struct WarmSession {
    child: Child,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    stderr_tail: Arc<Mutex<String>>,
    group: Option<u32>,
    call_dir: Option<tempfile::TempDir>,
    turns: u32,
    last_used: Instant,
    pub agent_version: String,
}

/// How a warm turn ended.
#[derive(Debug)]
pub enum TurnEnd {
    /// The agent answered; its output for the turn.
    Answered(AgentOutput),
    /// The deadline passed; the session is being stopped.
    TimedOut,
    /// The session's process ended or broke; why.
    Broken(String),
}

impl WarmSession {
    /// Start a session. The process boots on its own; the first turn waits
    /// for it.
    pub fn start(
        row: &OneShotRow,
        launcher: &Launcher,
        agent: &str,
        model: &str,
        schema: Option<&AnswerSchema>,
        agent_version: String,
    ) -> std::io::Result<Self> {
        let call_dir = tempfile::Builder::new().prefix("ah-oneshot-warm-").tempdir()?;
        let (args, files) = plan_warm(row, launcher, agent, model, schema, call_dir.path());
        let work = work_dir(call_dir.path());
        std::fs::create_dir_all(&work)?;
        for (path, contents) in &files {
            std::fs::write(path, contents)?;
        }
        let mut command = tokio::process::Command::new(&launcher.ah_program);
        command.args(&args);
        for (key, value) in row
            .env
            .iter()
            .map(|(k, v)| (OsString::from(k), Some(OsString::from(v))))
            .chain(launcher.env.iter().cloned())
        {
            match value {
                Some(value) => command.env(key, value),
                None => command.env_remove(key),
            };
        }
        command
            .current_dir(&work)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .kill_on_drop(true);
        let mut child = command.spawn()?;
        let group = child.id();
        let stdin = child.stdin.take().expect("stdin is piped");
        let stdout = child.stdout.take().expect("stdout is piped");
        let mut stderr = child.stderr.take().expect("stderr is piped");
        // Drain standard error so the pipe never fills, keeping its tail for
        // a failure message.
        let stderr_tail = Arc::new(Mutex::new(String::new()));
        let tail = Arc::clone(&stderr_tail);
        tokio::spawn(async move {
            let mut buffer = [0u8; 4096];
            while let Ok(read) = stderr.read(&mut buffer).await {
                if read == 0 {
                    break;
                }
                let mut tail = tail.lock().expect("stderr tail");
                tail.push_str(&String::from_utf8_lossy(&buffer[..read]));
                if tail.len() > STDERR_TAIL {
                    let mut cut = tail.len() - STDERR_TAIL;
                    while !tail.is_char_boundary(cut) {
                        cut += 1;
                    }
                    tail.drain(..cut);
                }
            }
        });
        Ok(Self {
            child,
            stdin,
            lines: BufReader::new(stdout).lines(),
            stderr_tail,
            group,
            call_dir: Some(call_dir),
            turns: 0,
            last_used: Instant::now(),
            agent_version,
        })
    }

    /// How many questions the session has answered.
    pub fn turns(&self) -> u32 {
        self.turns
    }

    /// Whether the session should be replaced before another question.
    pub fn is_spent(&self, settings: &WarmSettings, now: Instant) -> bool {
        self.turns >= settings.max_turns || now.duration_since(self.last_used) >= settings.idle
    }

    /// Ask one question; read the turn's result under `deadline`.
    ///
    /// After the first question, a row with a `fresh-thread` command sends it
    /// first, so the question sees none of the earlier turns
    /// (specs/One-Shot-LLM-Calls.md § Latency, "Calls must stay independent").
    pub async fn ask(&mut self, prompt: &str, row: &OneShotRow, deadline: Instant) -> TurnEnd {
        let fresh_thread = row.fresh_thread.as_deref().filter(|_| self.turns > 0);
        let turn = async {
            if let Some(command) = fresh_thread {
                self.send_and_read(command, row).await?;
            }
            self.send_and_read(prompt, row).await
        };
        let remaining = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(remaining, turn).await {
            Ok(Ok(output)) => {
                self.turns += 1;
                self.last_used = Instant::now();
                TurnEnd::Answered(output)
            }
            Ok(Err(why)) => TurnEnd::Broken(why),
            Err(_) => TurnEnd::TimedOut,
        }
    }

    /// Send one user message; read until its turn's result.
    async fn send_and_read(&mut self, text: &str, row: &OneShotRow) -> Result<AgentOutput, String> {
        let message = serde_json::json!({
            "type": "user",
            "message": {"role": "user", "content": text}
        });
        let mut line = message.to_string();
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|error| format!("writing the question: {error}"))?;
        self.stdin
            .flush()
            .await
            .map_err(|error| format!("writing the question: {error}"))?;
        loop {
            let Some(line) = self
                .lines
                .next_line()
                .await
                .map_err(|error| format!("reading the answer: {error}"))?
            else {
                let status = self.child.try_wait().ok().flatten();
                let tail = self.stderr_tail.lock().expect("stderr tail").clone();
                return Err(format!(
                    "the session ended ({}): {}",
                    status.map(|s| s.to_string()).unwrap_or_else(|| "still running".into()),
                    tail.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or_default()
                ));
            };
            if let Some(output) = read_output(row.output, &line) {
                return Ok(output);
            }
        }
    }

    /// End the session: close its input, then stop its process group in the
    /// background and remove its directory.
    pub fn retire(mut self) {
        let call_dir = self.call_dir.take();
        if let (Some(group), Some(call_dir)) = (self.group, call_dir) {
            drop(self.stdin);
            tokio::spawn(stop_group(group, call_dir));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::table::OneShotTable;

    /// A warm session launches through `ah --no-record` with the row's
    /// multi-turn mode in place of its one-shot JSON mode, and no prompt.
    #[test]
    #[serial_test::parallel(env)]
    fn claude_warm_session_is_planned_without_a_prompt() {
        let table = OneShotTable::load(&ah_lib_loader::AhLib::embedded()).expect("table");
        let row = table.row("claude", "2.1.322").expect("claude");
        let (args, files) = plan_warm(
            row,
            &Launcher::default(),
            "claude",
            "haiku",
            None,
            Path::new("/tmp/w"),
        );
        let args: Vec<String> = args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(
            args,
            [
                "claude",
                "--no-record",
                "--cwd",
                "/tmp/w/work",
                "--model",
                "haiku",
                "--",
                "-p",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
                "--tools",
                "",
                "--no-session-persistence",
                "--safe-mode",
            ]
        );
        assert!(files.is_empty());
        assert!(!args.iter().any(|a| a == "--non-interactive" || a == "--prompt-file"));
    }

    /// A session is spent after its turns or its idle time.
    #[test]
    #[serial_test::parallel(env)]
    fn the_defaults_are_the_specs() {
        let settings = WarmSettings::default();
        assert_eq!(settings.idle, Duration::from_secs(300));
        assert_eq!(settings.max_turns, 20);
    }
}
