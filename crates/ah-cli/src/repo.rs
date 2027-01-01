// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CLI commands for repository management.
//!
//! This module implements the `ah repo` subcommands for managing the repository catalog.
//! It integrates with the RepositoryRegistry from ah-core to provide CLI access to
//! repository discovery, listing, and metadata management.

#![allow(clippy::disallowed_methods)] // CLI commands intentionally print to stdout/stderr

use ah_config_types::repositories::{LocalProviderConfig, RepositoriesConfig};
use ah_core::repository::{RepositoryRegistry, RepositoryRegistryConfig};
use ah_core::{RepositoryInfo, RepositoryProvider, RepositoryState};
use ah_domain_types::{AgentUiStyle, OutputFormat};
use ah_lib_loader::AhLib;
use ah_local_db::connection::Database;
use ah_process_output::ReliableOutput;
use ah_repo::VcsRepo;
use ah_repo_providers::LocalProvider;
use ah_starting_point::ShellPlatform;
use anyhow::{Context, Result};
use clap::{Args, Subcommand};
use crossterm::style::Stylize;
use ratatui::style::{Color, Modifier, Style};
use serde_json::json;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;

use crate::branch::BranchArgs;
use crate::table_utils::{GridTable, StyledCell};

/// Repository management commands.
#[derive(Debug, Clone, Args)]
pub struct RepoArgs {
    /// Output format for repository information
    #[arg(long, global = true)]
    pub json: bool,

    /// Compact output (less verbose)
    #[arg(long, global = true)]
    pub compact: bool,

    #[command(subcommand)]
    pub command: RepoCommands,
}

/// Available repository subcommands.
#[derive(Debug, Clone, Subcommand)]
pub enum RepoCommands {
    /// List all known repositories
    List(ListArgs),

    /// Scan filesystem for repositories
    Scan(ScanArgs),

    /// Show detailed information about a repository
    Show(ShowArgs),

    /// Add a repository to the catalog
    Add(AddArgs),

    /// Remove a repository from the catalog
    Remove(RemoveArgs),

    /// Branch management commands
    Branch(BranchArgs),

    /// Initialize starting-point configuration for a repository
    ///
    /// Detects common build systems (Makefile, Justfile, Cargo.toml,
    /// package.json, CMakeLists.txt, build.gradle) and generates
    /// a `[starting-point]` configuration snippet with the appropriate
    /// build command.
    // Boxed: `RepoInitArgs` is much larger than the other variants.
    Init(Box<RepoInitArgs>),

    /// SC11 — run the project's `.devcontainer/ah-healthcheck`.
    ///
    /// Per `specs/Nix-Devcontainer/Devcontainer-User-Setup.md
    /// §"Health Check Entrypoint (Contract)"`: if a project ships a
    /// `.devcontainer/ah-healthcheck` script, this command runs it
    /// in the project's container with `devcontainer exec`, or on
    /// this computer when `--host` is given. Without the Dev
    /// Containers CLI and without `--host` it runs nothing and
    /// fails. When no healthcheck script is present, `--host` runs
    /// the repository's `just health` / `make health` instead.
    Check(RepoCheckArgs),
}

/// Arguments for `ah repo list`
#[derive(Debug, Clone, Args)]
pub struct ListArgs {
    /// Only show local repositories
    #[arg(long)]
    pub local: bool,

    /// Only show repositories from a specific provider
    #[arg(long)]
    pub provider: Option<String>,

    /// Search query to filter repositories
    #[arg(short, long)]
    pub search: Option<String>,

    /// Sort by field (name, path, last-accessed)
    #[arg(long, default_value = "last-accessed")]
    pub sort: String,
}

/// Arguments for `ah repo scan`
#[derive(Debug, Clone, Args)]
pub struct ScanArgs {
    /// Path to scan for repositories (defaults to configured scan paths)
    #[arg(long)]
    pub path: Option<PathBuf>,

    /// Clear cache before scanning
    #[arg(long)]
    pub refresh: bool,

    /// Maximum directory depth to scan
    #[arg(long)]
    pub max_depth: Option<usize>,

    /// Exclude patterns (glob syntax)
    #[arg(long)]
    pub exclude: Vec<String>,
}

/// Arguments for `ah repo show`
#[derive(Debug, Clone, Args)]
pub struct ShowArgs {
    /// Repository path or ID
    pub repository: String,

    /// Show branches
    #[arg(long)]
    pub branches: bool,

    /// Show commit history (last N commits)
    #[arg(long)]
    pub commits: Option<usize>,
}

/// Arguments for `ah repo add`
#[derive(Debug, Clone, Args)]
pub struct AddArgs {
    /// Repository path or URL
    pub path: PathBuf,

    /// Custom name for the repository
    #[arg(long)]
    pub name: Option<String>,
}

/// Arguments for `ah repo remove`
#[derive(Debug, Clone, Args)]
pub struct RemoveArgs {
    /// Repository path or ID (not required if --all is used)
    #[arg(required_unless_present = "all")]
    pub repository: Option<String>,

    /// Remove all repositories from the catalog
    #[arg(long, conflicts_with = "repository")]
    pub all: bool,

    /// Skip confirmation prompt
    #[arg(short = 'y', long)]
    pub yes: bool,
}

/// Arguments for `ah repo init`.
#[derive(Debug, Clone, Args)]
pub struct RepoInitArgs {
    /// Project description used to guide the initialization task.
    pub project_description: Option<String>,

    /// Path to the repository (default: current directory).
    #[arg(long)]
    pub path: Option<String>,

    /// VCS to initialize or validate.
    #[arg(long, default_value = "git")]
    pub vcs: String,

    /// Development environment strategy (for example: nix, devenv, none).
    #[arg(long, default_value = "nix")]
    pub devenv: String,

    /// Dependency management strategy. Defaults to the development environment.
    #[arg(long)]
    pub deps: Option<String>,

    /// Task runner to configure (for example: just, make, npm).
    #[arg(long = "task-runner", default_value = "just")]
    pub task_runner: String,

    /// Whether to configure a devcontainer (yes, no, or auto).
    #[arg(long, default_value = "auto")]
    pub devcontainer: String,

    /// Whether to configure direnv (yes, no, or auto).
    #[arg(long, default_value = "auto")]
    pub direnv: String,

    /// Task branch to create for the initialization work.
    #[arg(long, default_value = "repo-init")]
    pub branch: String,

    /// Agent to run for the initialization task.
    #[arg(long)]
    pub agent: Option<String>,

    /// Output serialization format for the launched agent.
    #[arg(long = "output-format", value_enum, default_value = "text")]
    pub output_format: OutputFormat,

    /// Agent UI style: native (default) or Agent Harbor unified UI.
    #[arg(
        long = "agent-ui-style",
        value_name = "native|ah",
        default_value = "native"
    )]
    pub agent_ui_style: AgentUiStyle,

    /// Print the composed task prompt without launching an agent. With
    /// `--template`: print the template plan and write nothing.
    #[arg(long)]
    pub dry_run: bool,

    /// Initialize the repository as a single-repo workspace from a workspace
    /// template instead of delegating to an agent: an alias for
    /// `ah workspace init --template <NAME> <PATH>` (no agent runs)
    #[arg(
        long,
        value_name = "NAME",
        conflicts_with_all = ["project_description", "agent"]
    )]
    pub template: Option<String>,

    /// With `--template`: override a template option (`KEY=VALUE`)
    #[arg(long = "set", value_name = "KEY=VALUE", requires = "template")]
    pub set: Vec<String>,

    /// With `--template`: enable a department SaaS connector Extension
    #[arg(long = "with", value_name = "CONNECTOR", requires = "template")]
    pub with: Vec<String>,
}

