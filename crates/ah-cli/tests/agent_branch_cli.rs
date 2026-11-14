// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for `ah agent branch` command family.
//!
//! CLI parsing tests run without a daemon. AgentHarborFS integration tests
//! require a running daemon and are gated on the `agentharborfs` feature.

use ah_cli::{AgentCommands, Commands};

// ---------------------------------------------------------------------------
// CLI parsing tests (no daemon required)
// ---------------------------------------------------------------------------

#[test]
fn test_cli_parsing_branch_list() {
    let args = vec!["ah", "agent", "branch", "list"];
    let cli = ah_cli::try_parse_on_ah_main_stack(args).unwrap();
    assert!(matches!(
        cli.command,
        Some(Commands::Agent { subcommand })
            if matches!(
                subcommand.as_ref(),
                AgentCommands::Branch(ref b)
                    if matches!(
                        b.command,
                        Some(ah_cli::agent::branch::BranchSubcommands::List(_))
                    )
            )
    ));
}

#[test]
fn test_cli_parsing_branch_list_json() {
    let args = vec!["ah", "agent", "branch", "list", "--json"];
    let cli = ah_cli::try_parse_on_ah_main_stack(args).unwrap();
    assert!(matches!(
        cli.command,
        Some(Commands::Agent { subcommand })
            if matches!(
                subcommand.as_ref(),
                AgentCommands::Branch(ref b)
                    if matches!(
                        b.command,
                        Some(ah_cli::agent::branch::BranchSubcommands::List(ref list_args))
                            if list_args.json
                    )
            )
    ));
}

#[test]
fn test_cli_parsing_branch_create() {
    let args = vec![
        "ah",
        "agent",
        "branch",
        "create",
        "01HXXXXXXXXXXXXXXXXXXXXX",
        "--name",
        "test-branch",
    ];
    let cli = ah_cli::try_parse_on_ah_main_stack(args).unwrap();
    assert!(matches!(
        cli.command,
        Some(Commands::Agent { subcommand })
            if matches!(
                subcommand.as_ref(),
                AgentCommands::Branch(ref b)
                    if matches!(
                        b.command,
                        Some(ah_cli::agent::branch::BranchSubcommands::Create(ref create_args))
                            if create_args.snapshot_id == Some("01HXXXXXXXXXXXXXXXXXXXXX".to_string())
                            && create_args.name == Some("test-branch".to_string())
                    )
            )
    ));
}

#[test]
fn test_cli_parsing_branch_create_dry_run() {
    let args = vec!["ah", "agent", "branch", "create", "--dry-run"];
    let cli = ah_cli::try_parse_on_ah_main_stack(args).unwrap();
    assert!(matches!(
        cli.command,
        Some(Commands::Agent { subcommand })
            if matches!(
                subcommand.as_ref(),
                AgentCommands::Branch(ref b)
                    if matches!(
                        b.command,
                        Some(ah_cli::agent::branch::BranchSubcommands::Create(ref create_args))
                            if create_args.dry_run
                    )
            )
    ));
}

#[test]
fn test_cli_parsing_branch_create_no_enter() {
    let args = vec!["ah", "agent", "branch", "create", "SNAP123", "--no-enter"];
    let cli = ah_cli::try_parse_on_ah_main_stack(args).unwrap();
    assert!(matches!(
        cli.command,
        Some(Commands::Agent { subcommand })
            if matches!(
                subcommand.as_ref(),
                AgentCommands::Branch(ref b)
                    if matches!(
                        b.command,
                        Some(ah_cli::agent::branch::BranchSubcommands::Create(ref create_args))
                            if create_args.no_enter
                    )
            )
    ));
}

