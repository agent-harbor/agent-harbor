// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The launch of one cold one-shot call: `ah <agent> --non-interactive`, with
//! the table row's arguments, in a fresh scratch directory, under the
//! deadline (specs/One-Shot-LLM-Calls.md § The launch).

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use tokio::io::AsyncReadExt;

use crate::schema::AnswerSchema;
use crate::table::{OneShotRow, SchemaForm};

/// How `ah` is run. A caller normally takes [`Launcher::default`]; a test, or
/// an agent pinned to an endpoint it supports itself, adds arguments.
#[derive(Debug, Clone)]
pub struct Launcher {
    /// The `ah` executable.
    pub ah_program: PathBuf,
    /// Arguments after `--non-interactive` and before the prompt, such as
    /// `--llm-api <url>`.
    pub launch_args: Vec<OsString>,
    /// Environment changes on top of the launch's: a value sets the
    /// variable, `None` removes it.
    pub env: Vec<(OsString, Option<OsString>)>,
}

impl Default for Launcher {
    fn default() -> Self {
        Self {
            ah_program: PathBuf::from("ah"),
            launch_args: Vec::new(),
            env: Vec::new(),
        }
    }
}

/// The files a launch is given, in its call directory: the prompt and the
/// `ah --config` layer beside the agent's working directory, and a schema
/// file inside it (a sandboxed agent sees only its working directory).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchPlan {
    pub args: Vec<OsString>,
    pub env: Vec<(OsString, Option<OsString>)>,
    /// `(path, contents)` to write before the launch.
    pub files: Vec<(PathBuf, String)>,
}

/// What a call asks one launch for.
#[derive(Debug, Clone, Copy)]
pub struct LaunchInput<'a> {
    /// The agent's `ah` launcher name.
    pub agent: &'a str,
    pub model: &'a str,
    pub prompt: &'a str,
    pub schema: Option<&'a AnswerSchema>,
}

/// The call directory's layout.
pub fn work_dir(call_dir: &Path) -> PathBuf {
    call_dir.join("work")
}

/// The arguments, environment and files of one launch.
pub fn plan(
    row: &OneShotRow,
    launcher: &Launcher,
    input: LaunchInput<'_>,
    call_dir: &Path,
) -> LaunchPlan {
    let work = work_dir(call_dir);
    let prompt_file = call_dir.join("prompt.txt");
    let mut files = vec![(prompt_file.clone(), input.prompt.to_string())];
    let mut args: Vec<OsString> = Vec::new();
    if let Some(mode) = &row.approval_mode {
        let layer = call_dir.join("ah-config.toml");
        files.push((
            layer.clone(),
            format!(
                "# The one-shot call's own layer (ah-llm-oneshot): the agent's read-only mode.\n[agent-config.permissions]\napproval-mode = {}\n",
                toml_string(mode)
            ),
        ));
        args.push("--config".into());
        args.push(layer.into_os_string());
    }
    args.push(input.agent.into());
    args.push("--non-interactive".into());
    args.push("--cwd".into());
    args.push(work.clone().into_os_string());
    args.push("--model".into());
    args.push(input.model.into());
    args.extend(launcher.launch_args.iter().cloned());
    args.push("--prompt-file".into());
    args.push(prompt_file.into_os_string());
    args.push("--".into());
    args.extend(row.answer_args.iter().map(OsString::from));
    if let (Some(schema), Some(option), Some(form)) =
        (input.schema, &row.schema_option, row.schema_form)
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
    let mut env: Vec<(OsString, Option<OsString>)> =
        row.env.iter().map(|(key, value)| (key.into(), Some(value.into()))).collect();
    env.extend(launcher.env.iter().cloned());
    LaunchPlan { args, env, files }
}

/// A TOML basic string.
fn toml_string(value: &str) -> String {
    toml::Value::String(value.to_string()).to_string()
}

/// How one launch ended.
#[derive(Debug)]
pub enum LaunchEnd {
    /// The process exited before the deadline.
    Exited {
        success: bool,
        code: Option<i32>,
        stdout: String,
        stderr: String,
    },
    /// The deadline passed; the process group is being killed.
    TimedOut,
}

