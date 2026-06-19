// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_cli::{AgentCommands, Cli, Commands, acp::AcpConfigDefaults, config};
use ah_logging::{CliLogLevel, get_standard_log_path_for_component};
use ah_tui::view::TuiDependencies;
use anyhow::Result;
use clap::{CommandFactory, FromArgMatches};

#[tokio::main]
async fn main() -> Result<()> {
    let command = Cli::command();
    let matches = command.clone().get_matches();
    let cli = Cli::from_arg_matches(&matches).unwrap_or_else(|e| e.exit());

    // Shell completions are self-contained: generate output and exit immediately
    // without loading configuration, setting up logging, or any other subsystem.
    if let Commands::Completions(ref args) = cli.command {
        ah_cli::completions::run(args);
        return Ok(());
    }

    #[cfg(target_os = "linux")]
    if std::env::var_os("AH_AGENT_START_WITH_DESKTOP_PROBE").is_some() {
        if let Commands::Agent { subcommand } = &cli.command {
            if let AgentCommands::Start(args) = subcommand.as_ref() {
                if args.with_desktop.is_some() {
                    let session_name = args.with_desktop.as_deref().filter(|s| *s != "auto");
                    let lifecycle =
                        ah_cli::use_cmd::desktop::lifecycle::DesktopSessionLifecycle::new_agent_owned(
                            session_name,
                        )?;
                    {
                        use std::io::Write as _;
                        let mut stdout = std::io::stdout();
                        writeln!(stdout, "{}", lifecycle.session_id())?;
                    }
                    let hold_ms = std::env::var("AH_AGENT_START_WITH_DESKTOP_PROBE_HOLD_MS")
                        .ok()
                        .and_then(|raw| raw.parse::<u64>().ok())
                        .unwrap_or(1000);
                    tokio::time::sleep(std::time::Duration::from_millis(hold_ms)).await;
                    return Ok(());
                }
            }
        }
    }

    // Load configuration from all sources (system, user, repo, repo-user, env, CLI)
    // Convert CLI arguments to JSON overrides following TOML naming conventions
    let cli_overrides = cli.to_json_overrides();
    let config_result = config::load_config(
        cli.repo.as_deref(),
        cli.config.as_deref(),
        Some(&cli_overrides),
    )?;

    // Determine if this is a command that should log to file
    let should_log_to_file = match &cli.command {
        Commands::Tui(_) => true,
        Commands::Health(_) => true,
        Commands::Onboard(_) => true,
        // ask/research use Electron+Playwright under the hood and produce
        // noisy debug output that should go to a log file, not the terminal.
        Commands::Ask(_) => true,
        Commands::Research(_) => true,
        Commands::Spec(_) => true,
        Commands::Plan(_) => true,
        // browser-profiles reads cookie databases which produces debug output
        Commands::BrowserProfiles(_) => true,
        // browser automation lifecycle/doctor checks may launch Electron.
        Commands::Browser(_) => true,
        Commands::Agent { subcommand } => matches!(
            subcommand.as_ref(),
            AgentCommands::Record(_)
                | AgentCommands::Start(_)
                | AgentCommands::Replay(_)
                | AgentCommands::BranchPoints(_)
                | AgentCommands::Workspace(_)
                | AgentCommands::AskExpert(_)
        ),
        // ACP client (bridges to external agent) logs to file
        Commands::Acp(ref args)
            if matches!(args.command, ah_cli::acp::AcpSubcommands::Client(_)) =>
        {
            true
        }
        // Direct agent launchers log to file (same as Agent Start)
        Commands::Claude(_)
        | Commands::Codex(_)
        | Commands::Copilot(_)
        | Commands::GeminiAgent(_)
        | Commands::GooseAgent(_)
        | Commands::AmpAgent(_)
        | Commands::Cursor(_)
        | Commands::OpencodeAgent(_)
        | Commands::QwenAgent(_)
        | Commands::Code(_)
        | Commands::Implement(_) => true,
        _ => false,
    };

    // Determine if we should force log-to-file (ACP access point needs clean stdout)
    let mut is_access_point = matches!(
        cli.command,
        Commands::Acp(ref args)
            if matches!(&args.command, ah_cli::acp::AcpSubcommands::Server(ref s)
                if s.daemon_child
                    || matches!(s.daemonize, ah_cli::acp::DaemonizeMode::Auto | ah_cli::acp::DaemonizeMode::Never))
    );
    is_access_point = is_access_point
        || matches!(cli.command, Commands::Server(_))
        || matches!(
            cli.command,
            Commands::Agent { ref subcommand } if matches!(subcommand.as_ref(), AgentCommands::AccessPoint(_))
        );

    // Set up centralized logging using the merged configuration, with ACP override for log file.
    let default_level = if cfg!(debug_assertions) {
        CliLogLevel::Debug
    } else {
        CliLogLevel::Info
    };
    let mut logging_args = config_result.config.logging().to_cli_logging_args();
    if is_access_point && logging_args.log_file.is_none() && logging_args.log_dir.is_none() {
        let log_path = get_standard_log_path_for_component("acp-access-point");
        logging_args.log_file = Some(log_path.to_string_lossy().into_owned());
    }
    logging_args.init_with_default_level("agent-harbor", should_log_to_file, default_level)?;

    // Helper function to get TUI dependencies for record/replay commands
    async fn get_record_tui_dependencies(
        cli: &Cli,
        config: &ah_cli::config::Config,
        headless: bool,
    ) -> Result<TuiDependencies> {
        use ah_cli::tui::TuiArgs;

        if headless {
            // Headless recorder does not need a task manager/multiplexer; use lightweight deps.
            TuiArgs::get_headless_record_dependencies(
                cli.repo.clone(),
                cli.experimental_features.clone(),
                config.repositories().cloned(),
                config.tui().clone(),
            )
            .await
        } else {
            // Full viewer mode uses normal dependency wiring (multiplexer, task manager, etc.)
            TuiArgs::get_tui_dependencies(
                cli.repo.clone(),
                None,
                None,
                None,
                None,
                cli.fs_snapshots,
                cli.experimental_features.clone(),
                config.repositories().cloned(),
                config.tui().clone(),
            )
            .await
        }
    }

    // Construct the AhLib loader once, before the match moves cli.command.
    let ah_lib = cli.ah_lib_with_config(config_result.config.ah_lib_config.as_ref());

    match cli.command {
        Commands::Acp(args) => match args.command {
            ah_cli::acp::AcpSubcommands::Server(server_args) => {
                let defaults = AcpConfigDefaults::from_config(
                    &config_result.config,
                    &config_result.resolved_json,
                );
                server_args.apply_config_defaults(defaults).run().await
            }
            ah_cli::acp::AcpSubcommands::Client(client_args) => client_args.run().await,
        },
        Commands::Config { subcommand } => subcommand.run(cli.config.as_deref()).await,
        Commands::Task { subcommand } => {
            let fs_snapshots = cli.fs_snapshots.unwrap_or_default();
            subcommand
                .run(
                    cli.config.as_deref(),
                    cli.repo.clone(),
                    fs_snapshots,
                    &config_result.config,
                    cli.json,
                )
                .await
        }
        Commands::Agent { ref subcommand } => match subcommand.as_ref() {
            AgentCommands::Branch(ref args) => args.clone().run(cli.fs_snapshots).await,
            AgentCommands::Fs {
                subcommand: ref cmd,
            } => cmd.clone().run().await,
            AgentCommands::Workspace(ref args) => args.clone().run().await,
            AgentCommands::Sandbox(ref args) => {
                args.clone().run(cli.fs_snapshots, config_result.config.sandbox()).await
            }
            AgentCommands::AccessPoint(ref args) => args.clone().run().await,
            AgentCommands::Enroll(ref args) => args.clone().run().await,
            AgentCommands::Start(ref args) => {
                let mut args = *args.clone();
                // Apply global --non-interactive flag
                if cli.non_interactive {
                    args.non_interactive = true;
                }
                // Apply global --json flag
                if cli.json {
                    args.output_format = ah_domain_types::OutputFormat::Json;
                }
                // Apply ah-lib loader from global flags, falling back to config
                args.ah_lib = ah_lib.clone();
                args.run().await
            }
            AgentCommands::Models(ref args) => {
                let mut args = args.clone();
                // Apply global --json flag
                if cli.json {
                    args.output_format = ah_domain_types::OutputFormat::Json;
                }
                args.run().await
            }
            AgentCommands::Record(args) => {
                if ah_cli::record_snapshot_cmd::dispatch_record_word(
                    &args.command,
                    &args.args,
                    &config_result.config,
                    cli.json,
                )
                .await?
                {
                    return Ok(());
                }
                // For headless passthrough mode, skip expensive TuiDependencies initialization
                // since execute_with_passthrough_api doesn't use them. This avoids blocking
                // operations like VcsRepo::new() and DatabaseManager::new() that can fail
                // or hang when the recorder is spawned in non-standard environments.
                if args.passthrough && args.headless {
                    return ah_tui::record::execute_with_passthrough_api(args.clone()).await;
                }
                let deps =
                    get_record_tui_dependencies(&cli, &config_result.config, args.headless).await?;
                ah_tui::record::execute(deps, args.clone()).await
            }
            AgentCommands::Replay(args) => ah_tui::replay::execute(args.clone()).await,
            AgentCommands::BranchPoints(args) => {
                ah_tui::record::execute_branch_points(args.clone()).await
            }
            AgentCommands::FollowCloudTask(args) => args.clone().run().await,
            AgentCommands::AskExpert(args) => {
                args.clone().run(config_result.config.research.as_ref()).await
            }
            AgentCommands::Audit(args) => ah_cli::agent::audit::execute(args.clone()).await,
            AgentCommands::Followers { ref subcommand } => match subcommand {
                ah_cli::agent::followers::FollowersCommands::Run(args) => args.clone().run().await,
                ah_cli::agent::followers::FollowersCommands::SyncFence(args) => {
                    args.clone().run().await
                }
                ah_cli::agent::followers::FollowersCommands::List(args) => args.clone().run().await,
                ah_cli::agent::followers::FollowersCommands::Slurp(args) => {
                    args.clone().run().await
                }
            },
            AgentCommands::Status(ref args) => args.clone().run().await,
        },
        Commands::Ask(args) => args.run(&config_result.config).await,
        Commands::Research(args) => args.run(&config_result.config, &ah_lib).await,
        Commands::Spec(args) => args.run(&config_result.config, &ah_lib).await,
        Commands::Plan(args) => args.run(&config_result.config, &ah_lib).await,
        Commands::ShowSandboxExecution(args) => args.run().await,
        Commands::Tui(args) => {
            args.run(
                cli.repo.clone(),
                cli.fs_snapshots,
                cli.experimental_features.clone(),
                &config_result.config,
            )
            .await
        }
        Commands::Health(args) => args.run(cli.fs_snapshots).await,
        Commands::Onboard(args) => args.run().await,
        Commands::Open(args) => args.run().await,
        Commands::Credentials(args) => args.run(&config_result).await,
        Commands::BrowserProfiles(args) => args.run().await,
        Commands::Browser(args) => args.run().await,
        Commands::Daemon(args) => args.run().await,
        Commands::Webui(args) => args.run().await,
        // Handled via early return above; this arm is unreachable but required
        // for exhaustiveness.
        Commands::Completions(_) => unreachable!("completions handled before config loading"),
        Commands::Repo(args) => args.run(cli.config.as_deref()).await,
        Commands::Snapshot(args) => args.run(&config_result.config, cli.json).await,
        Commands::Branch(args) => args.run(&config_result.config, cli.json).await,
        Commands::Feedback(args) => args.run(&config_result.config, cli.json).await,
        Commands::Search(ref args) => {
            let repo_root =
                cli.repo.as_deref().map(std::path::PathBuf::from).unwrap_or_else(|| {
                    std::env::current_dir().expect("cannot determine current directory")
                });
            ah_cli::search::run(args, &repo_root).await
        }
        Commands::Server(args) => args.run().await,
        Commands::Executor(args) => args.run().await,
        Commands::Editor(args) => args.run().await,
        Commands::EditorMux(args) => args.run().await,
        Commands::Gc(args) => args.run().await,
        Commands::Lint(ref args) => {
            let repo_root =
                cli.repo.as_deref().map(std::path::PathBuf::from).unwrap_or_else(|| {
                    std::env::current_dir().expect("cannot determine current directory")
                });
            ah_cli::lint::run(args, &repo_root).await
        }
        Commands::Manager(ref args) => {
            let workspace_root =
                cli.repo.as_deref().map(std::path::PathBuf::from).unwrap_or_else(|| {
                    std::env::current_dir().expect("cannot determine current directory")
                });
            ah_cli::manager::run(
                args,
                &workspace_root,
                &ah_lib,
                &config_result.config,
                cli.json,
            )
            .await
        }
        Commands::Messages(ref args) => {
            ah_cli::messages::run(args, &config_result.config, cli.json).await
        }
        Commands::Milestone(ref args) => {
            let repo_root =
                cli.repo.as_deref().map(std::path::PathBuf::from).unwrap_or_else(|| {
                    std::env::current_dir().expect("cannot determine current directory")
                });
            ah_cli::milestone::run(args, &repo_root).await
        }
        Commands::StartingPoints(args) => args.run().await,
        Commands::Session { subcommand } => {
            ah_cli::session_cmd::handle_session_command(subcommand, &config_result.config, cli.json)
                .await
        }
        Commands::System { subcommand } => subcommand.run().await,
        Commands::Vm(args) => args.run(),
        Commands::Voice(ref args) => {
            let repo_root =
                cli.repo.as_deref().map(std::path::PathBuf::from).unwrap_or_else(|| {
                    std::env::current_dir().expect("cannot determine current directory")
                });
            ah_cli::voice::run(args, &repo_root).await
        }
        Commands::Workspace(ref args) => {
            let cwd = std::env::current_dir()?;
            ah_cli::workspace_cmd::run(args, &cwd).await
        }
        Commands::Desktop(ref desktop_args) => match desktop_args.subcommand {
            ah_cli::use_cmd::desktop::DesktopCommands::Session(ref args) => {
                args.clone().run().await
            }
            ah_cli::use_cmd::desktop::DesktopCommands::Doctor(ref doctor_args) => {
                doctor_args.clone().run().await
            }
            ah_cli::use_cmd::desktop::DesktopCommands::Tree(ref tree_args) => {
                tree_args.clone().run().await
            }
            ah_cli::use_cmd::desktop::DesktopCommands::Find(ref args) => args.clone().run().await,
            ah_cli::use_cmd::desktop::DesktopCommands::Element(ref args) => {
                args.clone().run().await
            }
            ah_cli::use_cmd::desktop::DesktopCommands::Text(ref args) => args.clone().run().await,
            ah_cli::use_cmd::desktop::DesktopCommands::Wait(ref args) => args.clone().run().await,
            ah_cli::use_cmd::desktop::DesktopCommands::Action(ref args) => args.clone().run().await,
            ah_cli::use_cmd::desktop::DesktopCommands::Focus(ref args) => args.clone().run().await,
            ah_cli::use_cmd::desktop::DesktopCommands::Type(ref args) => args.clone().run().await,
            ah_cli::use_cmd::desktop::DesktopCommands::Key(ref args) => args.clone().run().await,
            ah_cli::use_cmd::desktop::DesktopCommands::Click(ref args) => args.clone().run().await,
            ah_cli::use_cmd::desktop::DesktopCommands::Scroll(ref args) => args.clone().run().await,
            ah_cli::use_cmd::desktop::DesktopCommands::Drag(ref args) => args.clone().run().await,
            ah_cli::use_cmd::desktop::DesktopCommands::RunScript(ref args) => {
                args.clone().run().await
            }
            ah_cli::use_cmd::desktop::DesktopCommands::Launch(ref args) => args.clone().run().await,
            ah_cli::use_cmd::desktop::DesktopCommands::ListApps(ref args) => {
                args.clone().run().await
            }
            ah_cli::use_cmd::desktop::DesktopCommands::Screenshot(ref args) => {
                args.clone().run().await
            }
            ah_cli::use_cmd::desktop::DesktopCommands::Record(ref args) => args.clone().run().await,
            ah_cli::use_cmd::desktop::DesktopCommands::RecordStart(ref args) => {
                args.clone().run().await
            }
            ah_cli::use_cmd::desktop::DesktopCommands::RecordStop(ref args) => {
                args.clone().run().await
            }
            ah_cli::use_cmd::desktop::DesktopCommands::RemoteViewStart(ref args) => {
                args.clone().run().await
            }
            ah_cli::use_cmd::desktop::DesktopCommands::RemoteViewStop(ref args) => {
                args.clone().run().await
            }
            ah_cli::use_cmd::desktop::DesktopCommands::RemoteViewStatus(ref args) => {
                args.clone().run().await
            }
            ah_cli::use_cmd::desktop::DesktopCommands::Ocr(ref args) => args.clone().run().await,
            ah_cli::use_cmd::desktop::DesktopCommands::SrStart(ref args) => {
                args.clone().run().await
            }
            ah_cli::use_cmd::desktop::DesktopCommands::SrStop(ref args) => args.clone().run().await,
            ah_cli::use_cmd::desktop::DesktopCommands::SrGetSpeech(ref args) => {
                args.clone().run().await
            }
            ah_cli::use_cmd::desktop::DesktopCommands::SrLastUtterance(ref args) => {
                args.clone().run().await
            }
            ah_cli::use_cmd::desktop::DesktopCommands::SrNavigate(ref args) => {
                args.clone().run().await
            }
            ah_cli::use_cmd::desktop::DesktopCommands::SrSpeakElement(ref args) => {
                args.clone().run().await
            }
            ah_cli::use_cmd::desktop::DesktopCommands::SrAssertSpeech(ref args) => {
                args.clone().run().await
            }
            ah_cli::use_cmd::desktop::DesktopCommands::ProfileCreate(ref args) => {
                args.clone().run().await
            }
            ah_cli::use_cmd::desktop::DesktopCommands::ProfileLogin(ref args) => {
                args.clone().run().await
            }
            ah_cli::use_cmd::desktop::DesktopCommands::McpServer(ref args) => {
                args.clone().run().await
            }
            ah_cli::use_cmd::desktop::DesktopCommands::InternalSessionHost(ref args) => {
                args.clone().run().await
            }
        },

        // Direct agent launchers
        Commands::Claude(args) => args.run().await,
        Commands::Codex(args) => args.run().await,
        Commands::Copilot(args) => args.run().await,
        Commands::GeminiAgent(args) => args.run().await,
        Commands::GooseAgent(args) => args.run().await,
        Commands::AmpAgent(args) => args.run().await,
        Commands::Cursor(args) => args.run().await,
        Commands::OpencodeAgent(args) => args.run().await,
        Commands::QwenAgent(args) => args.run().await,

        // Workflow commands
        Commands::Code(args) => args.run().await,
        Commands::Review(args) => args.run(&ah_lib).await,
        Commands::Implement(ref args) => {
            let repo_root =
                cli.repo.as_deref().map(std::path::PathBuf::from).unwrap_or_else(|| {
                    std::env::current_dir().expect("cannot determine current directory")
                });
            args.clone().run(&repo_root).await
        }
    }
}
