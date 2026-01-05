// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use anyhow::{Context, Result, anyhow};
use clap::Parser;

#[derive(Debug, Parser)]
#[command(
    about = "Run a sequence of commands without a shell (WorkspaceBench helper).",
    long_about = "Run one or more commands sequentially, stopping at the first non-zero exit.\n\nEach --cmd value is parsed with shell-words and then executed directly (no pipes, redirects, or && parsing).\n\nThis exists so macOS runs can avoid SIP-protected /bin/bash, which prevents DYLD_INSERT_LIBRARIES from propagating in AgentFS interpose mode."
)]
struct Args {
    /// A command to run, parsed with shell-words. Repeat to run multiple commands sequentially.
    #[arg(long = "cmd")]
    commands: Vec<String>,
}

fn main() -> Result<()> {
    let args = Args::parse();
    if args.commands.is_empty() {
        return Err(anyhow!("no commands provided (use --cmd \"...\")"));
    }

    for raw in args.commands {
        let raw = raw.trim();
        if raw.is_empty() {
            return Err(anyhow!("--cmd cannot be empty"));
        }

        let parsed = shell_words::split(raw)
            .with_context(|| format!("Failed to parse --cmd (shell-words): {:?}", raw))?;
        if parsed.is_empty() {
            return Err(anyhow!("--cmd parsed to an empty command: {:?}", raw));
        }

        let status = std::process::Command::new(&parsed[0])
            .args(&parsed[1..])
            .status()
            .with_context(|| format!("Failed to run command {:?}", parsed))?;
        if status.success() {
            continue;
        }

        if let Some(code) = status.code() {
            std::process::exit(code);
        }
        std::process::exit(1);
    }

    Ok(())
}