/// Run a planned launch in `call_dir` until it exits or `deadline` (an
/// instant) passes.
///
/// The launch gets its own process group and a closed standard input. At the
/// deadline the group is sent SIGTERM, so that `ah` can stop the agent it
/// started in its own session, and SIGKILL after a grace period. That happens
/// in a background task that owns the call directory and removes it once the
/// group is gone, so the call itself returns at the deadline.
pub async fn run(
    launcher: &Launcher,
    plan: &LaunchPlan,
    call_dir: tempfile::TempDir,
    deadline: Instant,
) -> std::io::Result<LaunchEnd> {
    let work = work_dir(call_dir.path());
    std::fs::create_dir_all(&work)?;
    for (path, contents) in &plan.files {
        std::fs::write(path, contents)?;
    }
    let mut command = tokio::process::Command::new(&launcher.ah_program);
    command.args(&plan.args);
    for (key, value) in &plan.env {
        match value {
            Some(value) => command.env(key, value),
            None => command.env_remove(key),
        };
    }
    command
        .current_dir(&work)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    let mut child = command.spawn()?;
    let group = child.id();
    let mut stdout = child.stdout.take().expect("stdout is piped");
    let mut stderr = child.stderr.take().expect("stderr is piped");
    let finished = async {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let (read_out, read_err, status) = tokio::join!(
            stdout.read_to_end(&mut out),
            stderr.read_to_end(&mut err),
            child.wait()
        );
        read_out?;
        read_err?;
        Ok::<_, std::io::Error>((status?, out, err))
    };
    let remaining = deadline.saturating_duration_since(Instant::now());
    match tokio::time::timeout(remaining, finished).await {
        Ok(result) => {
            let (status, out, err) = result?;
            drop(call_dir);
            Ok(LaunchEnd::Exited {
                success: status.success(),
                code: status.code(),
                stdout: String::from_utf8_lossy(&out).into_owned(),
                stderr: String::from_utf8_lossy(&err).into_owned(),
            })
        }
        Err(_) => {
            if let Some(group) = group {
                tokio::spawn(stop_group(group, call_dir));
            }
            Ok(LaunchEnd::TimedOut)
        }
    }
}

/// How long `ah` has to stop its agent after SIGTERM before the group is
/// killed.
pub const STOP_GRACE: Duration = Duration::from_secs(2);

