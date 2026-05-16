// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Editor launch helpers for Agent Harbor editor integrations.
//!
//! `ah editor launch` intentionally proves only command construction and
//! process environment setup.  Model-B OS retarget proof remains exclusively
//! tied to the daemon `sandbox-retarget` response returning `retargeted=true`.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::process::Command;

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use serde::Serialize;

#[derive(Debug, Clone, Args)]
pub struct EditorArgs {
    #[command(subcommand)]
    pub command: EditorCommand,
}

#[derive(Debug, Clone, Subcommand)]
pub enum EditorCommand {
    /// Launch an editor with Agent Harbor integration environment variables.
    Launch(EditorLaunchArgs),
}

#[derive(Debug, Clone, Args)]
pub struct EditorLaunchArgs {
    /// Editor to launch: emacs, neovim, nvim, or vim.
    pub editor: String,
    /// Mark the editor process as Agent Harbor sandboxed mode.
    #[arg(long)]
    pub sandboxed: bool,
    /// Working directory for the editor process.
    #[arg(long)]
    pub cwd: Option<PathBuf>,
    /// Daemon REST endpoint to pass as AH_DAEMON_URL.
    #[arg(long)]
    pub daemon_url: Option<String>,
    /// Daemon PID file to pass as AH_DAEMON_PID_FILE.
    #[arg(long)]
    pub daemon_pid_file: Option<PathBuf>,
    /// WebUI PID file to pass as AH_WEBUI_PID_FILE.
    #[arg(long)]
    pub webui_pid_file: Option<PathBuf>,
    /// Print structured command/preflight evidence instead of spawning.
    #[arg(long)]
    pub dry_run: bool,
    /// Arguments passed through to the editor.
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    pub args: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorLaunchPlan {
    pub requested_editor: String,
    pub editor: SupportedEditor,
    pub binary: String,
    pub cwd: PathBuf,
    pub args: Vec<String>,
    pub sandboxed: bool,
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SupportedEditor {
    Emacs,
    Neovim,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct EditorLaunchDryRun<'a> {
    requested_editor: &'a str,
    editor: SupportedEditor,
    binary: &'a str,
    cwd: String,
    args: &'a [String],
    sandboxed: bool,
    env: &'a BTreeMap<String, String>,
    preflight: EditorLaunchPreflight,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct EditorLaunchPreflight {
    platform: &'static str,
    os_sandbox_requested: bool,
    os_sandbox_established: bool,
    status: &'static str,
    message: &'static str,
}

impl EditorArgs {
    pub async fn run(self) -> Result<()> {
        match self.command {
            EditorCommand::Launch(args) => args.run(),
        }
    }
}

impl EditorLaunchArgs {
    fn run(self) -> Result<()> {
        let plan = build_launch_plan(&self)?;
        if self.dry_run {
            let evidence = dry_run_evidence(&plan);
            write_stdout_line(&serde_json::to_string_pretty(&evidence)?)?;
            return Ok(());
        }

        let mut command = Command::new(&plan.binary);
        command.current_dir(&plan.cwd).args(&plan.args).envs(&plan.env);
        let status = command.status().with_context(|| format!("launching {}", plan.binary))?;
        if status.success() {
            Ok(())
        } else {
            bail!("editor process exited with {status}");
        }
    }
}

fn write_stdout_line(text: &str) -> Result<()> {
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(text.as_bytes()).context("failed to write stdout")?;
    stdout.write_all(b"\n").context("failed to write stdout")
}

pub fn build_launch_plan(args: &EditorLaunchArgs) -> Result<EditorLaunchPlan> {
    let (editor, binary) = resolve_editor(&args.editor)?;
    let cwd = args
        .cwd
        .clone()
        .unwrap_or(std::env::current_dir().context("resolving current working directory")?);
    if !cwd.is_dir() {
        bail!("editor launch cwd is not a directory: {}", cwd.display());
    }

    let mut env = BTreeMap::new();
    if args.sandboxed {
        env.insert("AH_SANDBOXED".to_string(), "1".to_string());
    }
    if let Some(url) = &args.daemon_url {
        env.insert("AH_DAEMON_URL".to_string(), url.clone());
    }
    if let Some(pid_file) = &args.daemon_pid_file {
        env.insert(
            "AH_DAEMON_PID_FILE".to_string(),
            pid_file.to_string_lossy().into_owned(),
        );
    }
    if let Some(pid_file) = &args.webui_pid_file {
        env.insert(
            "AH_WEBUI_PID_FILE".to_string(),
            pid_file.to_string_lossy().into_owned(),
        );
    }

    Ok(EditorLaunchPlan {
        requested_editor: args.editor.clone(),
        editor,
        binary,
        cwd,
        args: args.args.clone(),
        sandboxed: args.sandboxed,
        env,
    })
}

fn resolve_editor(editor: &str) -> Result<(SupportedEditor, String)> {
    match editor {
        "emacs" => Ok((SupportedEditor::Emacs, "emacs".to_string())),
        "neovim" | "nvim" | "vim" => Ok((SupportedEditor::Neovim, "nvim".to_string())),
        other => bail!(
            "unsupported editor `{other}`; supported editors are emacs, neovim, nvim, and vim"
        ),
    }
}

fn dry_run_evidence(plan: &EditorLaunchPlan) -> EditorLaunchDryRun<'_> {
    EditorLaunchDryRun {
        requested_editor: &plan.requested_editor,
        editor: plan.editor,
        binary: &plan.binary,
        cwd: plan.cwd.to_string_lossy().into_owned(),
        args: &plan.args,
        sandboxed: plan.sandboxed,
        env: &plan.env,
        preflight: EditorLaunchPreflight {
            platform: std::env::consts::OS,
            os_sandbox_requested: plan.sandboxed,
            os_sandbox_established: false,
            status: if plan.sandboxed {
                "env-only"
            } else {
                "not-requested"
            },
            message: if plan.sandboxed {
                "AH_SANDBOXED=1 will make editor integrations call daemon sandbox-retarget; this launcher does not claim OS isolation without a daemon retargeted=true response"
            } else {
                "sandboxed mode was not requested"
            },
        },
    }
}
