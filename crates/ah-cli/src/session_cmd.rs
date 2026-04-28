// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::path::PathBuf;

use clap::{Args, Subcommand};

#[derive(Subcommand)]
pub enum SessionCommands {
    /// Export an AHR recording to a native agent session file
    Export(ExportArgs),
    /// Import a native agent session file into AHR format
    Import(ImportArgs),
    /// Resume a session in a (possibly different) agent
    Resume(ResumeArgs),
}

#[derive(Args)]
pub struct ExportArgs {
    /// Path to the AHR file to export from
    pub ahr_file: PathBuf,
    /// Target agent format
    #[arg(long, value_parser = ["claude-code", "codex", "opencode", "goose"])]
    pub format: String,
    /// Output file path (default: stdout or auto-generated)
    #[arg(long)]
    pub output: Option<PathBuf>,
}

#[derive(Args)]
pub struct ImportArgs {
    /// Path to the native session file to import
    pub session_file: PathBuf,
    /// Agent type (auto-detected if omitted)
    #[arg(long)]
    pub agent: Option<String>,
    /// Output AHR file path
    #[arg(long)]
    pub output: Option<PathBuf>,
}

#[derive(Args)]
pub struct ResumeArgs {
    /// Path to the AHR file containing the session to resume
    pub ahr_file: PathBuf,
    /// Agent to resume in (may differ from original)
    #[arg(long, value_parser = ["claude-code", "codex", "opencode", "goose"])]
    pub agent: String,
    /// Prompt to send after resuming
    #[arg(long)]
    pub prompt: Option<String>,
}

pub async fn handle_session_command(cmd: SessionCommands) -> anyhow::Result<()> {
    match cmd {
        SessionCommands::Export(args) => {
            tracing::info!(
                "Exporting {} to {} format",
                args.ahr_file.display(),
                args.format
            );
            if let Some(output) = &args.output {
                tracing::info!("Output: {}", output.display());
            }
            // TODO: Read AHR file, extract timeline, generate session file
            tracing::info!("Not yet fully implemented — session writer infrastructure is in place");
            Ok(())
        }
        SessionCommands::Import(args) => {
            tracing::info!("Importing {}", args.session_file.display());
            if let Some(agent) = &args.agent {
                tracing::info!("Agent type: {}", agent);
            } else {
                tracing::info!("Agent type: auto-detect");
            }
            // TODO: Parse session file, convert to ObservedEvents, write AHR
            tracing::info!(
                "Not yet fully implemented — session watcher infrastructure is in place"
            );
            Ok(())
        }
        SessionCommands::Resume(args) => {
            tracing::info!(
                "Resuming {} in {} agent",
                args.ahr_file.display(),
                args.agent
            );
            if let Some(prompt) = &args.prompt {
                tracing::info!("Continuation prompt: {}", prompt);
            }
            // TODO: Read AHR, generate session file, launch agent
            tracing::info!(
                "Not yet fully implemented — session writer + agent launcher infrastructure is in place"
            );
            Ok(())
        }
    }
}
