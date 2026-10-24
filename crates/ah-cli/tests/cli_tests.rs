// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Every test runs on the stack `ah` parses its command line on
//! ([`ah_cli::on_ah_main_stack`]): building the whole `ah` command tree in a
//! debug build takes about 1.5 MiB of stack, at the edge of a test thread's
//! 2 MiB, and these tests used to overflow it.

use ah_cli::{
    AgentCommands, Cli, Commands, Parser, agent::fs::AgentHarborFsCommands, vm::VmCommands,
};
use ah_domain_types::starting_point::{StartingPointId, StartingPointMode};
use clap::CommandFactory;

#[test]
fn test_cli_parsing_vm_import_replace_is_explicit_and_json_is_global() {
    ah_cli::on_ah_main_stack(test_cli_parsing_vm_import_replace_is_explicit_and_json_is_global_body)
}

fn test_cli_parsing_vm_import_replace_is_explicit_and_json_is_global_body() {
    let log_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("target/test-logs/ah-cli-vm-import");
    std::fs::create_dir_all(&log_dir).expect("create VM import CLI test log directory");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system time before epoch")
        .as_nanos();
    let log_path = log_dir.join(format!("parse-{}-{nanos}.log", std::process::id()));

    let create_only =
        Cli::try_parse_from(["ah", "vm", "import", "/tmp/base.qcow2", "--as", "ah-base"])
            .expect("create-only VM import parses");
    let Some(Commands::Vm(create_only_vm)) = create_only.command else {
        panic!("expected VM command; log={}", log_path.display());
    };
    let VmCommands::Import(create_only_args) = create_only_vm.command else {
        panic!("expected VM import command; log={}", log_path.display());
    };
    assert!(!create_only_args.replace, "replacement must default off");
    assert!(!create_only_vm.json, "JSON must default off");

    let replacing = Cli::try_parse_from([
        "ah",
        "vm",
        "import",
        "/tmp/base.qcow2",
        "--as",
        "ah-base",
        "--replace",
        "--json",
    ])
    .expect("replacement VM import parses");
    let Some(Commands::Vm(replacing_vm)) = replacing.command else {
        panic!("expected VM command; log={}", log_path.display());
    };
    let VmCommands::Import(replacing_args) = replacing_vm.command else {
        panic!("expected VM import command; log={}", log_path.display());
    };
    std::fs::write(
        &log_path,
        format!(
            "create_only_replace={}\nreplace={}\njson={}\n",
            create_only_args.replace, replacing_args.replace, replacing_vm.json
        ),
    )
    .expect("write VM import CLI test log");
    assert!(
        replacing_args.replace,
        "--replace must opt into replacement"
    );
    assert!(
        replacing_vm.json,
        "--json must reach the VM command dispatcher"
    );
}

/// Tests CLI parses `agent fs init-session` with all options.
#[test]
fn test_cli_parsing_init_session() {
    ah_cli::on_ah_main_stack(test_cli_parsing_init_session_body)
}

fn test_cli_parsing_init_session_body() {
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
        Some(Commands::Agent { subcommand })
            if matches!(
                subcommand.as_ref(),
                AgentCommands::Fs {
                    subcommand: AgentHarborFsCommands::InitSession(_)
                }
            )
    ));
}

/// Tests CLI parses `agent fs snapshots` with session ID.
#[test]
fn test_cli_parsing_snapshots() {
    ah_cli::on_ah_main_stack(test_cli_parsing_snapshots_body)
}

fn test_cli_parsing_snapshots_body() {
    let args = vec!["ah", "agent", "fs", "snapshots", "my-session-id"];

    let cli = Cli::try_parse_from(args).unwrap();
    assert!(matches!(
        cli.command,
        Some(Commands::Agent { subcommand })
            if matches!(
                subcommand.as_ref(),
                AgentCommands::Fs {
                    subcommand: AgentHarborFsCommands::Snapshots(_)
                }
            )
    ));
}

/// Tests CLI parses `agent fs branch create` with snapshot and name.
#[test]
fn test_cli_parsing_branch_create() {
    ah_cli::on_ah_main_stack(test_cli_parsing_branch_create_body)
}