pub(crate) struct RepoInitPlan {
    pub(crate) repo_path: PathBuf,
    pub(crate) prompt: String,
    pub(crate) task_args: crate::task::TaskCreateArgs,
}

/// Arguments for `ah repo check` (SC11).
#[derive(Debug, Clone, Args)]
pub struct RepoCheckArgs {
    /// Repository path (default: current directory).
    pub path: Option<String>,

    /// Run the repository's healthcheck script directly on this
    /// computer instead of in the project's container (useful when
    /// iterating on the script without rebuilding the container).
    /// Without such a script, run its `just health` / `make health`.
    #[arg(long)]
    pub host: bool,
}

/// SC11 — run `.devcontainer/ah-healthcheck` (or fall back to
/// `just health` / `make health`) and report the outcome.
///
/// Strategy (per Devcontainer-User-Setup.md §"Health Check
/// Entrypoint (Contract)"):
///   1. Look for `<repo>/.devcontainer/ah-healthcheck`.
///   2. If present AND `--host` was passed, run it directly on the
///      host.
///   3. If present AND `devcontainer exec` is available, invoke
///      `devcontainer exec --workspace-folder <repo> --
///      .devcontainer/ah-healthcheck --json`.
///   4. If present AND no devcontainer CLI is available, fail
///      without running the script. It is the repository's code, so
///      only `--host` lets it run outside the container.
///   5. If absent AND `--host` was passed, try `just health` /
///      `make health` in the repo root. Without `--host`, fail
///      without running them.
///
/// Returns the script's exit code as the function's Ok/Err disposition
/// (Ok for 0, anyhow::bail for non-zero). The stdout is echoed
/// verbatim so JSON consumers can parse the structured output.
pub async fn run_repo_check(args: &RepoCheckArgs, json: bool) -> Result<()> {
    let repo_path = match &args.path {
        Some(p) => std::fs::canonicalize(p).with_context(|| format!("resolve repo path: {p}"))?,
        None => std::env::current_dir().context("get cwd")?,
    };

    let healthcheck = repo_path.join(".devcontainer").join("ah-healthcheck");
    let healthcheck_exists = healthcheck.is_file();
    let dc_cli_available = which::which("devcontainer").is_ok();

    let (cmd_label, output): (String, std::process::Output) = if healthcheck_exists {
        if args.host {
            // Direct host invocation, only on the user's word. Most
            // useful when iterating on the script itself (no rebuild
            // required).
            let mut cmd = std::process::Command::new(&healthcheck);
            if json {
                cmd.arg("--json");
            }
            cmd.current_dir(&repo_path);
            (
                ".devcontainer/ah-healthcheck (host-direct)".to_string(),
                cmd.reliable_output()
                    .with_context(|| format!("invoke {}", healthcheck.display()))?,
            )
        } else if !dc_cli_available {
            // The script is whatever the repository ships: outside the
            // project's container it runs only on the user's word.
            anyhow::bail!(
                "the Dev Containers CLI (`devcontainer`) is not on PATH, so \
                 .devcontainer/ah-healthcheck was not run. Install the CLI to run it in the \
                 project's container, or pass --host, which runs the repository's script \
                 directly on this computer"
            );
        } else {
            // Default path: devcontainer exec.
            let mut cmd = std::process::Command::new("devcontainer");
            cmd.args([
                "exec",
                "--workspace-folder",
                repo_path.to_string_lossy().as_ref(),
                "--",
                ".devcontainer/ah-healthcheck",
            ]);
            if json {
                cmd.arg("--json");
            }
            (
                "devcontainer exec -- .devcontainer/ah-healthcheck".to_string(),
                cmd.reliable_output().context("invoke devcontainer exec")?,
            )
        }
    } else {
        // No healthcheck script — the project may have a `just health` /
        // `make health` recipe instead.
        let has_just = repo_path.join("Justfile").is_file() || repo_path.join("justfile").is_file();
        let has_make = repo_path.join("Makefile").is_file() || repo_path.join("makefile").is_file();
        let runner = if has_just && which::which("just").is_ok() {
            "just"
        } else if has_make && which::which("make").is_ok() {
            "make"
        } else {
            let missing = if has_just || has_make {
                "the program that runs its Justfile or Makefile is not on PATH"
            } else {
                "it has no Justfile/Makefile to fall back to"
            };
            anyhow::bail!(
                "no .devcontainer/ah-healthcheck found at {}, and {missing}, so nothing was run. \
                 A repository's own `just health` or `make health` runs directly on this computer, \
                 with --host",
                repo_path.display()
            );
        };
        if !args.host {
            // The recipe is the repository's code too, and it runs on the
            // host: the same rule as for the script, CLI or not.
            anyhow::bail!(
                "no .devcontainer/ah-healthcheck found at {}, so nothing was run. Pass --host to \
                 run the repository's own `{runner} health` directly on this computer",
                repo_path.display()
            );
        }
        let mut cmd = std::process::Command::new(runner);
        cmd.arg("health").current_dir(&repo_path);
        (
            format!("{runner} health (fallback; no .devcontainer/ah-healthcheck found)"),
            cmd.reliable_output().with_context(|| format!("invoke {runner} health"))?,
        )
    };

    // Echo the script output. We never re-format the JSON because
    // consumers parse it verbatim.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stdout.is_empty() {
        print!("{stdout}");
        if !stdout.ends_with('\n') {
            println!();
        }
    }
    if !stderr.is_empty() {
        eprint!("{stderr}");
    }

    if !output.status.success() {
        anyhow::bail!(
            "ah repo check failed: {cmd_label} exit {}",
            output.status.code().unwrap_or(-1)
        );
    }
    Ok(())
}

/// Detect common build systems and return an appropriate build command for the
/// **host** platform.
///
/// See [`detect_build_command_for`] for the platform-awareness contract; this
/// wrapper simply targets the interpreter this binary will actually spawn.
pub fn detect_build_command(repo_path: &std::path::Path) -> Option<String> {
    detect_build_command_for(repo_path, ShellPlatform::host())
}

/// Detect common build systems and return a build command valid for
/// `platform`'s command interpreter.
///
/// Checks for the presence of well-known build system files in the given
/// directory and returns a suitable command for building the project. Files are
/// checked in order of specificity: more specialized build systems (Justfile)
/// take priority over generic ones (Makefile).
///
/// # Why this is platform-aware
///
/// The command produced here is written into the repository's
/// `starting-point.build-command`, and is later executed by the platform's
/// native command interpreter (`sh -c` on Unix, `%ComSpec% /C` on Windows —
/// see [`ah_starting_point::build_shell`]). Emitting POSIX shell syntax
/// unconditionally therefore produces a command that cannot run on the machine
/// that just generated it:
///
/// - `make -j$(nproc)` — `$(...)` is POSIX command substitution and `nproc` is
///   GNU coreutils. `cmd.exe` passes `$(nproc)` through **literally**, so make
///   receives `-j$(nproc)` and fails with *"the '-j' option requires a positive
///   integer argument"*. `%NUMBER_OF_PROCESSORS%` is the cmd-native equivalent
///   and is always set by Windows.
/// - `./gradlew build` — the POSIX launcher script. Windows uses the
///   `gradlew.bat` sibling Gradle generates next to it, and `cmd.exe` does not
///   accept a `./` prefix (`'.' is not recognized as an internal or external
///   command`). The `.\` prefix is used rather than a bare name so the command
///   also works where `NoDefaultCurrentDirectoryInExePath` is set, which
///   removes the current directory from `cmd.exe`'s executable search.
///
/// `cargo build`, `npm ci && npm run build`, `just build`, and
/// `cmake --build build` are already valid under both interpreters (`&&` is a
/// `cmd.exe` operator too), so they are platform-independent.
///
/// A project that would rather write one POSIX command for every platform can
/// point `command-execution-shell-windows` at a POSIX shell instead; the point
/// of this function is that a freshly initialised repository works *without*
/// that step.
pub fn detect_build_command_for(
    repo_path: &std::path::Path,
    platform: ShellPlatform,
) -> Option<String> {
    let windows = platform == ShellPlatform::Windows;

    // Check in order of specificity -- more specialized build systems first.
    if repo_path.join("Justfile").exists() || repo_path.join("justfile").exists() {
        return Some("just build".to_string());
    }
    if repo_path.join("Makefile").exists() || repo_path.join("makefile").exists() {
        return Some(if windows {
            "make -j%NUMBER_OF_PROCESSORS%".to_string()
        } else {
            "make -j$(nproc)".to_string()
        });
    }
    if repo_path.join("Cargo.toml").exists() {
        return Some("cargo build".to_string());
    }
    if repo_path.join("package.json").exists() {
        return Some("npm ci && npm run build".to_string());
    }
    if repo_path.join("CMakeLists.txt").exists() {
        return Some("cmake --build build".to_string());
    }
    if repo_path.join("build.gradle").exists() || repo_path.join("build.gradle.kts").exists() {
        return Some(if windows {
            r".\gradlew.bat build".to_string()
        } else {
            "./gradlew build".to_string()
        });
    }
    None
}

