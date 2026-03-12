// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_cli::{AgentCommands, Cli, Commands, Parser, agent::fs::AgentFsCommands};

/// Tests CLI parses `agent fs init-session` with all options.
#[test]
fn test_cli_parsing_init_session() {
    let args = vec![
        "ah",
        "agent",
        "fs",
        "init-session",
        "--name",
        "initial-snapshot",
        "--repo",
        "/path/to/repo",
        "--workspace",
        "my-workspace",
    ];

    let cli = Cli::try_parse_from(args).unwrap();
    assert!(matches!(
        cli.command,
        Commands::Agent { subcommand }
            if matches!(
                subcommand.as_ref(),
                AgentCommands::Fs {
                    subcommand: AgentFsCommands::InitSession(_)
                }
            )
    ));
}

/// Tests CLI parses `agent fs snapshots` with session ID.
#[test]
fn test_cli_parsing_snapshots() {
    let args = vec!["ah", "agent", "fs", "snapshots", "my-session-id"];

    let cli = Cli::try_parse_from(args).unwrap();
    assert!(matches!(
        cli.command,
        Commands::Agent { subcommand }
            if matches!(
                subcommand.as_ref(),
                AgentCommands::Fs {
                    subcommand: AgentFsCommands::Snapshots(_)
                }
            )
    ));
}

/// Tests CLI parses `agent fs branch create` with snapshot and name.
#[test]
fn test_cli_parsing_branch_create() {
    let args = vec![
        "ah",
        "agent",
        "fs",
        "branch",
        "create",
        "01HXXXXXXXXXXXXXXXXXXXXX",
        "--name",
        "test-branch",
    ];

    let cli = Cli::try_parse_from(args).unwrap();
    assert!(matches!(
        cli.command,
        Commands::Agent { subcommand }
            if matches!(
                subcommand.as_ref(),
                AgentCommands::Fs {
                    subcommand: AgentFsCommands::Branch { .. }
                }
            )
    ));
}

/// Tests CLI parses `agent fs branch list` subcommand.
#[test]
fn test_cli_parsing_branch_list() {
    let args = vec!["ah", "agent", "fs", "branch", "list"];

    let cli = Cli::try_parse_from(args).unwrap();
    assert!(matches!(
        cli.command,
        Commands::Agent { subcommand }
            if matches!(
                subcommand.as_ref(),
                AgentCommands::Fs {
                    subcommand: AgentFsCommands::Branch { .. }
                }
            )
    ));
}

/// Tests CLI parses `agent fs branch enter` with trailing command.
#[test]
fn test_cli_parsing_branch_enter() {
    let args = vec![
        "ah",
        "agent",
        "fs",
        "branch",
        "enter",
        "01HXXXXXXXXXXXXXXXXXXXXX",
        "--",
        "echo",
        "hello",
    ];

    let cli = Cli::try_parse_from(args).unwrap();
    assert!(matches!(
        cli.command,
        Commands::Agent { subcommand }
            if matches!(
                subcommand.as_ref(),
                AgentCommands::Fs {
                    subcommand: AgentFsCommands::Branch { .. }
                }
            )
    ));
}

/// Tests CLI rejects invalid subcommand with error.
#[test]
fn test_cli_invalid_command() {
    let args = vec!["ah", "agent", "fs", "invalid", "command"];

    assert!(Cli::try_parse_from(args).is_err());
}

/// Tests CLI parses global `--instance-name` for non-TUI commands.
#[test]
fn test_cli_parsing_global_instance_name() {
    let args = vec![
        "ah",
        "--instance-name",
        "agents-first-codex5",
        "task",
        "create",
        "branch-name",
        "--prompt",
        "hello",
        "--yes",
    ];

    let cli = Cli::try_parse_from(args).unwrap();
    assert_eq!(cli.instance_name.as_deref(), Some("agents-first-codex5"));
    assert!(matches!(cli.command, Commands::Task { .. }));
}