fn test_cli_parsing_branch_create_body() {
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
        Some(Commands::Agent { subcommand })
            if matches!(
                subcommand.as_ref(),
                AgentCommands::Fs {
                    subcommand: AgentHarborFsCommands::Branch { .. }
                }
            )
    ));
}

/// Tests CLI parses `agent fs branch list` subcommand.
#[test]
fn test_cli_parsing_branch_list() {
    ah_cli::on_ah_main_stack(test_cli_parsing_branch_list_body)
}

fn test_cli_parsing_branch_list_body() {
    let args = vec!["ah", "agent", "fs", "branch", "list"];

    let cli = Cli::try_parse_from(args).unwrap();
    assert!(matches!(
        cli.command,
        Some(Commands::Agent { subcommand })
            if matches!(
                subcommand.as_ref(),
                AgentCommands::Fs {
                    subcommand: AgentHarborFsCommands::Branch { .. }
                }
            )
    ));
}

/// Tests CLI parses `agent fs branch enter` with trailing command.
#[test]
fn test_cli_parsing_branch_enter() {
    ah_cli::on_ah_main_stack(test_cli_parsing_branch_enter_body)
}

fn test_cli_parsing_branch_enter_body() {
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
        Some(Commands::Agent { subcommand })
            if matches!(
                subcommand.as_ref(),
                AgentCommands::Fs {
                    subcommand: AgentHarborFsCommands::Branch { .. }
                }
            )
    ));
}

/// Tests CLI rejects invalid subcommand with error.
#[test]
fn test_cli_invalid_command() {
    ah_cli::on_ah_main_stack(test_cli_invalid_command_body)
}

fn test_cli_invalid_command_body() {
    let args = vec!["ah", "agent", "fs", "invalid", "command"];

    assert!(Cli::try_parse_from(args).is_err());
}

/// Tests direct agent launchers can read large prompts from files.
#[test]
fn test_cli_parsing_direct_launcher_prompt_file() {
    ah_cli::on_ah_main_stack(test_cli_parsing_direct_launcher_prompt_file_body)
}

fn test_cli_parsing_direct_launcher_prompt_file_body() {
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
        Some(Commands::Codex(ref args))
            if args.prompt_file.as_deref() == Some(std::path::Path::new("/tmp/review.prompt.md"))
    ));
}

/// Starting-point selectors form an open value domain: named modes are useful
/// completion candidates, but an artifact ID must parse on every launch path.
#[test]
fn test_cli_parsing_starting_point_modes_and_artifact_ids() {
    ah_cli::on_ah_main_stack(test_cli_parsing_starting_point_modes_and_artifact_ids_body)
}