impl RepoInitArgs {
    /// The `ah workspace init` invocation `--template` forwards to, or `None`
    /// when no template was requested. The repository (`--path`, else the
    /// current directory) is the root of the single-repo workspace.
    pub fn workspace_init_args(&self, json: bool) -> Option<crate::workspace_cmd::InitArgs> {
        let template = self.template.clone()?;
        Some(crate::workspace_cmd::InitArgs {
            path: self.path.as_ref().map(PathBuf::from),
            template: Some(template),
            list_templates: false,
            dry_run: self.dry_run,
            set: self.set.clone(),
            with: self.with.clone(),
            name: None,
            json,
        })
    }

    /// Execute repo init by composing an ah-lib prompt and delegating to `ah task create`.
    pub async fn run(
        &self,
        ah_lib: &AhLib,
        global_config: Option<&str>,
        fs_snapshots: Option<crate::tui::FsSnapshotsType>,
        json: bool,
    ) -> Result<()> {
        // `--template` is an alias for `ah workspace init --template`: a
        // single-repo workspace is applied directly, with no agent task.
        if let Some(init) = self.workspace_init_args(json) {
            let cwd = std::env::current_dir().context("Failed to determine current directory")?;
            let config = crate::config::load_config(self.path.as_deref(), global_config, None)?;
            return crate::workspace_cmd::run_workspace_init(&init, &cwd, &config);
        }

        // The task below always starts on this machine. Where its agent would
        // refuse the spec the task hands it, say what works here instead.
        if !self.dry_run {
            // The root of the task's repository, as the task finds it.
            let start = match &self.path {
                Some(path) => PathBuf::from(path),
                None => std::env::current_dir()?,
            };
            let root = config_core::paths::discover_repo_root(&start).unwrap_or(start);
            let root = root.to_string_lossy();
            let config = crate::config::load_config(Some(&root), global_config, None)?;
            crate::sandbox_selection::refuse_handed_over_spec(
                &config.effective,
                ah_config_types::policy_floor::SessionPolicy::from_env(),
                crate::sandbox_selection::SpecHandover::RepoInit,
            )?;
        }

        let plan = self.plan(ah_lib)?;

        if self.dry_run {
            println!("{}", plan.prompt);
            return Ok(());
        }

        plan.task_args
            .run(
                global_config,
                Some(plan.repo_path.to_string_lossy().to_string()),
                fs_snapshots.unwrap_or(crate::tui::FsSnapshotsType::Disable),
                json,
            )
            .await
    }

    pub(crate) fn plan(&self, ah_lib: &AhLib) -> Result<RepoInitPlan> {
        let repo_path = match &self.path {
            Some(p) => std::fs::canonicalize(p)
                .with_context(|| format!("Failed to resolve repository path: {p}"))?,
            None => std::env::current_dir().context("Failed to determine current directory")?,
        };

        let build_command = detect_build_command(&repo_path);
        let prompt = self.compose_prompt(ah_lib, &repo_path, build_command.as_deref())?;

        let mut task_args = crate::task::TaskCreateArgs {
            branch: Some(self.branch.clone()),
            prompt: Some(prompt.clone()),
            non_interactive: true,
            output_format: self.output_format,
            agent_ui_style: self.agent_ui_style,
            assume_yes: true,
            push_to_remote: Some("no".to_string()),
            // `ah repo init` bootstraps the LOCAL working copy it just
            // resolved, and has always run locally. State that, so a
            // `remote-server` in the user's environment or configuration does
            // not silently relocate it (M29 made a named server route every
            // prompt; before that, this path was local by accident of the
            // prompt not matching a substring heuristic).
            execution: crate::task::TaskExecutionMode::Local,
            ..Default::default()
        };
        if let Some(agent) = &self.agent {
            task_args.agents.push(agent.clone());
        }
        Ok(RepoInitPlan {
            repo_path,
            prompt,
            task_args,
        })
    }

    fn compose_prompt(
        &self,
        ah_lib: &AhLib,
        repo_path: &std::path::Path,
        build_command: Option<&str>,
    ) -> Result<String> {
        let template = ah_lib
            .workflow("repo-init.md")
            .context("Failed to load repo-init.md from ah-lib")?;
        let description = self
            .project_description
            .as_deref()
            .unwrap_or("Initialize this repository for Agent Harbor-driven development.");
        let deps = self.deps.as_deref().unwrap_or(&self.devenv);
        // `fs::canonicalize` on Windows returns a `\\?\`-prefixed extended-
        // length path. That prefix is a Win32 API artefact and is confusing
        // when the resolved path is surfaced to a human/agent inside the
        // prompt — strip it before templating so the prompt shows the plain
        // drive-letter form users actually type.
        Ok(template
            .replace("{{PROJECT_DESCRIPTION}}", description)
            .replace(
                "{{REPO_PATH}}",
                &strip_verbatim_prefix(repo_path).display().to_string(),
            )
            .replace("{{VCS}}", &self.vcs)
            .replace("{{DEVENV}}", &self.devenv)
            .replace("{{DEPS}}", deps)
            .replace("{{TASK_RUNNER}}", &self.task_runner)
            .replace("{{DEVCONTAINER}}", &self.devcontainer)
            .replace("{{DIRENV}}", &self.direnv)
            .replace(
                "{{DETECTED_BUILD_COMMAND}}",
                build_command.unwrap_or("none"),
            ))
    }
}

/// Strip the Windows `\\?\` verbatim-length prefix (and its `UNC\` sub-form)
/// so paths surfaced to users/agents look like plain drive-letter paths. On
/// non-Windows platforms this is the identity.
fn strip_verbatim_prefix(path: &std::path::Path) -> std::path::PathBuf {
    #[cfg(windows)]
    {
        let s = path.as_os_str().to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return std::path::PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return std::path::PathBuf::from(rest);
        }
    }
    path.to_path_buf()
}

