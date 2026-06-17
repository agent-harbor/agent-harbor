// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shell completion generation for the `ah` CLI.
//!
//! Generates shell-specific completion scripts via `clap_complete`. The output
//! is written to stdout so that it can be piped into a file or evaluated
//! directly by the shell.
//!
//! # Examples
//!
//! ```bash
//! ah shell-completion script bash > /usr/local/etc/bash_completion.d/ah
//! ah shell-completion script zsh > "${fpath[1]}/_ah"
//! ah shell-completion script fish > ~/.config/fish/completions/ah.fish
//! ```

use anyhow::{Context, Result};
use clap::{CommandFactory, Subcommand};
use clap_complete::Shell;
use std::io::Write;
use std::path::PathBuf;

/// Arguments for the canonical `shell-completion` command group.
#[derive(clap::Args, Debug, Clone)]
#[command(about = "Install or print shell completions for the ah CLI")]
pub struct ShellCompletionArgs {
    #[command(subcommand)]
    pub command: ShellCompletionCommands,
}

#[derive(Subcommand, Debug, Clone)]
pub enum ShellCompletionCommands {
    /// Install completions into a shell-specific completion directory.
    Install {
        /// Shell to install completions for. Defaults to shell detection.
        #[arg(long, value_enum)]
        shell: Option<Shell>,
        /// Destination directory. Defaults to the shell's user completion directory.
        #[arg(long)]
        dest: Option<PathBuf>,
        /// Overwrite an existing completion file.
        #[arg(long)]
        force: bool,
    },
    /// Print a completion script to stdout.
    Script {
        /// Shell to generate completions for. Defaults to shell detection.
        #[arg(value_enum)]
        shell: Option<Shell>,
    },
    /// Complete one command line.
    ///
    /// This currently validates the request shape and exits successfully. Runtime
    /// completion integration is handled by the generated shell scripts.
    Complete {
        /// Shell requesting completion.
        #[arg(long, value_enum)]
        shell: Option<Shell>,
        /// Full command line to complete.
        #[arg(long)]
        line: String,
        /// Cursor byte offset in `--line`.
        #[arg(long)]
        cursor: Option<usize>,
    },
}

pub fn run_shell_completion(args: &ShellCompletionArgs) -> Result<()> {
    match &args.command {
        ShellCompletionCommands::Script { shell } => {
            let shell = shell.unwrap_or_else(detect_shell);
            generate_to_writer(shell, &mut std::io::stdout());
            Ok(())
        }
        ShellCompletionCommands::Install { shell, dest, force } => {
            let shell = shell.unwrap_or_else(detect_shell);
            let dest = dest.clone().unwrap_or_else(|| default_completion_dir(shell));
            std::fs::create_dir_all(&dest)
                .with_context(|| format!("creating completion directory {}", dest.display()))?;
            let file = dest.join(completion_filename(shell));
            if file.exists() && !force {
                anyhow::bail!(
                    "{} already exists; pass --force to overwrite it",
                    file.display()
                );
            }
            let mut buf = Vec::new();
            generate_to_writer(shell, &mut buf);
            std::fs::write(&file, buf)
                .with_context(|| format!("writing completion file {}", file.display()))?;
            writeln!(std::io::stdout(), "{}", file.display())
                .context("writing completion install path")?;
            Ok(())
        }
        ShellCompletionCommands::Complete {
            shell: _,
            line,
            cursor,
        } => {
            let cursor = cursor.unwrap_or(line.len());
            if cursor > line.len() {
                anyhow::bail!("--cursor is beyond the end of --line");
            }
            Ok(())
        }
    }
}

fn generate_to_writer<W: Write>(shell: Shell, writer: &mut W) {
    let mut cmd = crate::Cli::command();
    clap_complete::generate(shell, &mut cmd, "ah", writer);
}

fn detect_shell() -> Shell {
    let shell = std::env::var("SHELL").unwrap_or_default();
    if shell.contains("zsh") {
        Shell::Zsh
    } else if shell.contains("fish") {
        Shell::Fish
    } else if shell.contains("pwsh") || shell.contains("powershell") {
        Shell::PowerShell
    } else {
        Shell::Bash
    }
}

fn default_completion_dir(shell: Shell) -> PathBuf {
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    match shell {
        Shell::Bash => home.join(".local/share/bash-completion/completions"),
        Shell::Zsh => home.join(".zsh/completions"),
        Shell::Fish => home.join(".config/fish/completions"),
        Shell::PowerShell => home.join("Documents/PowerShell/Completions"),
        Shell::Elvish => home.join(".config/elvish/lib"),
        _ => home.join(".local/share/agent-harbor/completions"),
    }
}

fn completion_filename(shell: Shell) -> &'static str {
    match shell {
        Shell::Zsh => "_ah",
        Shell::Fish => "ah.fish",
        Shell::PowerShell => "_ah.ps1",
        Shell::Elvish => "ah.elv",
        _ => "ah",
    }
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    #[test]
    fn test_completions_generates_bash() {
        // Verify bash completion generation does not panic and produces output.
        let mut buf = Vec::new();
        let mut cmd = crate::Cli::command();
        clap_complete::generate(clap_complete::Shell::Bash, &mut cmd, "ah", &mut buf);
        let output = String::from_utf8(buf).expect("completions should be valid UTF-8");
        assert!(
            output.contains("ah"),
            "bash completions should reference the binary name"
        );
        assert!(!output.is_empty(), "bash completions should not be empty");
    }

    #[test]
    fn test_completions_generates_zsh() {
        let mut buf = Vec::new();
        let mut cmd = crate::Cli::command();
        clap_complete::generate(clap_complete::Shell::Zsh, &mut cmd, "ah", &mut buf);
        let output = String::from_utf8(buf).expect("completions should be valid UTF-8");
        assert!(
            output.contains("ah"),
            "zsh completions should reference the binary name"
        );
    }

    #[test]
    fn test_completions_generates_fish() {
        let mut buf = Vec::new();
        let mut cmd = crate::Cli::command();
        clap_complete::generate(clap_complete::Shell::Fish, &mut cmd, "ah", &mut buf);
        let output = String::from_utf8(buf).expect("completions should be valid UTF-8");
        assert!(
            output.contains("ah"),
            "fish completions should reference the binary name"
        );
    }
}
