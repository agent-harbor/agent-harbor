// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah-agent-archive-recorder` — CLI wrapper around the
//! [`ah_agent_archive_recorder`] library.
//!
//! Invoked via `just record-agent-archive <tool> <version>` after M2/M3 has
//! installed a new claude-code / codex build. See
//! `docs/contributors/recording-agent-archives.md` for the human workflow
//! and `specs/Public/Multi-Version-Agent-Compatibility.milestones.org` (M5)
//! for the design.

use std::path::PathBuf;
use std::process::ExitCode;

use ah_agent_archive_recorder::{RecordOptions, locate_workspace_root, record_archive};
use anyhow::Result;
use clap::Parser;

/// Diff-friendly recorder for `agent-requests/<tool>/<version>/tools.json`.
///
/// The recorder does NOT spawn the live agent CLI itself — capturing a fresh
/// `request.json` from a newly-installed version stays a one-time manual
/// step (see docs/contributors/recording-agent-archives.md). Once the
/// request body is in the recorded corpus, this recorder canonicalises it
/// idempotently.
#[derive(Debug, Parser)]
#[command(
    name = "ah-agent-archive-recorder",
    version,
    about = "Canonicalise + atomically write agent-requests/<tool>/<version>/tools.json",
    long_about = None,
)]
struct Cli {
    /// Tool slug — one of `claude-code`, `codex`, `opencode`, `goose`, `gemini`,
    /// `qwen`, `copilot`, `amp`, `grok`.
    tool: String,

    /// Agent version (matches the `<InstallRoot>/<tool>/<version>/` directory
    /// name and the `agent-requests/<tool>/<version>/` archive dir name).
    version: String,

    /// Override the versioned install directory to check for existence.
    /// When omitted the recorder honours `AH_INSTALLED_CLAUDE_CODE_VERSIONS`
    /// / `AH_INSTALLED_CODEX_VERSIONS`, then falls back to
    /// `<WINDOWS_DIY_INSTALL_ROOT>/<tool>/<version>/`.
    #[arg(long)]
    install_dir: Option<PathBuf>,

    /// Override the recorded-corpus root. Defaults to
    /// `<workspace-root>/crates/llm-api-proxy/tests/fixtures/
    /// recorded-agent-requests`.
    #[arg(long)]
    corpus_dir: Option<PathBuf>,

    /// Override the input request body file (takes precedence over
    /// `--corpus-dir`).
    #[arg(long)]
    request_file: Option<PathBuf>,

    /// Override the archive output root. Defaults to
    /// `<workspace-root>/agent-requests`.
    #[arg(long)]
    output_dir: Option<PathBuf>,

    /// Skip the install-directory existence check. Intended for CI
    /// canonicalisation runs where the binary itself is not installed on
    /// the machine driving the canonicalisation.
    #[arg(long)]
    skip_install_check: bool,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    // Legitimate CLI status output, not application logging (see
    // specs/Public/Logging-Guidelines.md).
    #[allow(clippy::disallowed_methods)]
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("ah-agent-archive-recorder: error: {err:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<()> {
    let cwd = std::env::current_dir()?;
    let workspace_root = locate_workspace_root(&cwd);

    let opts = RecordOptions {
        install_dir: cli.install_dir,
        corpus_dir: cli.corpus_dir,
        request_file: cli.request_file,
        output_dir: cli.output_dir,
        skip_install_check: cli.skip_install_check,
    };

    let outcome = record_archive(&workspace_root, &cli.tool, &cli.version, &opts)?;

    #[allow(clippy::disallowed_methods)]
    if outcome.written {
        eprintln!(
            "ah-agent-archive-recorder: wrote {}",
            outcome.archive_path.display()
        );
    } else {
        eprintln!(
            "ah-agent-archive-recorder: unchanged (byte-identical) — {}",
            outcome.archive_path.display()
        );
    }

    Ok(())
}