impl RepoArgs {
    /// Execute the repository command.
    pub async fn run(
        self,
        config_path: Option<&str>,
        ah_lib: &AhLib,
        fs_snapshots: Option<crate::tui::FsSnapshotsType>,
    ) -> Result<()> {
        // SC11: `check` and `init` are pure host-side ops; skip the
        // database init (which would otherwise require migrations to
        // succeed). These subcommands don't touch the repository
        // catalog at all.
        match &self.command {
            RepoCommands::Check(args) => {
                return run_repo_check(args, self.json).await;
            }
            RepoCommands::Init(args) => {
                return args.run(ah_lib, config_path, fs_snapshots, self.json).await;
            }
            _ => {}
        }

        // Load configuration
        let config_result = crate::config::load_config(None, config_path, None)?;
        let repo_config = config_result
            .resolved_json
            .get("repositories")
            .and_then(|v| serde_json::from_value::<RepositoriesConfig>(v.clone()).ok())
            .unwrap_or_default();

        // Initialize database using the default agent-harbor database location
        let db = Database::open_default().await?;

        // Create registry
        let registry = create_registry(&db, &repo_config).await?;

        // Execute subcommand
        match self.command {
            RepoCommands::List(args) => {
                let repos = list_repositories(&registry, &args).await?;
                if self.json {
                    print_repositories_json(&repos)?;
                } else {
                    print_repositories_table(&repos, self.compact)?;
                }
            }
            RepoCommands::Scan(args) => {
                scan_repositories(&registry, &repo_config, &args, self.json).await?;
            }
            RepoCommands::Show(args) => {
                show_repository(&registry, &args, self.json).await?;
            }
            RepoCommands::Add(args) => {
                add_repository(&registry, &args, self.json).await?;
            }
            RepoCommands::Remove(args) => {
                remove_repository(&registry, &args, self.json).await?;
            }
            RepoCommands::Branch(mut args) => {
                // Propagate global --json flag to branch subcommand
                if self.json {
                    args.json = true;
                }
                // Pass registry to enable repository name resolution
                args.run(&registry).await?;
            }
            RepoCommands::Init(args) => {
                args.run(ah_lib, config_path, fs_snapshots, self.json).await?;
            }
            RepoCommands::Check(args) => {
                run_repo_check(&args, self.json).await?;
            }
        }

        Ok(())
    }
}

/// Create and configure a repository registry.
async fn create_registry(db: &Database, config: &RepositoriesConfig) -> Result<RepositoryRegistry> {
    let registry_config = RepositoryRegistryConfig {
        cache_ttl: config.cache_ttl(),
        max_cached_repos: config.max_cached_repos,
        max_cached_vcs_repos: config.max_cached_vcs_repos,
    };

    let registry = RepositoryRegistry::new(db.clone(), registry_config)?;

    // Register local provider if enabled
    if config.local.enabled {
        let provider = create_local_provider(&config.local);
        registry.register_provider(Arc::new(provider));
    }

    Ok(registry)
}

/// Create a local filesystem provider from configuration.
fn create_local_provider(config: &LocalProviderConfig) -> LocalProvider {
    let scan_paths = if config.scan_paths.is_empty() {
        // Default scan paths
        vec![
            dirs::home_dir().unwrap_or_else(|| PathBuf::from("~")).join("code"),
            dirs::home_dir().unwrap_or_else(|| PathBuf::from("~")).join("projects"),
        ]
    } else {
        config.scan_paths.iter().map(PathBuf::from).collect()
    };

    let mut provider = LocalProvider::new(scan_paths);

    provider = provider.with_max_depth(config.max_depth);
    provider = provider.with_exclude_patterns(config.exclude_patterns.clone());
    provider = provider.with_follow_symlinks(config.follow_symlinks);

    provider
}

/// List repositories based on filter criteria.
async fn list_repositories(
    registry: &RepositoryRegistry,
    args: &ListArgs,
) -> Result<Vec<RepositoryInfo>> {
    let mut repos = if let Some(query) = &args.search {
        registry.search(query).await?
    } else {
        registry.list_all().await?
    };

    // Filter by provider if specified
    if let Some(_provider_name) = &args.provider {
        repos.retain(|_repo| {
            // Check if the repository was discovered by this provider
            // For now, we consider all local repos as "local" provider
            // TODO: Implement provider tracking in RepositoryInfo metadata
            true
        });
    }

    // Filter local-only if requested
    if args.local {
        repos.retain(|repo| repo.remote_url.is_none());
    }

    // Sort repositories
    match args.sort.as_str() {
        "name" => repos.sort_by(|a, b| a.name.cmp(&b.name)),
        "path" => repos.sort_by(|a, b| a.path.cmp(&b.path)),
        "last-accessed" => repos.sort_by(|a, b| b.last_accessed.cmp(&a.last_accessed)),
        _ => {} // Keep default order
    }

    Ok(repos)
}

/// Print repositories in JSON format.
fn print_repositories_json(repos: &[RepositoryInfo]) -> Result<()> {
    let json = json!({
        "repositories": repos,
        "count": repos.len()
    });
    println!("{}", serde_json::to_string_pretty(&json)?);
    Ok(())
}

/// Print repositories in a formatted table using ratatui.
///
/// This function uses ratatui's Table widget to render a properly formatted table
/// that adapts to the current terminal width, ensuring columns are never truncated
/// in the middle of content. The table uses percentage-based column widths to
/// distribute space appropriately.
fn print_repositories_table(repos: &[RepositoryInfo], compact: bool) -> Result<()> {
    if repos.is_empty() {
        println!("No repositories found.");
        return Ok(());
    }

    // Build the grid table with headers
    let mut table = if compact {
        GridTable::new().compact(true).headers(vec!["Name", "Path", "Branch"])
    } else {
        GridTable::new()
            .title("Repositories")
            .headers(vec!["Name", "Path", "Branch", "State", "VCS"])
    };

    // Build data rows
    for repo in repos {
        let icon = get_repo_icon(repo);
        let branch = repo.current_branch.as_deref().unwrap_or("-");
        let path_str = abbreviate_home_dir(&repo.path);

        if compact {
            table = table.row(vec![
                StyledCell::new(&repo.name),
                StyledCell::new(&path_str),
                StyledCell::new(branch),
            ]);
        } else {
            let state_style = get_state_style(&repo.state);
            let state_str = format_state_plain(&repo.state);
            // Combine icon with state
            let state_with_icon = format!("{} {}", icon, state_str);

            table = table.row(vec![
                StyledCell::new(&repo.name),
                StyledCell::new(&path_str),
                StyledCell::new(branch),
                StyledCell::styled(state_with_icon, state_style),
                StyledCell::new(format!("{:?}", repo.vcs_type)),
            ]);
        }
    }

    print!("{}", table.render());
    println!("Total: {} repositories", repos.len());

    Ok(())
}

/// Get an icon representing the repository type/state.
fn get_repo_icon(repo: &RepositoryInfo) -> &'static str {
    match repo.state {
        RepositoryState::Healthy => "✔",
        RepositoryState::Inaccessible => "!",
        RepositoryState::Dirty => "\u{F448}", // Nerd Font sync icon `nf-oct-pencil`
        RepositoryState::Unknown => "?",
    }
}

/// Get ratatui Style for a repository state.
fn get_state_style(state: &RepositoryState) -> Style {
    match state {
        RepositoryState::Healthy => Style::default().fg(Color::Green),
        RepositoryState::Inaccessible => Style::default().fg(Color::Red),
        RepositoryState::Dirty => Style::default().fg(Color::Yellow),
        RepositoryState::Unknown => Style::default().add_modifier(Modifier::DIM),
    }
}

/// Format repository state as plain text (without ANSI codes).
fn format_state_plain(state: &RepositoryState) -> &'static str {
    match state {
        RepositoryState::Healthy => "clean",
        RepositoryState::Inaccessible => "inaccessible",
        RepositoryState::Dirty => "dirty",
        RepositoryState::Unknown => "unknown",
    }
}

/// Format repository state with color (for non-table output).
fn format_state(state: &RepositoryState) -> String {
    match state {
        RepositoryState::Healthy => "clean".green().to_string(),
        RepositoryState::Inaccessible => "inaccessible".red().to_string(),
        RepositoryState::Dirty => "dirty".yellow().to_string(),
        RepositoryState::Unknown => "unknown".dim().to_string(),
    }
}