fn test_cli_parsing_starting_point_modes_and_artifact_ids_body() {
    let log_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("target/test-logs/ah-cli-starting-point-parser");
    std::fs::create_dir_all(&log_dir).expect("create starting-point parser test log directory");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system time before epoch")
        .as_nanos();
    let log_path = log_dir.join(format!("parse-{}-{nanos}.log", std::process::id()));
    let mut evidence = String::new();

    let cases = [
        ("auto", StartingPointMode::Auto),
        ("clean", StartingPointMode::Clean),
        ("dirty", StartingPointMode::Dirty),
        (
            "sp-artifact-sha256-0123456789abcdef",
            StartingPointMode::Specific(StartingPointId::new(
                "sp-artifact-sha256-0123456789abcdef",
            )),
        ),
    ];

    for (raw, expected) in cases {
        let review = Cli::try_parse_from(["ah", "review", "codebase", "--starting-point", raw])
            .unwrap_or_else(|error| {
                evidence.push_str(&format!("review value={raw} error={error}\n"));
                std::fs::write(&log_path, &evidence).expect("write parser failure log");
                panic!(
                    "review starting-point parsing failed; log={} ({} bytes)",
                    log_path.display(),
                    evidence.len()
                );
            });
        let Some(Commands::Review(review_args)) = review.command else {
            std::fs::write(&log_path, &evidence).expect("write parser failure log");
            panic!(
                "expected review command; log={} ({} bytes)",
                log_path.display(),
                evidence.len()
            );
        };
        let ah_cli::review::ReviewCommand::Codebase(review_args) = review_args.command else {
            std::fs::write(&log_path, &evidence).expect("write parser failure log");
            panic!(
                "expected codebase review command; log={} ({} bytes)",
                log_path.display(),
                evidence.len()
            );
        };
        evidence.push_str(&format!(
            "surface=review value={raw} parsed={:?}\n",
            review_args.common.starting_point
        ));
        std::fs::write(&log_path, &evidence).expect("write parser evidence log");
        assert_eq!(
            review_args.common.starting_point.as_ref(),
            Some(&expected),
            "review parsed the wrong starting point; log={} ({} bytes)",
            log_path.display(),
            evidence.len()
        );

        let direct =
            Cli::try_parse_from(["ah", "codex", "--starting-point", raw]).unwrap_or_else(|error| {
                evidence.push_str(&format!("direct value={raw} error={error}\n"));
                std::fs::write(&log_path, &evidence).expect("write parser failure log");
                panic!(
                    "direct-launch starting-point parsing failed; log={} ({} bytes)",
                    log_path.display(),
                    evidence.len()
                );
            });
        let Some(Commands::Codex(direct_args)) = direct.command else {
            std::fs::write(&log_path, &evidence).expect("write parser failure log");
            panic!(
                "expected direct Codex command; log={} ({} bytes)",
                log_path.display(),
                evidence.len()
            );
        };
        evidence.push_str(&format!(
            "surface=direct-codex value={raw} parsed={:?}\n",
            direct_args.common.starting_point
        ));
        std::fs::write(&log_path, &evidence).expect("write parser evidence log");
        assert_eq!(
            direct_args.common.starting_point.as_ref(),
            Some(&expected),
            "direct launcher parsed the wrong starting point; log={} ({} bytes)",
            log_path.display(),
            evidence.len()
        );
    }

    let mut command = Cli::command();
    for surface in ["review", "codex"] {
        let subcommand = if surface == "review" {
            command
                .find_subcommand_mut("review")
                .unwrap_or_else(|| {
                    std::fs::write(&log_path, &evidence).expect("write parser failure log");
                    panic!(
                        "review subcommand missing; log={} ({} bytes)",
                        log_path.display(),
                        evidence.len()
                    )
                })
                .find_subcommand_mut("codebase")
                .unwrap_or_else(|| {
                    std::fs::write(&log_path, &evidence).expect("write parser failure log");
                    panic!(
                        "review codebase subcommand missing; log={} ({} bytes)",
                        log_path.display(),
                        evidence.len()
                    )
                })
        } else {
            command.find_subcommand_mut("codex").unwrap_or_else(|| {
                std::fs::write(&log_path, &evidence).expect("write parser failure log");
                panic!(
                    "codex subcommand missing; log={} ({} bytes)",
                    log_path.display(),
                    evidence.len()
                )
            })
        };
        let starting_point = subcommand
            .get_arguments()
            .find(|arg| arg.get_id() == "starting_point")
            .unwrap_or_else(|| {
                std::fs::write(&log_path, &evidence).expect("write parser failure log");
                panic!(
                    "starting-point argument missing from {surface}; log={} ({} bytes)",
                    log_path.display(),
                    evidence.len()
                )
            });
        let possible_values = starting_point
            .get_value_parser()
            .possible_values()
            .unwrap_or_else(|| {
                std::fs::write(&log_path, &evidence).expect("write parser failure log");
                panic!(
                    "named starting-point completion candidates missing from {surface}; log={} ({} bytes)",
                    log_path.display(),
                    evidence.len()
                )
            })
            .map(|value| value.get_name().to_owned())
            .collect::<Vec<_>>();
        evidence.push_str(&format!(
            "surface={surface} completion_values={possible_values:?}\n"
        ));
        std::fs::write(&log_path, &evidence).expect("write parser evidence log");
        assert_eq!(
            possible_values,
            ["auto", "clean", "dirty"],
            "named completion values changed; log={} ({} bytes)",
            log_path.display(),
            evidence.len()
        );
        assert_eq!(
            starting_point
                .get_value_names()
                .and_then(|names| names.first())
                .map(|name| name.as_str()),
            Some("MODE|ID"),
            "help must continue advertising the open MODE|ID domain; log={} ({} bytes)",
            log_path.display(),
            evidence.len()
        );

        let help = subcommand.render_long_help().to_string();
        evidence.push_str(&format!("surface={surface} help={help:?}\n"));
        std::fs::write(&log_path, &evidence).expect("write parser evidence log");
        assert!(
            help.contains("--starting-point <MODE|ID>"),
            "rendered help lost the open MODE|ID value name; log={} ({} bytes)",
            log_path.display(),
            evidence.len()
        );
        assert!(
            help.contains("[possible values: auto, clean, dirty]"),
            "rendered help lost the named starting-point candidates; log={} ({} bytes)",
            log_path.display(),
            evidence.len()
        );
    }
}

