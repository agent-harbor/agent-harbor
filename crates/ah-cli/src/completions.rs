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
//! # Generate and install bash completions
//! ah completions --shell bash > /usr/local/etc/bash_completion.d/ah
//!
//! # Generate and install zsh completions
//! ah completions --shell zsh > "${fpath[1]}/_ah"
//!
//! # Generate and install fish completions
//! ah completions --shell fish > ~/.config/fish/completions/ah.fish
//! ```

use clap::CommandFactory;
use clap_complete::Shell;

/// Arguments for the `completions` subcommand.
#[derive(clap::Args, Debug, Clone)]
#[command(about = "Generate shell completions for the ah CLI")]
pub struct CompletionsArgs {
    /// The shell to generate completions for.
    #[arg(long, value_enum)]
    pub shell: Shell,
}

/// Generates shell completions and writes them to stdout.
///
/// This function builds the full clap `Command` tree from the `Cli` struct and
/// delegates to `clap_complete::generate` for the requested shell dialect.
pub fn run(args: &CompletionsArgs) {
    let mut cmd = crate::Cli::command();
    clap_complete::generate(args.shell, &mut cmd, "ah", &mut std::io::stdout());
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