/// Abbreviate the home directory in a path with `~`.
///
/// This makes paths more readable in terminal output by replacing
/// the user's home directory prefix with the conventional `~` shorthand.
fn abbreviate_home_dir(path: &std::path::Path) -> String {
    if let Some(home) = dirs::home_dir() {
        if let Ok(suffix) = path.strip_prefix(&home) {
            return format!("~/{}", suffix.display());
        }
    }
    path.to_string_lossy().into_owned()
}

/// Scan filesystem for repositories and add them to the catalog.
async fn scan_repositories(
    registry: &RepositoryRegistry,
    config: &RepositoriesConfig,
    args: &ScanArgs,
    json_output: bool,
) -> Result<()> {
    // Create a temporary local provider for scanning
    let local_config = &config.local;

    let scan_paths = if let Some(path) = &args.path {
        vec![path.clone()]
    } else if !local_config.scan_paths.is_empty() {
        local_config.scan_paths.iter().map(PathBuf::from).collect()
    } else {
        vec![
            dirs::home_dir().unwrap_or_else(|| PathBuf::from("~")).join("code"),
            dirs::home_dir().unwrap_or_else(|| PathBuf::from("~")).join("projects"),
        ]
    };

    let mut provider = LocalProvider::new(scan_paths.clone());

    let max_depth = args.max_depth.unwrap_or(local_config.max_depth);
    provider = provider.with_max_depth(max_depth);

    let mut exclude_patterns = local_config.exclude_patterns.clone();
    exclude_patterns.extend(args.exclude.clone());
    provider = provider.with_exclude_patterns(exclude_patterns);

    // Clear cache if requested
    if args.refresh {
        provider.clear_cache().await;
    }

    if !json_output {
        println!(
            "Scanning directories: {}",
            scan_paths
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }

    // Discover repositories
    let discovered_repos = provider.list_repositories().await?;

    if !json_output {
        println!("Found {} repositories", discovered_repos.len());
    }

    // Add to registry
    let mut added_count = 0;
    let mut skipped_count = 0;
    let mut error_count = 0;
    let total_found = discovered_repos.len();

    for repo in discovered_repos {
        match registry.get_by_id(&repo.id).await? {
            Some(_) => {
                skipped_count += 1;
            }
            None => match registry.add(repo.clone()).await {
                Ok(()) => {
                    added_count += 1;
                    if !json_output {
                        println!("  ✓ Added: {}", repo.name);
                    }
                }
                Err(e) => {
                    error_count += 1;
                    if !json_output {
                        eprintln!("  ✗ Failed to add {}: {}", repo.name, e);
                    }
                }
            },
        }
    }

    if json_output {
        let result = json!({
            "total_found": total_found,
            "added": added_count,
            "skipped": skipped_count,
            "errors": error_count
        });
        println!("{}", serde_json::to_string_pretty(&result)?);
    } else {
        println!("\nScan complete:");
        println!("  Added: {}", added_count);
        println!("  Already in catalog: {}", skipped_count);
        if error_count > 0 {
            println!("  Errors: {}", error_count);
        }
    }

    Ok(())
}

/// Show detailed information about a repository.
async fn show_repository(
    registry: &RepositoryRegistry,
    args: &ShowArgs,
    json_output: bool,
) -> Result<()> {
    // Try to find repository by ID or path
    let repo = match registry.get_by_id(&args.repository).await? {
        Some(r) => r,
        None => {
            let path = PathBuf::from(&args.repository);
            registry.get_by_path(&path).await?.context("Repository not found")?
        }
    };

    if json_output {
        let mut data = json!({
            "id": repo.id,
            "name": repo.name,
            "path": repo.path,
            "remote_url": repo.remote_url,
            "current_branch": repo.current_branch,
            "vcs_type": format!("{:?}", repo.vcs_type),
            "state": format!("{}", repo.state),
            "metadata": repo.metadata,
        });

        // Add branches if requested
        if args.branches {
            if let Ok(vcs_repo) = registry.get_vcs_repo(&repo.path) {
                if let Ok(branches) = vcs_repo.branches() {
                    data["branches"] = json!(branches);
                }
            }
        }

        println!("{}", serde_json::to_string_pretty(&data)?);
    } else {
        println!("{} {}", get_repo_icon(&repo), repo.name.bold());
        println!();
        println!("  ID:           {}", repo.id);
        println!("  Path:         {}", repo.path.display());
        println!("  VCS Type:     {:?}", repo.vcs_type);
        println!("  State:        {}", format_state(&repo.state));

        if let Some(remote) = &repo.remote_url {
            println!("  Remote URL:   {}", remote);
        }

        if let Some(branch) = &repo.current_branch {
            println!("  Branch:       {}", branch);
        }

        // Show metadata if any
        if !repo.metadata.is_empty() {
            println!("\n  Metadata:");
            for (key, value) in &repo.metadata {
                println!("    {}: {}", key, value);
            }
        }

        // Show branches if requested
        if args.branches {
            if let Ok(vcs_repo) = registry.get_vcs_repo(&repo.path) {
                if let Ok(branches) = vcs_repo.branches() {
                    println!("\n  Branches:");
                    for branch in branches {
                        println!("    {}", branch);
                    }
                }
            }
        }

        // Show commits if requested
        if let Some(count) = args.commits {
            println!("\n  Recent commits:");
            println!("    (Not yet implemented - showing last {} commits)", count);
        }
    }

    Ok(())
}

/// Add a repository to the catalog.
async fn add_repository(
    registry: &RepositoryRegistry,
    args: &AddArgs,
    json_output: bool,
) -> Result<()> {
    // Validate path exists
    if !args.path.exists() {
        anyhow::bail!("Path does not exist: {}", args.path.display());
    }

    // Try to create a VcsRepo to validate it's a repository
    let vcs_repo = VcsRepo::new(&args.path)
        .with_context(|| format!("Not a valid repository: {}", args.path.display()))?;

    // Create RepositoryInfo
    let canonical_path = args.path.canonicalize()?;
    let name = args.name.clone().unwrap_or_else(|| {
        canonical_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown")
            .to_string()
    });

    let remote_url = vcs_repo.default_remote_http_url().ok().flatten();
    let current_branch = vcs_repo.current_branch().ok();

    // Generate ID from canonical path
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    canonical_path.hash(&mut hasher);
    let id = format!("{:x}", hasher.finish());

    let mut repo = ah_core::RepositoryInfo::new(
        id,
        name.clone(),
        canonical_path.clone(),
        vcs_repo.vcs_type(),
    );
    repo.remote_url = remote_url;
    repo.current_branch = current_branch;
    repo.state = RepositoryState::Healthy;

    // Add to registry
    registry.add(repo.clone()).await?;

    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "added": true,
                "repository": repo
            }))?
        );
    } else {
        println!("✓ Added repository: {}", name);
        println!("  ID:   {}", repo.id);
        println!("  Path: {}", repo.path.display());
    }

    Ok(())
}

