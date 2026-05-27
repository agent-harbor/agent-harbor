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

/// Tests direct agent launchers can read large prompts from files.
#[test]
fn test_cli_parsing_direct_launcher_prompt_file() {
    let args = vec![
        "ah",
        "codex",
        "--prompt-file",
        "/tmp/review.prompt.md",
        "--non-interactive",
    ];

    let cli = Cli::try_parse_from(args).unwrap();
    assert!(matches!(
        cli.command,
        Commands::Codex(ref args)
            if args.prompt_file.as_deref() == Some(std::path::Path::new("/tmp/review.prompt.md"))
    ));
}

/// Tests the split review interface accepts codebase security reviews.
#[test]
fn test_cli_parsing_review_codebase_security_focus() {
    let args = vec![
        "ah",
        "review",
        "codebase",
        "--security",
        "--focus",
        "multi-tenant isolation",
        "--path",
        "crates/ah-rest-server",
    ];

    let cli = Cli::try_parse_from(args).unwrap();
    let Commands::Review(review_args) = cli.command else {
        panic!("expected review command");
    };
    let ah_cli::review::ReviewCommand::Codebase(args) = review_args.command else {
        panic!("expected codebase review command");
    };
    assert!(args.common.security);
    assert_eq!(args.common.focus, vec!["multi-tenant isolation"]);
    assert_eq!(
        args.paths,
        vec![std::path::PathBuf::from("crates/ah-rest-server")]
    );
}

/// Tests the split review interface accepts changed-code review targets.
#[test]
fn test_cli_parsing_review_changes_range() {
    let args = vec![
        "ah",
        "review",
        "changes",
        "HEAD~3..HEAD",
        "--reviewers",
        "security,test-integrity",
    ];

    let cli = Cli::try_parse_from(args).unwrap();
    let Commands::Review(review_args) = cli.command else {
        panic!("expected review command");
    };
    let ah_cli::review::ReviewCommand::Changes(args) = review_args.command else {
        panic!("expected changes review command");
    };
    assert_eq!(args.target.as_deref(), Some("HEAD~3..HEAD"));
    assert_eq!(
        args.common.reviewers,
        Some(vec!["security".to_string(), "test-integrity".to_string()])
    );
}
