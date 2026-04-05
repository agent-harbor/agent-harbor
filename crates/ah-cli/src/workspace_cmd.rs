// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah workspace` — Workspace management commands.

#![allow(clippy::disallowed_methods)] // CLI commands intentionally print to stdout/stderr

use ah_core::workspace::{self, WorkspaceConfig};
use clap::{Args, Subcommand, ValueEnum};
use std::path::{Path, PathBuf};

#[derive(Args)]
pub struct WorkspaceArgs {
    #[command(subcommand)]
    pub command: WorkspaceCommands,
}

#[derive(Subcommand)]
pub enum WorkspaceCommands {
    /// List workspaces registered with the server
    List {
        #[arg(long, value_enum, default_value = "text")]
        format: OutputFormat,
    },
    /// Show details about a workspace
    Show {
        /// Workspace name or path (default: current workspace)
        name: Option<String>,
    },
    /// Create a workspace at the given directory
    Create {
        /// Directory path for the new workspace
        path: PathBuf,
        /// Friendly name for the workspace
        #[arg(long)]
        name: Option<String>,
    },
}

#[derive(Clone, ValueEnum)]
pub enum OutputFormat {
    Text,
    Json,
}

pub async fn run(args: &WorkspaceArgs, cwd: &Path) -> anyhow::Result<()> {
    match &args.command {
        WorkspaceCommands::List { format } => run_list(format, cwd).await,
        WorkspaceCommands::Show { name } => run_show(name.as_deref(), cwd).await,
        WorkspaceCommands::Create { path, name } => run_create(path, name.as_deref()).await,
    }
}

async fn run_list(_format: &OutputFormat, cwd: &Path) -> anyhow::Result<()> {
    // TODO(M6+): honour `_format` (JSON output) once server-side listing is available.
    // For now, detect the current workspace and show it.
    // Full server-side workspace listing requires REST API integration (future).
    match workspace::detect_workspace(cwd) {
        Some(ws) => {
            let repos = workspace::enumerate_repos(&ws.root);
            println!("Workspace: {}", ws.root.display());
            println!("  ID: {}", ws.id);
            println!("  Detection: {:?}", ws.detection_method);
            println!("  Repos: {}", repos.len());
            if let Some(ref config) = ws.config {
                if let Some(ref name) = config.name {
                    println!("  Name: {name}");
                }
            }
        }
        None => {
            println!("No workspace detected from current directory.");
            println!("Use 'ah workspace create <path>' to create one.");
        }
    }
    Ok(())
}

async fn run_show(name: Option<&str>, cwd: &Path) -> anyhow::Result<()> {
    let ws_root = if let Some(name) = name {
        PathBuf::from(name)
    } else {
        match workspace::detect_workspace(cwd) {
            Some(ws) => ws.root,
            None => anyhow::bail!(
                "No workspace detected. Specify a workspace path or run from within one."
            ),
        }
    };

    let ws = workspace::detect_workspace(&ws_root)
        .ok_or_else(|| anyhow::anyhow!("Not a workspace: {}", ws_root.display()))?;

    let repos = workspace::enumerate_repos(&ws.root);

    println!("Workspace: {}", ws.root.display());
    println!("ID: {}", ws.id);
    println!("Detection: {:?}", ws.detection_method);
    println!();

    if let Some(ref config) = ws.config {
        println!("Configuration:");
        if let Some(ref name) = config.name {
            println!("  Name: {name}");
        }
        if let Some(ref server) = config.server {
            println!("  Server: {server}");
        }
        if let Some(ref repo_filter) = config.repos {
            println!("  Configured repos: {}", repo_filter.join(", "));
        }
        println!();
    }

    println!("Repositories ({}):", repos.len());
    for repo in &repos {
        let name = repo.file_name().unwrap_or_default().to_string_lossy();
        println!("  {name} ({})", repo.display());
    }

    // Check for memory files
    let memory_dir = ws.root.join(".ah/memory");
    if memory_dir.is_dir() {
        let memory_count = std::fs::read_dir(&memory_dir)
            .map(|entries| entries.flatten().count())
            .unwrap_or(0);
        println!();
        println!("Memory files: {memory_count}");
    }

    Ok(())
}

async fn run_create(path: &Path, name: Option<&str>) -> anyhow::Result<()> {
    // Ensure directory exists
    std::fs::create_dir_all(path)?;

    let config = WorkspaceConfig {
        name: name.map(|s| s.to_string()),
        repos: None,
        server: None,
    };

    let config_path = path.join(".ah-workspace");
    let toml_content = toml::to_string_pretty(&config)?;
    // toml serialises an all-None struct as empty; write a header so the file
    // is clearly intentional and human-editable.
    let content = if toml_content.trim().is_empty() {
        "# Agent Harbor workspace configuration\n# See: ah workspace show\n".to_string()
    } else {
        toml_content
    };
    std::fs::write(&config_path, content)?;

    println!("Created workspace at: {}", path.display());
    println!("Configuration: {}", config_path.display());

    if let Some(ws) = workspace::detect_workspace(path) {
        println!("Workspace ID: {}", ws.id);
    }

    Ok(())
}