/// Remove a repository from the catalog.
async fn remove_repository(
    registry: &RepositoryRegistry,
    args: &RemoveArgs,
    json_output: bool,
) -> Result<()> {
    if args.all {
        // Remove all repositories
        let repos = registry.list_all().await?;

        if repos.is_empty() {
            if json_output {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "removed": 0,
                        "message": "No repositories to remove"
                    }))?
                );
            } else {
                println!("No repositories to remove.");
            }
            return Ok(());
        }

        // Confirm deletion unless --yes flag is set
        if !args.yes && !json_output {
            println!("Found {} repositories:", repos.len());
            for repo in &repos {
                println!("  - {} ({})", repo.name, repo.path.display());
            }
            print!("\nRemove all {} repositories? [y/N] ", repos.len());
            io::stdout().flush()?;

            let mut response = String::new();
            io::stdin().read_line(&mut response)?;

            if !response.trim().eq_ignore_ascii_case("y") {
                println!("Cancelled.");
                return Ok(());
            }
        }

        // Remove all repositories
        let mut removed_count = 0;
        let mut errors = Vec::new();

        for repo in &repos {
            match registry.remove(&repo.id).await {
                Ok(()) => {
                    removed_count += 1;
                    if !json_output {
                        println!("  ✓ Removed: {}", repo.name);
                    }
                }
                Err(e) => {
                    errors.push((repo.name.clone(), e.to_string()));
                    if !json_output {
                        eprintln!("  ✗ Failed to remove {}: {}", repo.name, e);
                    }
                }
            }
        }

        if json_output {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "removed": removed_count,
                    "total": repos.len(),
                    "errors": errors
                }))?
            );
        } else {
            println!("\n✓ Removed {} repositories", removed_count);
            if !errors.is_empty() {
                println!("  Errors: {}", errors.len());
            }
        }
    } else {
        // Remove single repository
        let repository = args.repository.as_ref().unwrap();

        // Try to find repository by ID or path
        let repo = match registry.get_by_id(repository).await? {
            Some(r) => r,
            None => {
                let path = PathBuf::from(repository);
                registry.get_by_path(&path).await?.context("Repository not found")?
            }
        };

        // Confirm deletion unless --yes flag is set
        if !args.yes && !json_output {
            print!("Remove repository '{}' ({})? [y/N] ", repo.name, repo.id);
            io::stdout().flush()?;

            let mut response = String::new();
            io::stdin().read_line(&mut response)?;

            if !response.trim().eq_ignore_ascii_case("y") {
                println!("Cancelled.");
                return Ok(());
            }
        }

        // Remove from registry
        registry.remove(&repo.id).await?;

        if json_output {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "removed": true,
                    "repository_id": repo.id
                }))?
            );
        } else {
            println!("✓ Removed repository: {}", repo.name);
        }
    }

    Ok(())
}