/// Stop a timed-out launch's process group, then remove its call directory.
pub(crate) async fn stop_group(group: u32, call_dir: tempfile::TempDir) {
    use nix::sys::signal::{Signal, killpg};
    use nix::unistd::Pid;

    let pgid = Pid::from_raw(group as i32);
    if killpg(pgid, Signal::SIGTERM).is_ok() {
        let start = Instant::now();
        while start.elapsed() < STOP_GRACE {
            // Signal 0 checks that some member of the group is still alive.
            if killpg(pgid, None).is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        if killpg(pgid, None).is_ok() {
            if let Err(error) = killpg(pgid, Signal::SIGKILL) {
                tracing::warn!(%error, group, "one-shot call: killing the launch's process group failed");
            }
        }
    }
    drop(call_dir);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::table::OneShotTable;

    fn table() -> OneShotTable {
        OneShotTable::load(&ah_lib_loader::AhLib::embedded()).expect("the shipped table")
    }

    /// The Codex and Gemini CLI rows as measured through `ah`, kept out of the
    /// shipped table until the launcher can leave out the user's instruction
    /// files (`ah-lib/agent-config/one-shot.toml`).
    const MEASURED_ROWS: &str = r#"
[[agent]]
agent = "codex"
min-version = "0.167.1"
answer-args = ["--json"]
schema-option = "--output-schema"
schema-form = "file"
tools-off-args = ["--sandbox", "read-only"]
extra-args = ["--ephemeral", "--skip-git-repo-check"]
output = "codex-jsonl"

[[agent]]
agent = "gemini"
min-version = "0.68.0"
answer-args = ["--output-format", "json"]
approval-mode = "plan"
env = { GEMINI_CLI_TRUST_WORKSPACE = "true" }
output = "gemini-json"
"#;

    fn measured() -> OneShotTable {
        OneShotTable::parse(MEASURED_ROWS).expect("the measured rows")
    }

    fn strings(args: &[OsString]) -> Vec<String> {
        args.iter().map(|arg| arg.to_string_lossy().into_owned()).collect()
    }

    /// Claude Code: the prompt from a file, the working directory and the
    /// model through `ah`, its JSON mode, inline schema and no tools after
    /// `--`; no config layer.
    #[test]
    #[serial_test::parallel(env)]
    fn claude_is_planned_with_an_inline_schema() {
        let table = table();
        let row = table.row("claude", "2.1.322").expect("claude");
        let schema = AnswerSchema::new(serde_json::json!({"type": "string"})).expect("schema");
        let call = Path::new("/tmp/call");
        let plan = plan(
            row,
            &Launcher::default(),
            LaunchInput {
                agent: "claude",
                model: "haiku",
                prompt: "Q",
                schema: Some(&schema),
            },
            call,
        );
        assert_eq!(
            strings(&plan.args),
            [
                "claude",
                "--non-interactive",
                "--cwd",
                "/tmp/call/work",
                "--model",
                "haiku",
                "--prompt-file",
                "/tmp/call/prompt.txt",
                "--",
                "--output-format",
                "json",
                "--json-schema",
                "{\"type\":\"string\"}",
                "--tools",
                "",
                "--no-session-persistence",
                "--safe-mode",
            ]
        );
        assert_eq!(
            plan.files,
            vec![(PathBuf::from("/tmp/call/prompt.txt"), "Q".to_string())]
        );
    }

    /// Codex: the schema is a file inside the working directory, which a
    /// sandboxed launch can read.
    #[test]
    #[serial_test::parallel(env)]
    fn codex_gets_its_schema_as_a_file_in_the_working_directory() {
        let table = measured();
        let row = table.row("codex", "0.167.1").expect("codex");
        let schema = AnswerSchema::new(serde_json::json!({"type": "string"})).expect("schema");
        let plan = plan(
            row,
            &Launcher::default(),
            LaunchInput {
                agent: "codex",
                model: "gpt-6-luna",
                prompt: "Q",
                schema: Some(&schema),
            },
            Path::new("/tmp/call"),
        );
        let args = strings(&plan.args);
        let at = args.iter().position(|a| a == "--output-schema").expect("the schema option");
        assert_eq!(args[at + 1], "/tmp/call/work/.answer-schema.json");
        assert!(plan.files.contains(&(
            PathBuf::from("/tmp/call/work/.answer-schema.json"),
            "{\"type\":\"string\"}".to_string()
        )));
        // No schema asked for: no schema option, no file.
        let plain = super::plan(
            row,
            &Launcher::default(),
            LaunchInput {
                agent: "codex",
                model: "m",
                prompt: "Q",
                schema: None,
            },
            Path::new("/tmp/call"),
        );
        assert!(!strings(&plain.args).contains(&"--output-schema".to_string()));
        assert_eq!(plain.files.len(), 1);
    }

    /// Gemini CLI: the plan mode comes in the call's own `ah --config` layer,
    /// before the agent's name, and the headless trust variable is set; the
    /// launcher's own arguments and environment follow the row's.
    #[test]
    #[serial_test::parallel(env)]
    fn gemini_gets_its_approval_mode_from_a_config_layer() {
        let table = measured();
        let row = table.row("gemini", "0.68.0").expect("gemini");
        let launcher = Launcher {
            ah_program: PathBuf::from("ah"),
            launch_args: vec!["--llm-api".into(), "http://127.0.0.1:1/v1".into()],
            env: vec![("NO_COLOR".into(), Some("1".into()))],
        };
        let plan = plan(
            row,
            &launcher,
            LaunchInput {
                agent: "gemini",
                model: "gemini-3.1-flash-lite",
                prompt: "Q",
                schema: None,
            },
            Path::new("/tmp/call"),
        );
        let args = strings(&plan.args);
        assert_eq!(
            &args[..3],
            ["--config", "/tmp/call/ah-config.toml", "gemini"]
        );
        let llm_api = args.iter().position(|a| a == "--llm-api").expect("launch args");
        let prompt = args.iter().position(|a| a == "--prompt-file").expect("prompt");
        assert!(
            llm_api < prompt,
            "launch arguments come before the prompt: {args:?}"
        );
        let layer = plan
            .files
            .iter()
            .find(|(path, _)| path.ends_with("ah-config.toml"))
            .map(|(_, text)| text.clone())
            .expect("the layer");
        let parsed: toml::Value = toml::from_str(&layer).expect("the layer is TOML");
        assert_eq!(
            parsed
                .get("agent-config")
                .and_then(|c| c.get("permissions"))
                .and_then(|p| p.get("approval-mode")),
            Some(&toml::Value::String("plan".into()))
        );
        assert_eq!(
            plan.env,
            vec![
                ("GEMINI_CLI_TRUST_WORKSPACE".into(), Some("true".into())),
                ("NO_COLOR".into(), Some("1".into()))
            ]
        );
    }
}