#[test]
fn test_cli_parsing_branch_enter() {
    let args = vec!["ah", "agent", "branch", "enter", "0000000000000042"];
    let cli = ah_cli::try_parse_on_ah_main_stack(args).unwrap();
    assert!(matches!(
        cli.command,
        Some(Commands::Agent { subcommand })
            if matches!(
                subcommand.as_ref(),
                AgentCommands::Branch(ref b)
                    if matches!(
                        b.command,
                        Some(ah_cli::agent::branch::BranchSubcommands::Enter(ref enter_args))
                            if enter_args.branch == Some("0000000000000042".to_string())
                    )
            )
    ));
}

#[test]
fn test_cli_parsing_branch_enter_with_command() {
    let args = vec![
        "ah",
        "agent",
        "branch",
        "enter",
        "0000000000000042",
        "--",
        "ls",
        "-la",
    ];
    let cli = ah_cli::try_parse_on_ah_main_stack(args).unwrap();
    assert!(matches!(
        cli.command,
        Some(Commands::Agent { subcommand })
            if matches!(
                subcommand.as_ref(),
                AgentCommands::Branch(ref b)
                    if matches!(
                        b.command,
                        Some(ah_cli::agent::branch::BranchSubcommands::Enter(ref enter_args))
                            if enter_args.command == vec!["ls".to_string(), "-la".to_string()]
                    )
            )
    ));
}

#[test]
fn test_cli_parsing_branch_delete() {
    let args = vec![
        "ah",
        "agent",
        "branch",
        "delete",
        "0000000000000042",
        "--force",
        "--yes",
    ];
    let cli = ah_cli::try_parse_on_ah_main_stack(args).unwrap();
    assert!(matches!(
        cli.command,
        Some(Commands::Agent { subcommand })
            if matches!(
                subcommand.as_ref(),
                AgentCommands::Branch(ref b)
                    if matches!(
                        b.command,
                        Some(ah_cli::agent::branch::BranchSubcommands::Delete(ref delete_args))
                            if delete_args.force && delete_args.yes
                    )
            )
    ));
}

#[test]
fn test_cli_parsing_branch_default_subcommand() {
    // Bare `ah agent branch` should parse successfully (no subcommand = fuzzy enter)
    let args = vec!["ah", "agent", "branch"];
    let cli = ah_cli::try_parse_on_ah_main_stack(args).unwrap();
    assert!(matches!(
        cli.command,
        Some(Commands::Agent { subcommand })
            if matches!(
                subcommand.as_ref(),
                AgentCommands::Branch(ref b)
                    if b.command.is_none()
            )
    ));
}

#[test]
fn test_cli_parsing_branch_with_global_mount() {
    let args = vec!["ah", "agent", "branch", "--mount", "/custom/mount", "list"];
    let cli = ah_cli::try_parse_on_ah_main_stack(args).unwrap();
    assert!(matches!(
        cli.command,
        Some(Commands::Agent { subcommand })
            if matches!(
                subcommand.as_ref(),
                AgentCommands::Branch(ref b)
                    if b.mount == Some(std::path::PathBuf::from("/custom/mount"))
            )
    ));
}

// ---------------------------------------------------------------------------
// Dry-run integration test (no daemon required)
// ---------------------------------------------------------------------------

#[test]
fn test_branch_create_dry_run_reports_provider() {
    use assert_cmd::cargo::cargo_bin_cmd;

    let mut cmd = cargo_bin_cmd!("ah");
    let output = cmd
        .arg("agent")
        .arg("branch")
        .arg("create")
        .arg("--dry-run")
        .env("AH_DISABLE_ANALYTICS", "1")
        .env("AH_SUPPRESS_TIPS", "1")
        .output()
        .expect("Failed to run ah agent branch create --dry-run");

    // The command should succeed (exit 0) even without a daemon
    assert!(
        output.status.success(),
        "dry-run should succeed without daemon; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    // Dry-run output goes to stdout and should mention provider detection
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Provider") || stdout.contains("Dry-run"),
        "dry-run output should mention provider detection; got stdout: {}",
        stdout
    );
}