/// Resolve a repository specification to a filesystem path.
///
/// This function provides a unified repository resolution strategy:
/// 1. If `repo_spec` is None, returns current directory
/// 2. Try to resolve via registry (by ID, name, or path)
/// 3. Fall back to filesystem resolution (treat as direct path)
///
/// This maintains backward compatibility while adding registry support.
pub async fn resolve_repository_path(
    registry: Option<&RepositoryRegistry>,
    repo_spec: Option<&str>,
) -> Result<PathBuf> {
    // If no spec provided, use current directory
    let Some(spec) = repo_spec else {
        return std::env::current_dir().context("Failed to get current directory");
    };

    // Try registry lookup first (if registry is available)
    if let Some(reg) = registry {
        // Try by ID first
        if let Ok(Some(repo)) = reg.get_by_id(spec).await {
            return Ok(repo.path);
        }

        // Try by path
        let spec_path = PathBuf::from(spec);
        if let Ok(Some(repo)) = reg.get_by_path(&spec_path).await {
            return Ok(repo.path);
        }

        // Try by search (name match)
        if let Ok(results) = reg.search(spec).await {
            if let Some(repo) = results.first() {
                return Ok(repo.path.clone());
            }
        }
    }

    // Fall back to filesystem resolution - treat spec as a path
    let path = PathBuf::from(spec);
    if path.exists() {
        Ok(path.canonicalize().context("Failed to canonicalize path")?)
    } else {
        // Return as-is if it doesn't exist yet (might be used for creation)
        Ok(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_ah_lib(template: &str) -> (tempfile::TempDir, AhLib) {
        let dir = tempfile::TempDir::new().expect("ah-lib tempdir");
        let workflows = dir.path().join("workflows");
        std::fs::create_dir_all(&workflows).expect("create workflows dir");
        std::fs::write(workflows.join("repo-init.md"), template).expect("write repo-init template");
        let ah_lib = AhLib::new(Some(dir.path().to_path_buf()), None::<std::path::PathBuf>);
        (dir, ah_lib)
    }

    /// Verifies `ah repo init` composes the ah-lib workflow prompt and prepares
    /// a non-interactive `ah task` delegation with the selected branch/agent.
    #[test]
    #[serial_test::parallel(env)]
    fn repo_init_plan_uses_ah_lib_prompt_and_task_delegation() {
        let repo = tempfile::TempDir::new().expect("repo tempdir");
        std::fs::write(
            repo.path().join("Cargo.toml"),
            "[package]\nname = \"demo\"\n",
        )
        .expect("write Cargo.toml");
        let template = "\
description={{PROJECT_DESCRIPTION}}
repo={{REPO_PATH}}
vcs={{VCS}}
devenv={{DEVENV}}
deps={{DEPS}}
runner={{TASK_RUNNER}}
devcontainer={{DEVCONTAINER}}
direnv={{DIRENV}}
build={{DETECTED_BUILD_COMMAND}}
";
        let (_lib_dir, ah_lib) = test_ah_lib(template);

        let args = RepoInitArgs {
            project_description: Some("Rust command line tool".to_string()),
            path: Some(repo.path().to_string_lossy().to_string()),
            vcs: "git".to_string(),
            devenv: "nix".to_string(),
            deps: Some("cargo".to_string()),
            task_runner: "just".to_string(),
            devcontainer: "yes".to_string(),
            direnv: "auto".to_string(),
            branch: "bootstrap-agent-harbor".to_string(),
            agent: Some("codex".to_string()),
            output_format: OutputFormat::Text,
            agent_ui_style: AgentUiStyle::Native,
            dry_run: false,
            template: None,
            set: Vec::new(),
            with: Vec::new(),
        };

        let plan = args.plan(&ah_lib).expect("repo init plan");

        assert_eq!(plan.repo_path, repo.path().canonicalize().unwrap());
        assert!(plan.prompt.contains("description=Rust command line tool"));
        assert!(plan.prompt.contains(&format!("repo={}", repo.path().display())));
        assert!(plan.prompt.contains("vcs=git"));
        assert!(plan.prompt.contains("devenv=nix"));
        assert!(plan.prompt.contains("deps=cargo"));
        assert!(plan.prompt.contains("runner=just"));
        assert!(plan.prompt.contains("devcontainer=yes"));
        assert!(plan.prompt.contains("direnv=auto"));
        assert!(plan.prompt.contains("build=cargo build"));
        assert_eq!(
            plan.task_args.branch.as_deref(),
            Some("bootstrap-agent-harbor")
        );
        assert_eq!(plan.task_args.prompt.as_deref(), Some(plan.prompt.as_str()));
        assert!(plan.task_args.non_interactive);
        assert!(plan.task_args.assume_yes);
        assert_eq!(plan.task_args.agents, vec!["codex"]);
    }

    /// Verifies `ah repo init --agent grok` preserves the Grok selection for task launch.
    #[test]
    #[serial_test::parallel(env)]
    fn repo_init_plan_forwards_grok_agent_to_task() {
        let repo = tempfile::TempDir::new().expect("repo tempdir");
        let (_lib_dir, ah_lib) = test_ah_lib("repo={{REPO_PATH}}");

        let args = RepoInitArgs {
            project_description: Some("Rust command line tool".to_string()),
            path: Some(repo.path().to_string_lossy().to_string()),
            vcs: "git".to_string(),
            devenv: "nix".to_string(),
            deps: None,
            task_runner: "just".to_string(),
            devcontainer: "auto".to_string(),
            direnv: "auto".to_string(),
            branch: "repo-init".to_string(),
            agent: Some("grok".to_string()),
            output_format: OutputFormat::Text,
            agent_ui_style: AgentUiStyle::Native,
            dry_run: false,
            template: None,
            set: Vec::new(),
            with: Vec::new(),
        };

        let plan = args.plan(&ah_lib).expect("repo init plan");

        assert_eq!(plan.task_args.agents, vec!["grok"]);
        assert!(plan.task_args.non_interactive);
        assert!(plan.task_args.assume_yes);
    }

    /// Verifies ah-lib override semantics for `repo init`: replacing the active
    /// ah-lib changes the prompt template consumed by the command.
    #[test]
    #[serial_test::parallel(env)]
    fn repo_init_plan_honors_ah_lib_override() {
        let repo = tempfile::TempDir::new().expect("repo tempdir");
        let (_lib_dir, ah_lib) = test_ah_lib("OVERRIDE {{PROJECT_DESCRIPTION}} {{DEPS}}");

        let args = RepoInitArgs {
            project_description: Some("Project from override".to_string()),
            path: Some(repo.path().to_string_lossy().to_string()),
            vcs: "git".to_string(),
            devenv: "nix".to_string(),
            deps: None,
            task_runner: "just".to_string(),
            devcontainer: "auto".to_string(),
            direnv: "auto".to_string(),
            branch: "repo-init".to_string(),
            agent: None,
            output_format: OutputFormat::Text,
            agent_ui_style: AgentUiStyle::Native,
            dry_run: true,
            template: None,
            set: Vec::new(),
            with: Vec::new(),
        };

        let plan = args.plan(&ah_lib).expect("repo init plan");
        assert_eq!(plan.prompt, "OVERRIDE Project from override nix");
    }

    /// Verifies that `detect_build_command` correctly identifies common build systems
    /// (Makefile, Cargo.toml, package.json, Justfile, CMakeLists.txt, build.gradle)
    /// and returns `None` when no recognized build system file is present.
    #[test]
    #[serial_test::parallel(env)]
    fn test_repo_init_populates_build_command() {
        use tempfile::TempDir;

        // Test Makefile detection
        let dir = TempDir::new().unwrap();
        std::fs::write(dir.path().join("Makefile"), "all:\n\techo hello").unwrap();
        let cmd = detect_build_command(dir.path());
        assert!(cmd.is_some(), "Should detect Makefile");
        assert!(
            cmd.as_ref().unwrap().contains("make"),
            "Makefile should produce a 'make' command, got: {:?}",
            cmd
        );

        // Test Cargo.toml detection
        let dir2 = TempDir::new().unwrap();
        std::fs::write(dir2.path().join("Cargo.toml"), "[package]\nname = \"test\"").unwrap();
        let cmd2 = detect_build_command(dir2.path());
        assert!(cmd2.is_some(), "Should detect Cargo.toml");
        assert!(
            cmd2.as_ref().unwrap().contains("cargo"),
            "Cargo.toml should produce a 'cargo' command, got: {:?}",
            cmd2
        );

        // Test package.json detection
        let dir3 = TempDir::new().unwrap();
        std::fs::write(dir3.path().join("package.json"), "{}").unwrap();
        let cmd3 = detect_build_command(dir3.path());
        assert!(cmd3.is_some(), "Should detect package.json");
        assert!(
            cmd3.as_ref().unwrap().contains("npm"),
            "package.json should produce an 'npm' command, got: {:?}",
            cmd3
        );

        // Test Justfile detection
        let dir4 = TempDir::new().unwrap();
        std::fs::write(dir4.path().join("Justfile"), "build:\n    echo hello").unwrap();
        let cmd4 = detect_build_command(dir4.path());
        assert!(cmd4.is_some(), "Should detect Justfile");
        assert!(
            cmd4.as_ref().unwrap().contains("just"),
            "Justfile should produce a 'just' command, got: {:?}",
            cmd4
        );

        // Test CMakeLists.txt detection
        let dir5 = TempDir::new().unwrap();
        std::fs::write(dir5.path().join("CMakeLists.txt"), "project(test)").unwrap();
        let cmd5 = detect_build_command(dir5.path());
        assert!(cmd5.is_some(), "Should detect CMakeLists.txt");
        assert!(
            cmd5.as_ref().unwrap().contains("cmake"),
            "CMakeLists.txt should produce a 'cmake' command, got: {:?}",
            cmd5
        );

        // Test build.gradle detection
        let dir6 = TempDir::new().unwrap();
        std::fs::write(dir6.path().join("build.gradle"), "").unwrap();
        let cmd6 = detect_build_command(dir6.path());
        assert!(cmd6.is_some(), "Should detect build.gradle");
        assert!(
            cmd6.as_ref().unwrap().contains("gradlew"),
            "build.gradle should produce a 'gradlew' command, got: {:?}",
            cmd6
        );

        // Test build.gradle.kts detection
        let dir7 = TempDir::new().unwrap();
        std::fs::write(dir7.path().join("build.gradle.kts"), "").unwrap();
        let cmd7 = detect_build_command(dir7.path());
        assert!(cmd7.is_some(), "Should detect build.gradle.kts");
        assert!(
            cmd7.as_ref().unwrap().contains("gradlew"),
            "build.gradle.kts should produce a 'gradlew' command, got: {:?}",
            cmd7
        );

        // Test no build system
        let dir8 = TempDir::new().unwrap();
        let cmd8 = detect_build_command(dir8.path());
        assert!(
            cmd8.is_none(),
            "Empty directory should not detect any build system"
        );

        // Test Justfile takes priority over Makefile (specificity order)
        let dir9 = TempDir::new().unwrap();
        std::fs::write(dir9.path().join("Justfile"), "build:\n    echo hello").unwrap();
        std::fs::write(dir9.path().join("Makefile"), "all:\n\techo hello").unwrap();
        let cmd9 = detect_build_command(dir9.path());
        assert!(cmd9.is_some(), "Should detect build system");
        assert!(
            cmd9.as_ref().unwrap().contains("just"),
            "Justfile should take priority over Makefile, got: {:?}",
            cmd9
        );
    }

    /// Create a temp dir containing a single marker file, for detection tests.
    fn repo_with(marker: &str) -> tempfile::TempDir {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join(marker), "").unwrap();
        dir
    }

    /// A detected Makefile command must be runnable by the interpreter that
    /// will actually run it.
    ///
    /// `make -j$(nproc)` is POSIX-only twice over: `$(...)` is command
    /// substitution and `nproc` is GNU coreutils. `cmd.exe` passes `$(nproc)`
    /// through **literally** (verified on Windows: GNU Make replies *"the '-j'
    /// option requires a positive integer argument"* and exits 2), while
    /// `make -j%NUMBER_OF_PROCESSORS%` expands and succeeds. Before this fix the
    /// same POSIX string was emitted on every platform, so `ah repo init` on
    /// Windows wrote a `build-command` that could never build.
    #[test]
    #[serial_test::parallel(env)]
    fn makefile_detection_is_valid_for_the_interpreter_that_runs_it() {
        let dir = repo_with("Makefile");

        let posix = detect_build_command_for(dir.path(), ShellPlatform::Posix).unwrap();
        assert_eq!(posix, "make -j$(nproc)");

        let windows = detect_build_command_for(dir.path(), ShellPlatform::Windows).unwrap();
        assert_eq!(windows, "make -j%NUMBER_OF_PROCESSORS%");
        assert!(
            !windows.contains("$("),
            "cmd.exe has no command substitution, so `$(...)` would reach make literally: {windows}"
        );
        assert!(
            !windows.contains("nproc"),
            "`nproc` is GNU coreutils and is not present on a stock Windows host: {windows}"
        );
    }

    /// A detected Gradle command must name the launcher that exists on the
    /// platform and invoke it the way that platform's interpreter can.
    ///
    /// Gradle generates both `gradlew` (POSIX) and `gradlew.bat` (Windows).
    /// `cmd.exe` cannot run `./gradlew`: verified on Windows, it reports
    /// *"'.' is not recognized as an internal or external command"*. The `.\`
    /// prefix is required rather than a bare `gradlew.bat`, because a host with
    /// `NoDefaultCurrentDirectoryInExePath` set drops the current directory from
    /// `cmd.exe`'s search path (also verified: bare `gradlew.bat` failed,
    /// `.\gradlew.bat` succeeded).
    #[test]
    #[serial_test::parallel(env)]
    fn gradle_detection_names_the_launcher_that_exists_on_the_platform() {
        for marker in ["build.gradle", "build.gradle.kts"] {
            let dir = repo_with(marker);

            let posix = detect_build_command_for(dir.path(), ShellPlatform::Posix).unwrap();
            assert_eq!(posix, "./gradlew build", "{marker}");

            let windows = detect_build_command_for(dir.path(), ShellPlatform::Windows).unwrap();
            assert_eq!(windows, r".\gradlew.bat build", "{marker}");
            assert!(
                !windows.starts_with("./"),
                "cmd.exe rejects a `./` prefix: {windows}"
            );
        }
    }

    /// Commands that are already valid under both interpreters must stay
    /// byte-identical across platforms, so a repository's `build-command` does
    /// not gratuitously differ between checkouts. `&&` is a `cmd.exe` operator
    /// as well as a POSIX shell one, so the npm command needs no split.
    #[test]
    #[serial_test::parallel(env)]
    fn platform_independent_build_systems_produce_identical_commands() {
        for (marker, expected) in [
            ("Justfile", "just build"),
            ("Cargo.toml", "cargo build"),
            ("package.json", "npm ci && npm run build"),
            ("CMakeLists.txt", "cmake --build build"),
        ] {
            let dir = repo_with(marker);
            for platform in [ShellPlatform::Posix, ShellPlatform::Windows] {
                assert_eq!(
                    detect_build_command_for(dir.path(), platform).as_deref(),
                    Some(expected),
                    "{marker} on {platform:?}"
                );
            }
        }
    }

    /// The host wrapper really does target the host, so `ah repo init` writes a
    /// command the machine it ran on can execute.
    #[test]
    #[serial_test::parallel(env)]
    fn host_detection_matches_the_host_platform() {
        let dir = repo_with("Makefile");
        assert_eq!(
            detect_build_command(dir.path()),
            detect_build_command_for(dir.path(), ShellPlatform::host())
        );
        if cfg!(windows) {
            assert_eq!(
                detect_build_command(dir.path()).as_deref(),
                Some("make -j%NUMBER_OF_PROCESSORS%")
            );
        } else {
            assert_eq!(
                detect_build_command(dir.path()).as_deref(),
                Some("make -j$(nproc)")
            );
        }
    }

    /// No recognised build system stays `None` on every platform.
    #[test]
    #[serial_test::parallel(env)]
    fn unrecognised_repository_detects_nothing_on_any_platform() {
        let dir = tempfile::TempDir::new().unwrap();
        for platform in [ShellPlatform::Posix, ShellPlatform::Windows] {
            assert!(detect_build_command_for(dir.path(), platform).is_none());
        }
    }

    /// A `RepoInitArgs` for `path` that runs the agent flow unless a field is
    /// overridden by the caller.
    fn template_init_args(path: &std::path::Path, template: Option<&str>) -> RepoInitArgs {
        RepoInitArgs {
            project_description: None,
            path: Some(path.to_string_lossy().to_string()),
            vcs: "git".to_string(),
            devenv: "nix".to_string(),
            deps: None,
            task_runner: "just".to_string(),
            devcontainer: "auto".to_string(),
            direnv: "auto".to_string(),
            branch: "repo-init".to_string(),
            agent: None,
            output_format: OutputFormat::Text,
            agent_ui_style: AgentUiStyle::Native,
            dry_run: false,
            template: template.map(str::to_string),
            set: Vec::new(),
            with: Vec::new(),
        }
    }

    /// `ah repo init --template` forwards to `ah workspace init --template` with
    /// the repository as the workspace root, and the forwarded invocation really
    /// scaffolds that repository (real directory, real built-in template); with
    /// no template nothing is forwarded and the agent flow is untouched.
    #[test]
    #[serial_test::parallel(env)]
    fn repo_init_template_alias_forwards_to_workspace_init() {
        let repo = tempfile::tempdir().expect("repo tempdir");
        assert!(
            template_init_args(repo.path(), None).workspace_init_args(false).is_none(),
            "no --template: the agent-driven flow runs"
        );

        let mut args = template_init_args(repo.path(), Some("engineering-department"));
        args.set = vec!["promote_target=main".to_string()];
        let init = args.workspace_init_args(true).expect("forwarded");
        assert_eq!(init.template.as_deref(), Some("engineering-department"));
        assert_eq!(init.path, Some(repo.path().to_path_buf()));
        assert_eq!(init.set, ["promote_target=main"]);
        assert!(init.json && !init.dry_run);

        let store =
            ah_extensions::builtin::InstalledWithBuiltins::new(Vec::new(), &AhLib::embedded());
        let mut out = Vec::new();
        crate::workspace_cmd::init_with(
            &init,
            std::path::Path::new("/nonexistent-cwd-is-not-used"),
            &store,
            &crate::workspace_template::VaultCredentialProbe::new(None),
            &config_core::provenance::Provenance::default(),
            &mut out,
        )
        .expect("forwarded init");
        assert!(repo.path().join(".ah-workspace").is_file());
        assert!(repo.path().join("specs/evidence/README.md").is_file());
        let workspace_file =
            std::fs::read_to_string(repo.path().join(".agents/workspace.toml")).unwrap();
        assert!(
            workspace_file.contains("promote_target = \"main\""),
            "{workspace_file}"
        );

        // `--dry-run` is forwarded too, and writes nothing.
        let fresh = tempfile::tempdir().expect("repo tempdir");
        let mut args = template_init_args(fresh.path(), Some("engineering-department"));
        args.dry_run = true;
        let init = args.workspace_init_args(false).expect("forwarded");
        crate::workspace_cmd::init_with(
            &init,
            fresh.path(),
            &store,
            &crate::workspace_template::VaultCredentialProbe::new(None),
            &config_core::provenance::Provenance::default(),
            &mut Vec::new(),
        )
        .expect("forwarded dry run");
        assert_eq!(std::fs::read_dir(fresh.path()).unwrap().count(), 0);
    }

    /// `--template` replaces the agent flow, so it conflicts with the agent's
    /// inputs; `--set` and `--with` belong to it.
    #[test]
    #[serial_test::parallel(env)]
    fn repo_init_template_flag_conflicts_with_the_agent_flow() {
        use clap::Parser;
        #[derive(Parser)]
        struct Cli {
            #[command(flatten)]
            init: RepoInitArgs,
        }
        let parse = |args: &[&str]| {
            Cli::try_parse_from(std::iter::once("init").chain(args.iter().copied()))
        };
        let ok = parse(&[
            "--template",
            "solo-full-company",
            "--set",
            "a=1",
            "--with",
            "x",
        ])
        .expect("template with set/with");
        assert_eq!(ok.init.template.as_deref(), Some("solo-full-company"));
        assert_eq!(ok.init.set, ["a=1"]);
        assert_eq!(ok.init.with, ["x"]);
        assert!(parse(&["--template", "t", "a project description"]).is_err());
        assert!(parse(&["--template", "t", "--agent", "codex"]).is_err());
        assert!(parse(&["--set", "a=1"]).is_err(), "--set needs --template");
        assert!(parse(&["--with", "x"]).is_err(), "--with needs --template");
        assert!(
            parse(&["a project description"]).is_ok(),
            "the agent flow still parses"
        );
    }
}
