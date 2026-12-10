// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! ZCode's launch mode follows the requested output format
//! (`specs/3rd-Party-Agents/Zai-ZCode.md`, § Agent Harbor Output Options
//! Mapping). Only `text` has an interactive form, the TUI. `json` and
//! `stream-json` are written only by a headless `--prompt` turn, and an
//! interactive `basic-text` launch is unsupported ("✗ — headless is
//! single-turn"), with `--non-interactive` as its documented fallback:
//! `--prompt … --output-format text --no-color`.
//!
//! Regression tests for
//! `issues/2026-12-10-ah-zcode-output-format-json-without-non-interactive-opens-the-tui.org`.
//! `ZcodeLaunchMode::for_config` used to look only at `interactive` and
//! `non_interactive`, so `ah zcode --output-format json` (an interactive
//! launch, the CLI's default) opened the TUI, and with a prompt was refused
//! with "ZCode's TUI takes no initial prompt".
//!
//! The launches are prepared, never spawned, each in a throwaway home. Each
//! test writes its full output to its own log file and names that file (with
//! its size) when it fails.

#![cfg(feature = "zcode")]

use std::io::Write as _;
use std::path::{Path, PathBuf};

use ah_agents::zcode::{ZcodeAgent, ZcodeLaunchMode};
use ah_agents::{AgentExecutor, AgentLaunchConfig};
use ah_domain_types::{AgentOutputConfig, AgentUiStyle, OutputFormat};
use tempfile::TempDir;

/// A per-test log holding the full output; a failure names it instead of
/// printing it.
struct TestLog {
    path: PathBuf,
}

impl TestLog {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-agents-zcode-test-logs");
        std::fs::create_dir_all(&dir).expect("create the test log directory");
        let path = dir.join(format!("{test}-{}.log", std::process::id()));
        std::fs::write(&path, "").expect("create the test log");
        Self { path }
    }

    fn record(&self, section: &str, text: &str) {
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&self.path)
            .expect("open the test log");
        let _ = writeln!(file, "── {section} ──\n{text}");
    }

    #[track_caller]
    fn check(&self, condition: bool, message: &str) {
        if !condition {
            self.fail(message);
        }
    }

    #[track_caller]
    fn fail(&self, message: &str) -> ! {
        self.record("FAILURE", message);
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        panic!(
            "{message} (full log: {}, {size} bytes)",
            self.path.display()
        );
    }
}

/// An interactive launch in `format`, as `ah zcode --output-format <format>`
/// without `--non-interactive` asks for it.
fn interactive_launch(home: &Path, work: &Path, format: OutputFormat) -> AgentLaunchConfig {
    AgentLaunchConfig::new(home)
        .working_dir(work)
        .copy_credentials(false)
        .unrestricted(true)
        .interactive(true)
        .output_config(AgentOutputConfig {
            output_format: format,
            agent_ui_style: AgentUiStyle::Native,
            non_interactive: false,
        })
}

fn args(cmd: &tokio::process::Command) -> Vec<String> {
    cmd.as_std().get_args().map(|a| a.to_string_lossy().into_owned()).collect()
}

/// The argument after the first `flag`, if any.
fn value_after<'a>(argv: &'a [String], flag: &str) -> Option<&'a str> {
    argv.iter()
        .position(|a| a == flag)
        .and_then(|i| argv.get(i + 1))
        .map(String::as_str)
}