/// Tests the split review interface accepts codebase security reviews.
#[test]
fn test_cli_parsing_review_codebase_security_focus() {
    ah_cli::on_ah_main_stack(test_cli_parsing_review_codebase_security_focus_body)
}

fn test_cli_parsing_review_codebase_security_focus_body() {
    let args = vec![
        "ah",
        "review",
        "codebase",
        "--security",
        "--focus",
        "authorization-sensitive APIs",
        "--path",
        "services/api",
    ];

    let cli = Cli::try_parse_from(args).unwrap();
    let Some(Commands::Review(review_args)) = cli.command else {
        panic!("expected review command");
    };
    let ah_cli::review::ReviewCommand::Codebase(args) = review_args.command else {
        panic!("expected codebase review command");
    };
    assert!(args.common.security);
    assert_eq!(args.common.focus, vec!["authorization-sensitive APIs"]);
    assert_eq!(args.paths, vec![std::path::PathBuf::from("services/api")]);
}

/// Tests the split review interface accepts changed-code review targets.
#[test]
fn test_cli_parsing_review_changes_range() {
    ah_cli::on_ah_main_stack(test_cli_parsing_review_changes_range_body)
}

fn test_cli_parsing_review_changes_range_body() {
    let args = vec![
        "ah",
        "review",
        "changes",
        "HEAD~3..HEAD",
        "--reviewers",
        "security,test-integrity",
    ];

    let cli = Cli::try_parse_from(args).unwrap();
    let Some(Commands::Review(review_args)) = cli.command else {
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

/// Tests review accepts the focused security suite and isolated multiplexer launch flags.
#[test]
fn test_cli_parsing_review_security_suite_jobs_multiplexer() {
    ah_cli::on_ah_main_stack(test_cli_parsing_review_security_suite_jobs_multiplexer_body)
}

fn test_cli_parsing_review_security_suite_jobs_multiplexer_body() {
    let args = vec![
        "ah",
        "review",
        "codebase",
        "--security-suite",
        "--jobs",
        "4",
        "--multiplexer",
        "tmux",
        "--working-copy",
        "isolated",
        "--fs-snapshots",
        "git",
    ];

    let cli = Cli::try_parse_from(args).unwrap();
    let Some(Commands::Review(review_args)) = cli.command else {
        panic!("expected review command");
    };
    let ah_cli::review::ReviewCommand::Codebase(args) = review_args.command else {
        panic!("expected codebase review command");
    };
    assert!(args.common.security_suite);
    assert_eq!(args.common.jobs, Some(4));
    assert_eq!(
        args.common.multiplexer,
        Some(ah_cli::review::ReviewMultiplexer::Tmux)
    );
    assert_eq!(
        args.common.working_copy.map(|mode| mode.as_str()),
        Some("isolated")
    );
    assert_eq!(args.common.fs_snapshots, ah_cli::tui::FsSnapshotsType::Git);
}

/// Tests review does not advertise the native AH multiplexer, because review
/// pane launching requires external backends that implement window/split APIs.
#[test]
fn test_cli_review_multiplexer_help_lists_only_pane_capable_backends() {
    ah_cli::on_ah_main_stack(test_cli_review_multiplexer_help_lists_only_pane_capable_backends_body)
}

fn test_cli_review_multiplexer_help_lists_only_pane_capable_backends_body() {
    let mut command = Cli::command();
    let codebase = command
        .find_subcommand_mut("review")
        .expect("review subcommand")
        .find_subcommand_mut("codebase")
        .expect("review codebase subcommand");
    let help = codebase.render_long_help().to_string();

    assert!(
        help.contains("auto")
            && help.contains("tmux")
            && help.contains("zellij")
            && help.contains("screen"),
        "review codebase help should list supported external multiplexers:\n{help}"
    );
    assert!(
        !help.contains("Native Agent Harbor")
            && !help.contains("possible values: auto, tmux, zellij, screen, ah"),
        "review codebase help must not advertise --multiplexer ah:\n{help}"
    );
}

/// Tests the parser rejects the native AH multiplexer before launch instead of
/// allowing a value that fails after reviewer setup starts.
#[test]
fn test_cli_parsing_review_rejects_native_ah_multiplexer() {
    ah_cli::on_ah_main_stack(test_cli_parsing_review_rejects_native_ah_multiplexer_body)
}

fn test_cli_parsing_review_rejects_native_ah_multiplexer_body() {
    let err = match Cli::try_parse_from([
        "ah",
        "review",
        "codebase",
        "--jobs",
        "2",
        "--multiplexer",
        "ah",
    ]) {
        Ok(_) => panic!("review should reject native AH multiplexer for pane launch"),
        Err(err) => err,
    };

    assert_eq!(err.kind(), clap::error::ErrorKind::InvalidValue);
    let message = err.to_string();
    assert!(
        message.contains("tmux") && message.contains("zellij") && message.contains("screen"),
        "parse error should point at supported review multiplexers: {message}"
    );
}

/// Tests review cleanup accepts a previous run directory.
#[test]
fn test_cli_parsing_review_cleanup() {
    ah_cli::on_ah_main_stack(test_cli_parsing_review_cleanup_body)
}

fn test_cli_parsing_review_cleanup_body() {
    let args = vec![
        "ah",
        "review",
        "cleanup",
        "target/ah-review/run-123",
        "--dry-run",
    ];

    let cli = Cli::try_parse_from(args).unwrap();
    let Some(Commands::Review(review_args)) = cli.command else {
        panic!("expected review command");
    };
    let ah_cli::review::ReviewCommand::Cleanup(args) = review_args.command else {
        panic!("expected cleanup review command");
    };
    assert_eq!(
        args.run_dir,
        std::path::PathBuf::from("target/ah-review/run-123")
    );
    assert!(args.dry_run);
}

/// Tests session log follow is exposed by the CLI.
#[test]
fn test_cli_parsing_session_logs_follow() {
    ah_cli::on_ah_main_stack(test_cli_parsing_session_logs_follow_body)
}

fn test_cli_parsing_session_logs_follow_body() {
    let args = vec![
        "ah",
        "session",
        "logs",
        "session-123",
        "--tail",
        "50",
        "--follow",
    ];

    let cli = Cli::try_parse_from(args).unwrap();
    let Some(Commands::Session { subcommand }) = cli.command else {
        panic!("expected session command");
    };
    let ah_cli::session_cmd::SessionCommands::Logs(args) = subcommand else {
        panic!("expected session logs command");
    };
    assert_eq!(args.session_id, "session-123");
    assert_eq!(args.tail, Some(50));
    assert!(args.follow);
}

/// Tests review accepts the general focused security reviewer flags.
#[test]
fn test_cli_parsing_review_focused_security_flags() {
    ah_cli::on_ah_main_stack(test_cli_parsing_review_focused_security_flags_body)
}

fn test_cli_parsing_review_focused_security_flags_body() {
    let args = vec![
        "ah",
        "review",
        "codebase",
        "--security-access-control",
        "--security-execution-boundaries",
    ];

    let cli = Cli::try_parse_from(args).unwrap();
    let Some(Commands::Review(review_args)) = cli.command else {
        panic!("expected review command");
    };
    let ah_cli::review::ReviewCommand::Codebase(args) = review_args.command else {
        panic!("expected codebase review command");
    };
    assert!(args.common.security_access_control);
    assert!(args.common.security_execution_boundaries);
}