/// An interactive `format` launch with a prompt is the headless turn the
/// spec maps `format` to, with `native` as ZCode's own `--output-format`;
/// without a prompt it is refused as a headless turn, not opened as the TUI.
async fn assert_runs_the_headless_turn(test: &str, format: OutputFormat, native: &str) {
    let log = TestLog::new(test);
    let home = TempDir::new().expect("a temporary home");
    let work = TempDir::new().expect("a temporary workspace");
    let agent = ZcodeAgent::with_binary("zcode");

    let config = interactive_launch(home.path(), work.path(), format).prompt("fix the test");
    let mode = ZcodeLaunchMode::for_config(&config);
    log.record("mode", &format!("{mode:?}"));
    log.check(
        mode == ZcodeLaunchMode::Prompt { resume: None },
        &format!("an interactive {format} launch must run headless, not as {mode:?}"),
    );

    let cmd = agent
        .prepare_launch(config)
        .await
        .unwrap_or_else(|e| log.fail(&format!("prepare an interactive {format} launch: {e}")));
    let argv = args(&cmd);
    log.record("argv", &format!("{argv:?}"));
    log.check(
        value_after(&argv, "--prompt") == Some("fix the test"),
        &format!("the prompt rides on --prompt: {argv:?}"),
    );
    log.check(
        value_after(&argv, "--output-format") == Some(native),
        &format!("--output-format {native}: {argv:?}"),
    );
    log.check(
        argv.iter().any(|a| a == "--no-color"),
        &format!("--no-color: {argv:?}"),
    );
    log.check(
        value_after(&argv, "--mode") == Some("yolo"),
        &format!("a headless turn runs in yolo mode: {argv:?}"),
    );
    log.check(
        value_after(&argv, "--cwd") == work.path().to_str(),
        &format!("--cwd is the working directory: {argv:?}"),
    );

    // Without a prompt there is no turn to run; the TUI is not a fallback,
    // because it never writes this format.
    match agent.prepare_launch(interactive_launch(home.path(), work.path(), format)).await {
        Ok(cmd) => log.fail(&format!(
            "an interactive {format} launch without a prompt must be refused, got {:?}",
            args(&cmd)
        )),
        Err(e) => {
            log.record("refusal without a prompt", &e.to_string());
            log.check(
                e.to_string().contains("needs a prompt"),
                &format!("the refusal names the missing prompt: {e}"),
            );
        }
    }
}

/// `--output-format=json` maps to `--prompt … --output-format json`.
#[tokio::test]
async fn zcode_interactive_json_runs_the_headless_turn() {
    assert_runs_the_headless_turn(
        "zcode_interactive_json_runs_the_headless_turn",
        OutputFormat::Json,
        "json",
    )
    .await;
}

/// `--output-format=stream-json` maps to `--prompt … --output-format
/// stream-json`.
#[tokio::test]
async fn zcode_interactive_stream_json_runs_the_headless_turn() {
    assert_runs_the_headless_turn(
        "zcode_interactive_stream_json_runs_the_headless_turn",
        OutputFormat::StreamJson,
        "stream-json",
    )
    .await;
}

/// Interactive `basic-text` is unsupported; its documented fallback is
/// `--non-interactive`, the headless `--prompt … --output-format text
/// --no-color` turn.
#[tokio::test]
async fn zcode_interactive_basic_text_falls_back_to_the_headless_turn() {
    assert_runs_the_headless_turn(
        "zcode_interactive_basic_text_falls_back_to_the_headless_turn",
        OutputFormat::BasicText,
        "text",
    )
    .await;
}

/// The control: an interactive launch in the `text` format still opens the
/// TUI (no `--prompt`, no `--output-format`), which still refuses an initial
/// prompt.
#[tokio::test]
async fn zcode_interactive_text_still_opens_the_tui() {
    let log = TestLog::new("zcode_interactive_text_still_opens_the_tui");
    let home = TempDir::new().expect("a temporary home");
    let work = TempDir::new().expect("a temporary workspace");
    let agent = ZcodeAgent::with_binary("zcode");

    let config = interactive_launch(home.path(), work.path(), OutputFormat::Text);
    let mode = ZcodeLaunchMode::for_config(&config);
    log.record("mode", &format!("{mode:?}"));
    log.check(
        mode == ZcodeLaunchMode::Tui { resume: None },
        &format!("an interactive text launch opens the TUI, not {mode:?}"),
    );

    let cmd = agent
        .prepare_launch(config)
        .await
        .unwrap_or_else(|e| log.fail(&format!("prepare an interactive text launch: {e}")));
    let argv = args(&cmd);
    log.record("argv", &format!("{argv:?}"));
    log.check(
        !argv.iter().any(|a| a == "--prompt"),
        &format!("the TUI gets no --prompt: {argv:?}"),
    );
    log.check(
        !argv.iter().any(|a| a == "--output-format"),
        &format!("the TUI gets no --output-format: {argv:?}"),
    );
    log.check(
        value_after(&argv, "--cwd") == work.path().to_str(),
        &format!("--cwd is the working directory: {argv:?}"),
    );

    let with_prompt =
        interactive_launch(home.path(), work.path(), OutputFormat::Text).prompt("hello");
    match agent.prepare_launch(with_prompt).await {
        Ok(cmd) => log.fail(&format!(
            "the TUI takes no initial prompt, yet the launch was prepared: {:?}",
            args(&cmd)
        )),
        Err(e) => {
            log.record("refusal with a prompt", &e.to_string());
            log.check(
                e.to_string().contains("takes no initial prompt"),
                &format!("the refusal names the cause: {e}"),
            );
        }
    }
}
